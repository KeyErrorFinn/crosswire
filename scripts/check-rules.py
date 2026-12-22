#!/usr/bin/env python3
"""Checks the repository rules that a machine can check (docs/RULES.md).

Run from anywhere:  python scripts/check-rules.py
Exits 1 and prints every problem it finds; CI runs it on every pull request.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
problems: list[str] = []


def fail(message: str) -> None:
    problems.append(message)


def tracked() -> list[str]:
    """Files in the repository, and new ones that would go in with the next `git add`."""
    out = subprocess.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout
    return [name for name in out.split("\0") if name and (ROOT / name).is_file()]


files = tracked()

# 1. Files that must never be committed: keys, prebuilt binaries, machine settings, agent hooks.
FORBIDDEN = re.compile(
    r"(^|/)(\.env(\..*)?|signing\.properties|local\.properties|\.cargo/config\.toml)$"
    r"|\.(jks|keystore|p12|pfx|pem|key|apk|aab|exe|msi|dll|so|wav)$"
    r"|(^|/)\.(?!github/)[^/]+/",
    re.IGNORECASE,
)
for name in files:
    if FORBIDDEN.search(name):
        fail(f"{name}: not allowed in the repository (keys, binaries, machine settings and agent hooks; docs/RULES.md)")

# 2. Personal details in text files: user names in paths, e-mail addresses, private keys, tokens.
GENERIC_USERS = {"<user>", "<you>", "<name>", "%username%", "$user", "user", "username", "you", "name", "public",
                 "default", "runner", "runneradmin", "vsts", "someone", "me", "example", "your-name"}
WIN_PATH = re.compile(r"[A-Za-z]:[\\/]+Users[\\/]+([^\\/\s\"'`]+)", re.IGNORECASE)
NIX_PATH = re.compile(r"(?<![\w.-])/(?:home|Users)/([^/\s\"'`]+)")
EMAIL = re.compile(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+")
OK_EMAIL = re.compile(r"(@\dx\.(png|webp|jpg)|@users\.noreply\.github\.com|@example\.(com|org|net)|^noreply@github\.com)$", re.I)
SECRET = re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----|gh[pousr]_[A-Za-z0-9]{30,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}")
TEXT_SUFFIXES = {".md", ".rs", ".toml", ".json", ".yml", ".yaml", ".js", ".mjs", ".cjs", ".html", ".css", ".kt", ".kts",
                 ".xml", ".ps1", ".py", ".nsh", ".txt", ".properties", ".svg", ".gradle", ".cfg", ".editorconfig", ""}
# Files that show example paths and addresses on purpose.
SKIP = {"scripts/check-rules.py", "docs/RULES.md", "docs/DOS-AND-DONTS.md", "THIRD_PARTY_NOTICES.md",
        "docs/THIRD_PARTY_LICENSES.md", "Cargo.lock", "scripts/charts/font-LICENSE.txt"}
for name in files:
    path = ROOT / name
    if name in SKIP or path.suffix.lower() not in TEXT_SUFFIXES:
        continue
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        continue
    for number, line in enumerate(text.splitlines(), 1):
        for match in WIN_PATH.finditer(line):
            if match[1].lower() not in GENERIC_USERS:
                fail(f"{name}:{number}: a user name in a path ({match[0]})")
        for match in NIX_PATH.finditer(line):
            if match[1].lower() not in GENERIC_USERS:
                fail(f"{name}:{number}: a user name in a path ({match[0]})")
        for match in EMAIL.finditer(line):
            if not OK_EMAIL.search(match[0]):
                fail(f"{name}:{number}: an e-mail address ({match[0]})")
        if SECRET.search(line):
            fail(f"{name}:{number}: looks like a key or token")

# 3. Pictures stay small.
for name in files:
    if name.lower().endswith((".png", ".jpg", ".jpeg", ".webp", ".gif", ".svg", ".ico", ".icns")):
        size = (ROOT / name).stat().st_size
        if size > 1_048_576:
            fail(f"{name}: {size // 1024} KB; pictures over 1 MB must be converted to WebP or shrunk")

# 4. The versions agree, and the changelog knows them.
def version_of(pattern: str, path: str) -> str | None:
    match = re.search(pattern, (ROOT / path).read_text(encoding="utf-8"), re.MULTILINE)
    return match[1] if match else None


cargo = version_of(r'^\[workspace\.package\][^\[]*?^version = "([^"]+)"', "Cargo.toml")
tauri = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8")).get("version")
android = version_of(r'versionName = "([^"]+)"', "android/app/build.gradle.kts")
if len({cargo, tauri, android}) != 1:
    fail(f"versions differ: Cargo.toml {cargo}, tauri.conf.json {tauri}, android versionName {android}")
changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
if cargo and not re.search(rf"^## {re.escape(cargo)} - \d{{4}}-\d{{2}}-\d{{2}}$", changelog, re.MULTILINE):
    fail(f"CHANGELOG.md has no '## {cargo} - YYYY-MM-DD' section")

# 5. The signing configuration reads the environment only.
gradle = (ROOT / "android/app/build.gradle.kts").read_text(encoding="utf-8")
if re.search(r'storePassword\s*=\s*"|keyPassword\s*=\s*"', gradle):
    fail("android/app/build.gradle.kts: a signing password is written into the file")

# 6. The shipped app does not open the browser's debugging port (src-tauri/smoke.conf.json does, for a test).
for name in ("src-tauri/tauri.conf.json", "src-tauri/installer.conf.json"):
    if "remote-debugging" in (ROOT / name).read_text(encoding="utf-8"):
        fail(f"{name}: opens the browser's debugging port")

if problems:
    print("Repository rules broken:\n")
    for problem in problems:
        print(f"  - {problem}")
    sys.exit(1)
print(f"Repository rules hold ({len(files)} files checked).")
