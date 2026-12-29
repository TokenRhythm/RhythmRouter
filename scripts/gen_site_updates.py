#!/usr/bin/env python3
"""Generate ``docs/updates.json`` for the landing page from the changelogs.

Reads ``CHANGELOG.md`` (Simplified Chinese) and ``CHANGELOG.en.md`` (English)
and emits a small bilingual JSON feed that ``docs/index.html`` fetches to
render its "Latest updates" section.

    python scripts/gen_site_updates.py          # write docs/updates.json
    python scripts/gen_site_updates.py --check  # exit 1 if it is out of date

The output is deterministic (no timestamps), so re-running it only changes
the file when the changelog actually changed.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "updates.json"
REPO = "https://github.com/TokenRhythm/RhythmRouter"
MAX_ENTRIES = 6
MAX_POINTS = 3

VERSION_RE = re.compile(r"^##\s+\[(?P<name>[^\]]+)\](?:\s*-\s*(?P<date>.+?))?\s*$")
SECTION_RE = re.compile(r"^###\s+(?P<title>.+?)\s*$")
LINK_RE = re.compile(r"^\[(?P<name>[^\]]+)\]:\s*(?P<url>\S+)\s*$")


def parse_changelog(text: str) -> tuple[list[dict], dict[str, str]]:
    """Split a Keep-a-Changelog file into versions, sections and link refs."""
    versions: list[dict] = []
    links: dict[str, str] = {}
    cur: dict | None = None
    cur_sec: dict | None = None
    in_fence = False

    for raw in text.splitlines():
        line = raw.rstrip()
        stripped = line.strip()
        if stripped.startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue

        m = LINK_RE.match(stripped)
        if m:
            links[m.group("name")] = m.group("url")
            continue

        m = VERSION_RE.match(line)
        if m and not line.startswith(" "):
            cur = {
                "name": m.group("name").strip(),
                "date": (m.group("date") or "").strip() or None,
                "intro": [],
                "sections": [],
            }
            versions.append(cur)
            cur_sec = None
            continue

        if cur is None or not stripped:
            continue

        m = SECTION_RE.match(line)
        if m:
            cur_sec = {"title": m.group("title").strip(), "items": []}
            cur["sections"].append(cur_sec)
            continue

        if stripped.startswith(("- ", "* ")):
            if cur_sec is None:
                cur_sec = {"title": "", "items": []}
                cur["sections"].append(cur_sec)
            cur_sec["items"].append(stripped[2:].strip())
        elif raw.startswith(("  ", "\t")) and cur_sec and cur_sec["items"]:
            # continuation line of the previous bullet
            cur_sec["items"][-1] += " " + stripped
        elif cur_sec is None:
            cur["intro"].append(stripped)
        # paragraphs inside a section are ignored

    return versions, links


def flat_items(version: dict) -> list[str]:
    return [item for sec in version["sections"] for item in sec["items"]]


def pick_points(version: dict, limit: int = MAX_POINTS) -> tuple[list[int], int]:
    """Pick bullet indices: the first item of each section, in order."""
    picked: list[int] = []
    idx = 0
    for sec in version["sections"]:
        if not sec["items"]:
            continue
        if len(picked) < limit:
            picked.append(idx)
        idx += len(sec["items"])
    return picked, idx


def ru_join(parts: list[str], lang: str) -> str:
    return (" " if lang == "en" else "").join(parts)


def build_entry(zh: dict, en: dict | None, zh_links: dict, en_links: dict) -> dict:
    name = zh["name"]
    unreleased = zh["date"] is None
    if unreleased:
        url = zh_links.get(name) or en_links.get("Unreleased") or f"{REPO}/commits/main"
    else:
        url = (
            zh_links.get(name)
            or (en_links.get(name) if en else None)
            or f"{REPO}/releases/tag/v{name}"
        )

    zh_items = flat_items(zh)
    en_items = flat_items(en) if en else []
    idxs, total = pick_points(zh)

    def points_for(items: list[str], fallback: list[str]) -> list[str]:
        out = []
        for i in idxs:
            if i < len(items):
                out.append(items[i])
            elif i < len(fallback):
                out.append(fallback[i])
        return out

    zh_title = ru_join(zh["intro"], "zh")
    en_title = ru_join(en["intro"], "en") if en and en["intro"] else ""
    if not zh_title:
        zh_title = zh_items[0] if zh_items else name
    if not en_title:
        en_title = (en_items[0] if en_items else "") or zh_title

    entry: dict = {
        "version": None if unreleased else name,
        "unreleased": unreleased,
        "date": zh["date"],
        "url": url,
        "title": {"en": en_title, "zh": zh_title},
        "points": {
            "en": points_for(en_items, zh_items),
            "zh": points_for(zh_items, zh_items),
        },
        "total": total,
    }
    return entry


def generate() -> str:
    zh_versions, zh_links = parse_changelog((ROOT / "CHANGELOG.md").read_text(encoding="utf-8"))
    en_path = ROOT / "CHANGELOG.en.md"
    en_versions, en_links = (
        parse_changelog(en_path.read_text(encoding="utf-8")) if en_path.exists() else ([], {})
    )
    en_by_name = {v["name"]: v for v in en_versions}
    en_unreleased = next((v for v in en_versions if v["date"] is None), None)

    entries = []
    for zh in zh_versions[:MAX_ENTRIES]:
        en = en_unreleased if zh["date"] is None else en_by_name.get(zh["name"])
        entries.append(build_entry(zh, en, zh_links, en_links))

    latest = next((e["version"] for e in entries if not e["unreleased"]), None)
    data = {
        "schema": 1,
        "source": "CHANGELOG.md",
        "latest": latest,
        "entries": entries,
    }
    return json.dumps(data, ensure_ascii=False, indent=2) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true", help="exit 1 if docs/updates.json is stale")
    args = ap.parse_args()

    rendered = generate()
    if args.check:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if current.replace("\r\n", "\n") != rendered:
            print(f"{OUT.relative_to(ROOT)} is out of date — run scripts/gen_site_updates.py", file=sys.stderr)
            return 1
        print(f"{OUT.relative_to(ROOT)} is up to date")
        return 0

    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w", encoding="utf-8", newline="\n") as f:
        f.write(rendered)
    data = json.loads(rendered)
    print(f"wrote {OUT.relative_to(ROOT)}: {len(data['entries'])} entries, latest={data['latest']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
