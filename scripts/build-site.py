#!/usr/bin/env python3
"""Puts the website together (site/, see docs/workflows/website.md).

    python scripts/build-site.py <output folder> [--url https://example.com/crosswire/]

Copies the pages, adds the pictures, drawings and fonts that the repository already has, and fills in the newest
published release: its version, date, and the addresses and sizes of its two packages. It asks GitHub for those (with
GITHUB_TOKEN if that is set). Exits 1 if anything on a page is missing or would be loaded from somewhere else.
"""

import argparse
import datetime
import json
import os
import re
import shutil
import sys
import urllib.request
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REPOSITORY = "KeyErrorFinn/crosswire"

# Files that live elsewhere in the repository, so that there is one copy of each.
SHARED = {
    "assets/icon.svg": "icon.svg",
    "assets/social-preview.png": "social-preview.png",
    "ui/fonts/barlow-sc-bold.woff2": "fonts/",
    "ui/fonts/barlow-sc-semibold.woff2": "fonts/",
    "ui/fonts/OFL-Barlow.txt": "fonts/",
    "ui/art/band.webp": "art/",
    "ui/art/dev-pc.svg": "art/",
    "ui/art/dev-phone.svg": "art/",
    "ui/art/obj-headphones.svg": "art/",
    "ui/art/obj-mic.svg": "art/",
    "ui/art/obj-webcam.svg": "art/",
    "assets/screenshots/pc-live.png": "screenshots/",
    "assets/screenshots/pc-follow.png": "screenshots/",
    "assets/screenshots/pc-mini-desktop.png": "screenshots/",
    "assets/screenshots/phone-live.png": "screenshots/",
    "assets/screenshots/phone-setup.png": "screenshots/",
    "assets/screenshots/phone-sideways.png": "screenshots/",
}


def newest_release() -> dict[str, str]:
    request = urllib.request.Request(f"https://api.github.com/repos/{REPOSITORY}/releases/latest")
    request.add_header("Accept", "application/vnd.github+json")
    if token := os.environ.get("GITHUB_TOKEN"):
        request.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as answer:
        release = json.load(answer)
    day = datetime.date.fromisoformat(release["published_at"][:10])
    values = {
        "version": release["tag_name"].removeprefix("v"),
        "date": f"{day.day} {day:%B %Y}",
        "release_url": release["html_url"],
    }
    for name, suffix in (("exe", "-setup.exe"), ("apk", ".apk")):
        package = next(a for a in release["assets"] if a["name"].endswith(suffix))
        values[f"{name}_url"] = package["browser_download_url"]
        values[f"{name}_size"] = f"{package['size'] / 1e6:.1f}&nbsp;MB"
    return values


class Loads(HTMLParser):
    """What the browser loads by itself, and the page's own anchors and links to them."""

    def __init__(self) -> None:
        super().__init__()
        self.files: list[str] = []
        self.links: list[str] = []
        self.ids: set[str] = set()

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        a = {key: value or "" for key, value in attrs}
        self.ids.add(a.get("id", ""))
        if tag == "a":
            self.links.append(a.get("href", ""))
        elif tag in ("img", "image", "script", "source", "iframe") or (tag == "link" and a.get("rel") != "canonical"):
            self.files.append(a.get("src") or a.get("href") or "")
        elif tag == "use":
            self.links.append(a.get("href", ""))


def check(page: Path) -> list[str]:
    text = page.read_text(encoding="utf-8")
    problems = [f"{part} was not filled in" for part in sorted(set(re.findall(r"{{\w+}}", text)))]
    loads = Loads()
    loads.feed(text)
    styles = re.findall(r'url\("?([^")]+)"?\)', (page.parent / "style.css").read_text(encoding="utf-8"))
    for name in loads.files + styles + [link for link in loads.links if not link.startswith(("https://", "#"))]:
        if re.match(r"(\w+:)?//|\w+:", name):
            problems.append(f"{name}: the page must not load anything from elsewhere")
        elif not (page.parent / name).is_file():
            problems.append(f"{name}: missing")
    problems += [f"{link}: no such place on the page" for link in loads.links if link[:1] == "#" and link[1:] not in loads.ids]
    return [f"{page.name}: {problem}" for problem in problems]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("out", type=Path)
    parser.add_argument("--url", default="https://kef-crosswire.com/", help="where the site will be")
    args = parser.parse_args()

    shutil.copytree(ROOT / "site", args.out, dirs_exist_ok=True)
    for source, target in SHARED.items():
        to = args.out / target / (Path(source).name if target.endswith("/") else "")
        to.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / source, to)

    values = {"site": args.url.rstrip("/") + "/", **newest_release()}
    pages = [args.out / page.name for page in sorted((ROOT / "site").glob("*.html"))]
    for page in pages:
        text = page.read_text(encoding="utf-8")
        for name, value in values.items():
            text = text.replace("{{" + name + "}}", value)
        page.write_text(text, encoding="utf-8", newline="\n")

    if problems := [problem for page in pages for problem in check(page)]:
        sys.exit("\n".join(["The website is not right:", *(f"  - {p}" for p in problems)]))
    print(f"Website for {values['version']} in {args.out}")


if __name__ == "__main__":
    main()
