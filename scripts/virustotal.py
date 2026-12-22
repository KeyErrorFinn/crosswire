"""Scan release packages with VirusTotal and print the "VirusTotal" section for the release description.

    VT_API_KEY=<key> python scripts/virustotal.py <folder with the packages>

Each file is looked up by its SHA-256 first and uploaded only if VirusTotal has never seen it. Uploads are public:
only run this on files that are already (or about to be) public release assets. The free API allows 4 requests a
minute and 500 a day, so a release of two packages takes a few minutes.
"""

import argparse
import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

API = "https://www.virustotal.com/api/v3"
SMALL_UPLOAD_LIMIT = 32 * 1024 * 1024  # larger files need a one-off upload address
PACKAGE_SUFFIXES = (".exe", ".apk")
PAUSE = 16  # seconds between requests, to stay inside the free quota


def request(key: str, url: str, data: bytes | None = None, headers: dict | None = None):
    """One API call, paced for the free quota. Returns None for 404; retries when rate limited."""
    all_headers = {"x-apikey": key, "accept": "application/json", **(headers or {})}
    for _ in range(6):
        time.sleep(PAUSE)
        try:
            req = urllib.request.Request(url, data=data, headers=all_headers)
            with urllib.request.urlopen(req, timeout=600) as response:
                return json.load(response)
        except urllib.error.HTTPError as error:
            if error.code == 404:
                return None
            if error.code != 429:
                raise
            time.sleep(60)
    raise RuntimeError("VirusTotal kept answering 'too many requests'")


def stats_of(report: dict) -> dict:
    attributes = report["data"]["attributes"]
    return attributes.get("last_analysis_stats") or attributes.get("stats") or {}


def flagging_engines(report: dict) -> list[str]:
    """Names of the engines that call the file malicious or suspicious."""
    attributes = report["data"]["attributes"]
    results = attributes.get("last_analysis_results") or attributes.get("results") or {}
    return sorted(name for name, r in results.items() if r["category"] in ("malicious", "suspicious"))


def upload(key: str, path: Path) -> dict:
    url = f"{API}/files"
    if path.stat().st_size > SMALL_UPLOAD_LIMIT:
        url = request(key, f"{API}/files/upload_url")["data"]
    boundary = uuid.uuid4().hex
    head = (
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{path.name}"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode()
    body = head + path.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
    queued = request(key, url, body, {"content-type": f"multipart/form-data; boundary={boundary}"})
    analysis = f"{API}/analyses/{queued['data']['id']}"
    for _ in range(90):
        report = request(key, analysis)
        if report["data"]["attributes"]["status"] == "completed":
            return report
        time.sleep(20)
    raise RuntimeError(f"VirusTotal did not finish scanning {path.name}")


def scan(key: str, path: Path) -> tuple[str, dict, list[str]]:
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    report = request(key, f"{API}/files/{digest}")
    if report is None or not sum(stats_of(report).values()):
        report = upload(key, path)
    return digest, stats_of(report), flagging_engines(report)


def section(rows: list[tuple[str, str, dict, list[str]]]) -> str:
    lines = [
        "## VirusTotal",
        "",
        "Every package in this release was scanned with [VirusTotal](https://www.virustotal.com), which runs it past "
        "about 70 antivirus engines. Open a result to see each engine's verdict. Each SHA-256 below is the same one "
        "in `SHA256SUMS.txt`, so you can check that the file you downloaded is the one that was scanned.",
        "",
        "| File | SHA-256 | Result |",
        "|---|---|---|",
    ]
    for name, digest, stats, _ in rows:
        total = sum(stats.get(k, 0) for k in ("malicious", "suspicious", "harmless", "undetected"))
        flagged = stats.get("malicious", 0) + stats.get("suspicious", 0)
        lines.append(f"| `{name}` | `{digest}` | [{flagged} / {total} flagged](https://www.virustotal.com/gui/file/{digest}) |")
    for name, _, _, engines in rows:
        if engines:
            lines += ["", f"`{name}` is flagged by {', '.join(engines)}. Say what that engine is and why it is a false alarm."]
    lines += [
        "",
        "VirusTotal does not look inside every package format, so some engines mark a file \"unsupported\" rather than clean.",
    ]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("folder", type=Path, help="folder holding the release packages")
    args = parser.parse_args()
    api_key = os.environ.get("VT_API_KEY")
    if not api_key:
        sys.exit("Set VT_API_KEY to your VirusTotal API key.")
    packages = sorted(p for p in args.folder.iterdir() if p.name.endswith(PACKAGE_SUFFIXES))
    results = []
    for package in packages:
        digest, stats, engines = scan(api_key, package)
        print(f"scanned {package.name}", file=sys.stderr)
        results.append((package.name, digest, stats, engines))
    print(section(results), end="")
