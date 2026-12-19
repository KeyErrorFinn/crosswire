"""Draws the README's star and download history charts, in a hand-drawn style.

    GITHUB_TOKEN=... GITHUB_REPOSITORY=owner/name python scripts/charts/draw.py <folder>

The folder holds data.json (the history so far) and receives the four SVG files. Nothing is rewritten unless a count
changed or the day turned over, so the workflow that runs this only commits when there is something new.

GitHub dates every star, so that chart is whole from the first one. It keeps no history of downloads, so that chart
is built from the totals recorded in data.json.

The lettering is Patrick Hand (font-LICENSE.txt), kept as outlines in font.json so the charts look the same wherever
they are shown. Only the Python standard library is needed.
"""

import json
import math
import os
import random
import sys
import urllib.error
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from xml.sax.saxutils import escape

HERE = Path(__file__).parent
PACKAGES = (".exe", ".apk")
# Every reading is kept this long, then only the last of each day.
DETAILED = timedelta(days=14)


def api(path, accept="application/vnd.github+json"):
    request = urllib.request.Request(
        "https://api.github.com" + path,
        headers={"Accept": accept, "User-Agent": "readme-charts", "X-GitHub-Api-Version": "2022-11-28"},
    )
    if token := os.environ.get("GITHUB_TOKEN"):
        request.add_header("Authorization", "Bearer " + token)
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def pages(path, accept="application/vnd.github+json"):
    page = 1
    while True:
        batch = api(f"{path}?per_page=100&page={page}", accept)
        yield from batch
        if len(batch) < 100:
            return
        page += 1


def stamp(when):
    return when.strftime("%Y-%m-%dT%H:%M:%SZ")


def parse(text):
    return datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)


def package_downloads(releases):
    """Downloads of the installers and packages; checksums and source archives aren't someone installing the app."""
    return sum(
        asset["download_count"]
        for release in releases
        if not release["draft"]
        for asset in release["assets"]
        if asset["name"].lower().endswith(PACKAGES)
    )


def thin(points, now):
    kept = []
    for point in points:
        old = now - parse(point[0]) > DETAILED
        if old and kept and kept[-1][0][:10] == point[0][:10]:
            kept[-1] = point
        else:
            kept.append(point)
    return kept


def update(data, now, created, star_times, star_count, downloads):
    """The history with this reading added, or the history unchanged when there is nothing new to show.
    `star_times` is None when GitHub would not list who starred; the totals seen are then kept instead."""
    stars = data.get("stars", [])
    history = data.get("downloads", [])
    if (
        stars
        and history
        and stars[-1][1] == star_count
        and history[-1][1] == downloads
        and history[-1][0][:10] == stamp(now)[:10]
    ):
        return data
    if star_times is None:
        stars = thin((stars or [[created, 0]]) + [[stamp(now), star_count]], now)
    else:
        stars = [[created, 0]] + [[when, n] for n, when in enumerate(sorted(star_times), 1)]
        stars.append([stamp(now), len(star_times)])
    return {"stars": stars, "downloads": thin(history + [[stamp(now), downloads]], now)}


def read(repo, data, now):
    info = api(f"/repos/{repo}")
    try:
        starred = pages(f"/repos/{repo}/stargazers", "application/vnd.github.star+json")
        times = [entry["starred_at"] for entry in starred]
    except urllib.error.HTTPError as error:
        if error.code not in (401, 403, 404):
            raise
        print(f"::warning::GitHub would not list the stars ({error.code}); recording the total instead.")
        times = None
    count = len(times) if times is not None else info["stargazers_count"]
    downloads = package_downloads(pages(f"/repos/{repo}/releases"))
    return update(data, now, info["created_at"], times, count, downloads)


# ---- drawing ----------------------------------------------------------------------------------------------------

WIDTH, HEIGHT = 800, 520
LEFT, RIGHT, TOP, BOTTOM = 92, 760, 74, 440
THEMES = {
    "light": {"paper": "#ffffff", "ink": "#1f2328", "line": "#dd4528"},
    "dark": {"paper": "#0d1117", "ink": "#e6edf3", "line": "#ff6b4a"},
}


class Lettering:
    def __init__(self):
        font = json.loads((HERE / "font.json").read_text(encoding="utf-8"))
        self.em, self.glyphs, self.used = font["unitsPerEm"], font["glyphs"], set()

    def width(self, text, size):
        return sum(self.glyphs.get(c, self.glyphs["?"])[0] for c in text) * size / self.em

    def write(self, text, x, y, size, fill, anchor="start", turn=0):
        x_start = -self.width(text, size) * {"start": 0, "middle": 0.5, "end": 1}[anchor]
        scale, at, uses = size / self.em, 0, []
        for char in text:
            char = char if char in self.glyphs else "?"
            advance, outline = self.glyphs[char]
            if outline:
                self.used.add(char)
                uses.append(f'<use href="#g{ord(char)}" x="{at}"/>')
            at += advance
        spin = f" rotate({turn})" if turn else ""
        return (
            f'<g fill="{fill}" transform="translate({x:.1f} {y:.1f}){spin} translate({x_start:.1f} 0) '
            f'scale({scale:.5f} {-scale:.5f})">{"".join(uses)}</g>'
        )

    def definitions(self):
        return "".join(f'<path id="g{ord(c)}" d="{self.glyphs[c][1]}"/>' for c in sorted(self.used))


def wobble(points, seed, amount=1.3):
    """A path along the points that strays a little to each side, as a pen would. Its corners are rounded off a little."""
    rng = random.Random(seed)
    out = [points[0]]
    for (x0, y0), (x1, y1) in zip(points, points[1:]):
        length = math.hypot(x1 - x0, y1 - y0)
        steps = max(1, int(length / 14))
        for i in range(1, steps):
            t, push = i / steps, rng.uniform(-amount, amount)
            out.append((x0 + (x1 - x0) * t - (y1 - y0) / length * push, y0 + (y1 - y0) * t + (x1 - x0) / length * push))
        out.append((x1, y1))
    path = f"M{out[0][0]:.1f} {out[0][1]:.1f}"
    for (x0, y0), (x1, y1) in zip(out[1:], out[2:]):
        path += f"Q{x0:.1f} {y0:.1f} {(x0 + x1) / 2:.1f} {(y0 + y1) / 2:.1f}"
    return path + f"L{out[-1][0]:.1f} {out[-1][1]:.1f}"


def stroke(points, colour, width, seed, amount=1.3):
    return (
        f'<path d="{wobble(points, seed, amount)}" fill="none" stroke="{colour}" stroke-width="{width}" '
        'stroke-linecap="round" stroke-linejoin="round"/>'
    )


def scale_top(highest):
    """The value at the top of the chart and the gap between ticks: round numbers, about five of them."""
    rough = max(highest, 1) / 5
    unit = 10 ** math.floor(math.log10(rough)) if rough >= 1 else 1
    step = next(m * unit for m in (1, 2, 5, 10) if m * unit >= rough)
    return math.ceil(max(highest, 1) / step) * step, step


def count_label(value):
    return f"{value / 1000:g}K" if value >= 1000 else f"{value:g}"


def time_label(when, span):
    if span < timedelta(days=2):
        return when.strftime("%H:%M")
    if span < timedelta(days=300):
        return when.strftime("%b %d")
    return when.strftime("%b %Y")


def draw(points, title, measure, name, theme):
    colours, pen = THEMES[theme], Lettering()
    ink, line = colours["ink"], colours["line"]
    times = [parse(t) for t, _ in points]
    values = [v for _, v in points]
    first, last = times[0], times[-1]
    short = last - first < timedelta(hours=6)
    if short:
        first = last - timedelta(hours=6)
    span = last - first
    top, step = scale_top(max(values))

    def x(when):
        return LEFT + (RIGHT - LEFT) * ((when - first) / span)

    def y(value):
        return BOTTOM - (BOTTOM - TOP) * value / top

    body = [pen.write(title, WIDTH / 2, 42, 34, ink, "middle")]
    body.append(stroke([(LEFT, TOP - 8), (LEFT, BOTTOM), (RIGHT + 8, BOTTOM)], ink, 2.6, 1))
    for i in range(1, round(top / step) + 1):
        value = i * step
        body.append(stroke([(LEFT - 7, y(value)), (LEFT, y(value))], ink, 2.2, 10 + i, 0.4))
        body.append(pen.write(count_label(value), LEFT - 13, y(value) + 6, 19, ink, "end"))
    for i in range(5):
        when = first + span * (i / 4)
        body.append(stroke([(x(when), BOTTOM), (x(when), BOTTOM + 7)], ink, 2.2, 40 + i, 0.4))
        body.append(pen.write(time_label(when, span), x(when), BOTTOM + 28, 19, ink, "middle"))
    body.append(pen.write("Date", (LEFT + RIGHT) / 2, HEIGHT - 18, 23, ink, "middle"))
    body.append(pen.write(measure, 30, (TOP + BOTTOM) / 2, 23, ink, "middle", -90))

    plotted = [(x(t), y(v)) for t, v in zip(times, values)]
    if len(plotted) > 1:
        body.append(stroke(plotted, line, 3, 7, 0.9))
    end_x, end_y = plotted[-1]
    body.append(f'<circle cx="{end_x:.1f}" cy="{end_y:.1f}" r="4.5" fill="{line}"/>')
    body.append(pen.write(f"{values[-1]:,}", end_x - 4, end_y - 13, 22, ink, "end"))
    if short or last - times[0] < timedelta(days=2):
        note = f"Counting since {times[0].strftime('%b %d, %Y')}"
        body.append(pen.write(note, (LEFT + RIGHT) / 2, (TOP + BOTTOM) / 2, 21, ink, "middle"))

    box = pen.width(name, 20) + 46
    corner = [(LEFT + 16, TOP + 4), (LEFT + 16 + box, TOP + 4), (LEFT + 16 + box, TOP + 38), (LEFT + 16, TOP + 38)]
    body.append(f'<rect x="{LEFT + 16}" y="{TOP + 4}" width="{box:.1f}" height="34" fill="{colours["paper"]}"/>')
    body.append(stroke(corner + corner[:1], ink, 1.8, 90, 0.8))
    body.append(f'<rect x="{LEFT + 27}" y="{TOP + 17}" width="9" height="9" rx="2" fill="{line}"/>')
    body.append(pen.write(name, LEFT + 44, TOP + 27, 20, ink))

    described = escape(f"{title} of {name}: {values[-1]:,} on {times[-1].strftime('%b %d, %Y')}")
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}" '
        f'role="img" aria-label="{described}"><title>{described}</title><defs>{pen.definitions()}</defs>'
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="{colours["paper"]}"/>{"".join(body)}</svg>\n'
    )


def render(data, repo, folder):
    charts = {
        "stars": ("Star History", "GitHub Stars"),
        "downloads": ("Download History", "Package Downloads"),
    }
    for key, (title, measure) in charts.items():
        for theme in THEMES:
            file = folder / (f"{key}.svg" if theme == "light" else f"{key}-dark.svg")
            file.write_text(draw(data[key], title, measure, repo, theme), encoding="utf-8", newline="\n")


def main():
    folder = Path(sys.argv[1])
    folder.mkdir(parents=True, exist_ok=True)
    repo = os.environ["GITHUB_REPOSITORY"]
    saved = folder / "data.json"
    data = json.loads(saved.read_text(encoding="utf-8")) if saved.exists() else {}
    data = read(repo, data, datetime.now(timezone.utc).replace(microsecond=0))
    saved.write_text(json.dumps(data, indent=1) + "\n", encoding="utf-8", newline="\n")
    render(data, repo, folder)
    print(f"{data['stars'][-1][1]} stars, {data['downloads'][-1][1]} package downloads")


if __name__ == "__main__":
    main()
