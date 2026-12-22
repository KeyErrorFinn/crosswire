#!/usr/bin/env python3
"""Checks that the Content Security Policies allow what the pages do, and nothing they don't need.

Two pages have one: the PC app (src-tauri/tauri.conf.json, for every page in ui/) and the phone page (a meta tag in
phone-web/index.html). A policy that is too narrow breaks things quietly: once the PC app's commands all took Tauri's
slow fallback because `connect-src` did not name `http://ipc.localhost`. This is a static check;
scripts/smoke-app.mjs starts the built app and looks at its page under the real policy.
"""

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
problems: list[str] = []


def parse(policy: str) -> dict[str, list[str]]:
    parts = (p.split() for p in policy.split(";"))
    return {words[0]: words[1:] for words in parts if words}


def check(name: str, policy: str, folder: str, needs: list[tuple[str, str, str]]) -> None:
    directives = parse(policy)

    def allowed(directive: str) -> list[str]:
        return directives.get(directive, directives.get("default-src", []))

    if "'unsafe-eval'" in policy:
        problems.append(f"{name}: allows 'unsafe-eval'; nothing here needs it")
    if "'unsafe-inline'" in allowed("script-src"):
        problems.append(f"{name}: allows inline scripts; keep scripts in files")
    if directives.get("default-src") not in (["'self'"], ["'none'"]):
        problems.append(f"{name}: default-src should be 'self' or 'none'")
    for directive in ("base-uri", "form-action"):  # these two do not fall back to default-src
        if directives.get(directive) != ["'none'"]:
            problems.append(f"{name}: {directive} should be 'none'")
    for directive, sources in directives.items():
        for source in sources:
            if source == "*" or (re.match(r"https?:", source) and source != "http://ipc.localhost"):
                problems.append(f"{name}: {directive} lets in {source}; nothing here comes from the internet")

    pages = sorted((ROOT / folder).glob("*.html"))
    code = "\n".join(p.read_text(encoding="utf-8") for p in pages + sorted((ROOT / folder).glob("*.js"))
                     + sorted((ROOT / folder).glob("*.css")))
    for pattern, directive, wanted in needs:
        if re.search(pattern, code) and wanted not in allowed(directive):
            problems.append(f"{name}: {folder} uses /{pattern}/, so {directive} must allow {wanted}")
    for page in pages:
        html = page.read_text(encoding="utf-8")
        if re.search(r"<script(?![^>]*\bsrc=)[^>]*>", html) or re.search(r"<[^>]+\son[a-z]+\s*=", html):
            problems.append(f"{folder}/{page.name}: has an inline script or handler, which the policy blocks")


app = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))["app"]["security"]["csp"]
check("PC app", app, "ui", [
    (r"\binvoke\(", "connect-src", "ipc:"),
    (r"\binvoke\(", "connect-src", "http://ipc.localhost"),
    (r"data:image/", "img-src", "data:"),
    (r"createObjectURL", "img-src", "blob:"),
])

page = (ROOT / "phone-web/index.html").read_text(encoding="utf-8")
tag = re.search(r'<meta http-equiv="Content-Security-Policy" content="([^"]+)"', page)
if tag:
    check("phone page", tag[1], "phone-web", [
        (r"new WebSocket\(", "connect-src", "ws:"),
        (r"data:image/", "img-src", "data:"),
        (r"srcObject", "media-src", "mediastream:"),
    ])
else:
    problems.append("phone-web/index.html has no Content-Security-Policy")

if problems:
    print("Content Security Policy problems:\n")
    for problem in problems:
        print(f"  - {problem}")
    sys.exit(1)
print("Both Content Security Policies cover what the pages use.")
