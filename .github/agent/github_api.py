"""Small GitHub REST client for the issue agent's workflow scripts.

Paths are relative to the repository. Reads are retried and follow the
Link header; an error that survives the retries is raised, so the calling
job fails instead of guessing its way into a paid agent session.
"""

import json
import os
import sys
import time
import urllib.error
import urllib.request

REPO = "DemianosHB/neodysk"
OWNER = REPO.split("/")[0]
BASE = f"https://api.github.com/repos/{REPO}/"
ATTEMPTS = 3
RETRY_WAIT_SECONDS = 15
MAX_RATE_LIMIT_WAIT_SECONDS = 60  # honour reset hints, never sleep hours
MAX_PAGES = 20  # 20 pages x 100 items is far beyond any real PR
TIMEOUT_SECONDS = 30


def _request(method: str, url: str, body: dict | None = None) -> tuple:
    headers = {
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}",
    }
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
        return json.load(response), response.headers.get("Link", "")


def _retry_wait(error: Exception) -> int:
    """Longer backoff when GitHub reports an exhausted rate limit."""
    if isinstance(error, urllib.error.HTTPError) and error.code in (403, 429):
        reset = error.headers.get("X-RateLimit-Reset") or ""
        if error.headers.get("X-RateLimit-Remaining") == "0" and reset.isdigit():
            wait = min(int(reset) - int(time.time()), MAX_RATE_LIMIT_WAIT_SECONDS)
            return max(RETRY_WAIT_SECONDS, wait)
    return RETRY_WAIT_SECONDS


def _get(url: str) -> tuple:
    for attempt in range(1, ATTEMPTS + 1):
        try:
            return _request("GET", url)
        except (OSError, json.JSONDecodeError) as error:
            print(f"GET attempt {attempt}/{ATTEMPTS} failed: {error}", file=sys.stderr)
            if attempt == ATTEMPTS:
                raise
            time.sleep(_retry_wait(error))
    raise AssertionError("unreachable")


def _next_link(link_header: str) -> str | None:
    for part in link_header.split(","):
        bits = [bit.strip() for bit in part.split(";")]
        if 'rel="next"' in bits[1:]:
            return bits[0].strip("<>")
    return None


def get_all(path: str) -> list:
    """Every item of a list endpoint, wrapped collections included."""
    items = []
    url = BASE + path + ("&" if "?" in path else "?") + "per_page=100"
    for _ in range(MAX_PAGES):
        data, link = _get(url)
        if isinstance(data, dict):
            data = next(data[key] for key in ("check_runs", "workflow_runs") if key in data)
        items.extend(data)
        url = _next_link(link)
        if not url:
            return items
    raise RuntimeError(f"pagination exceeded {MAX_PAGES} pages; refusing to guess")


def send(method: str, path: str, body: dict) -> dict:
    """One write. Not retried: a lost response could post a comment twice."""
    return _request(method, BASE + path, body)[0]
