import type { components } from "./api/schema";

type PathMap = components["schemas"]["PathMap"];

const SEPARATOR = "=>";

/** A media server's path mapping as the text of its editor: one `ours => theirs` per line. */
export function formatPathMap(map: PathMap[]): string {
  return map.map((m) => `${m.from} ${SEPARATOR} ${m.to}`).join("\n");
}

/** The inverse of [`formatPathMap`]; a line without both sides is left out. */
export function parsePathMap(text: string): PathMap[] {
  return text.split("\n").flatMap((line) => {
    const at = line.indexOf(SEPARATOR);
    if (at < 0) return [];
    const from = line.slice(0, at).trim();
    const to = line.slice(at + SEPARATOR.length).trim();
    return from && to ? [{ from, to }] : [];
  });
}
