#!/usr/bin/env python3
"""Checks the links in the wiki pages (rust/docs) and the repository's Markdown files.

Offline: nothing is fetched. What it checks:

- In a wiki page (rust/docs/*.md), a bare link such as `[x](Quick-Start#first-run)` must
  name another wiki page, and its anchor a heading on that page. A relative path
  (`../fuzz`, `docs/x.md`) is an error there: the wiki cannot resolve repository paths.
- In the other Markdown files, a relative link must point at a file or folder that exists,
  and an anchor into a Markdown file must name one of its headings.
- In the UI and crate sources and the workflows, every URL of this repository's wiki must
  name a wiki page and, when given, one of its headings.
- Everywhere, a link to this repository's wiki
  (https://github.com/DemianosHB/neodysk/wiki/<Page>#anchor) must name a wiki page and,
  when given, one of its headings; a link to a file on the `rust` branch
  (.../blob/rust/<path>, .../tree/rust/<path>) must name a path that exists.

Usage: check-doc-links.py [repository root]. Exits 1 and lists every broken link.
"""

from __future__ import annotations

import re
import sys
import unicodedata
from pathlib import Path
from urllib.parse import unquote

REPO_URL = "https://github.com/DemianosHB/neodysk"
DOCS = Path("rust/docs")
# The repository files whose links are checked besides the wiki pages.
OTHER_GLOBS = ["*.md", "rust/*.md", ".github/*.md"]
# Source files whose links into the wiki are checked too.
CODE_GLOBS = ["rust/ui/src/**/*.ts", "rust/ui/src/**/*.tsx", "rust/crates/**/*.rs", ".github/workflows/*.yml"]

LINK = re.compile(r"(?<!!)\[(?:[^\]\[]|\[[^\]]*\])*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
HTML_HREF = re.compile(r"""href="([^"]+)\"""")
FENCE = re.compile(r"^(```|~~~)")
INLINE_CODE = re.compile(r"`[^`]*`")
HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")


def slug(text: str) -> str:
    """GitHub's heading anchor: lower case, punctuation dropped, spaces to hyphens."""
    text = re.sub(r"<[^>]+>", "", text)  # inline HTML
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", text)  # links keep their text
    text = text.replace("`", "").lower()
    out = []
    for ch in text:
        if ch in " -_":
            out.append("-" if ch == " " else ch)
        elif unicodedata.category(ch)[0] in ("L", "N", "M"):
            out.append(ch)
    return "".join(out)


def strip_code(lines: list[str], inline: bool = True) -> list[tuple[int, str]]:
    """The lines outside fenced code blocks, with inline code removed when `inline`."""
    kept, fenced = [], False
    for number, line in enumerate(lines, 1):
        if FENCE.match(line.lstrip()):
            fenced = not fenced
            continue
        if not fenced:
            kept.append((number, INLINE_CODE.sub("", line) if inline else line))
    return kept


def anchors(path: Path, cache: dict[Path, set[str]]) -> set[str]:
    if path not in cache:
        seen: dict[str, int] = {}
        found: set[str] = set()
        for _, line in strip_code(path.read_text(encoding="utf-8").splitlines(), inline=False):
            match = HEADING.match(line)
            if not match:
                continue
            base = slug(match.group(2))
            count = seen.get(base, 0)
            seen[base] = count + 1
            found.add(base if count == 0 else f"{base}-{count}")
        cache[path] = found
    return cache[path]


def links(path: Path) -> list[tuple[int, str]]:
    found = []
    for number, line in strip_code(path.read_text(encoding="utf-8").splitlines()):
        for pattern in (LINK, HTML_HREF):
            found.extend((number, m.group(1)) for m in pattern.finditer(line))
    return found


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    docs = root / DOCS
    pages = {p.stem: p for p in docs.glob("*.md")}
    cache: dict[Path, set[str]] = {}
    errors: list[str] = []

    def check_page(page: str, anchor: str, where: str, target: str) -> None:
        page = unquote(page)
        if page == "":
            page_path = None
        elif page not in pages:
            errors.append(f"{where}: {target}: no wiki page {page!r} in {DOCS}")
            return
        else:
            page_path = pages[page]
        if anchor and page_path is not None and slug(unquote(anchor)) not in anchors(page_path, cache):
            errors.append(f"{where}: {target}: no heading #{anchor} on wiki page {page!r}")

    def check_repo_path(rel: str, where: str, target: str) -> None:
        path, _, anchor = rel.partition("#")
        full = root / unquote(path)
        if not full.exists():
            errors.append(f"{where}: {target}: {path} does not exist on the rust branch")
        elif anchor and full.suffix == ".md" and slug(unquote(anchor)) not in anchors(full, cache):
            errors.append(f"{where}: {target}: no heading #{anchor} in {path}")

    def check_absolute(target: str, where: str) -> bool:
        """Checks a link into this repository; False when the link points elsewhere."""
        if target.startswith(f"{REPO_URL}/wiki"):
            rest = target[len(f"{REPO_URL}/wiki"):].lstrip("/")
            page, _, anchor = rest.partition("#")
            check_page(page or "Home", anchor, where, target)
            return True
        for kind in ("blob", "tree"):
            prefix = f"{REPO_URL}/{kind}/rust/"
            if target.startswith(prefix):
                check_repo_path(target[len(prefix):].split("?")[0], where, target)
                return True
        return False

    wiki_files = sorted(pages.values())
    other_files = sorted({p for g in OTHER_GLOBS for p in root.glob(g)} - set(wiki_files))

    for path in wiki_files:
        for number, target in links(path):
            where = f"{path.relative_to(root)}:{number}"
            if re.match(r"^[a-z][a-z0-9+.-]*:", target):
                check_absolute(target, where)
            elif target.startswith("#"):
                check_page(path.stem, target[1:], where, target)
            elif "/" in target or target.split("#")[0].endswith(".md"):
                errors.append(f"{where}: {target}: a repository path does not resolve in the wiki; link the file on GitHub instead")
            else:
                page, _, anchor = target.partition("#")
                check_page(page, anchor, where, target)

    for path in other_files:
        for number, target in links(path):
            where = f"{path.relative_to(root)}:{number}"
            if re.match(r"^[a-z][a-z0-9+.-]*:", target):
                check_absolute(target, where)
            elif target.startswith("#"):
                if slug(unquote(target[1:])) not in anchors(path, cache):
                    errors.append(f"{where}: {target}: no heading {target} in this file")
            else:
                base = path.parent.relative_to(root)
                rel, _, anchor = target.partition("#")
                resolved = (root / base / unquote(rel)).resolve()
                try:
                    rel_to_root = resolved.relative_to(root).as_posix()
                except ValueError:
                    errors.append(f"{where}: {target}: points outside the repository")
                    continue
                check_repo_path(rel_to_root + (f"#{anchor}" if anchor else ""), where, target)

    # Wiki links written in code (the UI's help links, comments): the page and anchor must exist.
    wiki_url = re.compile(re.escape(REPO_URL) + r"/wiki/[^\s\"'`)<>]*")
    code_files = [p for g in CODE_GLOBS for p in root.glob(g) if "node_modules" not in p.parts]
    for path in sorted(set(code_files)):
        for number, line in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            for match in wiki_url.finditer(line):
                check_absolute(match.group(0).rstrip(".,;"), f"{path.relative_to(root)}:{number}")

    for error in errors:
        print(error)
    checked = len(wiki_files) + len(other_files)
    print(f"{len(errors)} broken link(s) in {checked} file(s)", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
