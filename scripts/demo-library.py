#!/usr/bin/env python3
"""Developer tool: make a small, entirely made-up music library for the
screenshots in docs/images, so they show no real album art or lyrics.

    python3 scripts/demo-library.py <empty folder>
    SHOT_ALBUM=Night cargo run --release -p sloppy-app --example screens -- \
        <that folder> <data folder> <out folder>

Needs Pillow, sox and metaflac. Band names, titles, covers and lyrics are
invented; the audio is quiet noise, so the files stay small.
"""

import math
import random
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

# (artist, album, year, palette, style, track titles). The first has full
# tracks and lyrics: the album and now-playing screenshots use it.
ALBUMS = [
    ("The Copper Owls", "Night Bus Hymns", 2019, ("#1d2b53", "#ff8a3d", "#ffd166"), "moon",
     ["Last Stop Lullaby", "Window Seat", "Sodium Lights", "Fare Dodger Waltz",
      "Ring Road", "Driver, Don't Wait", "Terminus", "Fog on the Viaduct",
      "Small Change", "Morning Shift", "Home by Four"]),
    ("Marigold Signal", "Tidal Arcade", 2021, ("#0b6e4f", "#f2c14e", "#f78154"), "waves", ["Low Tide"]),
    ("Juniper Vale", "Slow Weather", 2017, ("#6c5b7b", "#c06c84", "#f8b195"), "rings", ["Drizzle"]),
    ("Neon Harbour", "Afterglow Parade", 2023, ("#2b2d42", "#ef233c", "#8d99ae"), "grid", ["Pier Lights"]),
    ("Static Orchard", "Second Bloom", 2015, ("#283618", "#dda15e", "#fefae0"), "petals", ["Graft"]),
    ("Lumen & Grey", "Glass Coast", 2020, ("#023047", "#8ecae6", "#ffb703"), "stripes", ["Shoreline"]),
    ("The Paper Comets", "Orbit Songs", 2012, ("#14213d", "#fca311", "#e5e5e5"), "orbit", ["Perihelion"]),
    ("Ada Fern", "Letters Unsent", 2022, ("#7f5539", "#ede0d4", "#b08968"), "rings", ["Postmark"]),
    ("Mossback", "Low Country", 2009, ("#344e41", "#a3b18a", "#dad7cd"), "waves", ["Fen"]),
    ("Kites Over Kelso", "Small Hours", 2018, ("#3a0ca3", "#f72585", "#4cc9f0"), "moon", ["3 A.M."]),
]

# Invented words for "Window Seat" (track 2, the one the screenshot plays);
# every demo song gets them.
LYRICS = """Breath on the glass and a town going by
Count every streetlight, one for each sigh
Ticket gone soft in the warmth of my hand
Somewhere the driver hums a song from a band
Nobody's waiting, nobody's late
Just the hum of the engine and the rain on the gate
Window seat, window seat
Hold me while the city sleeps
Window seat, window seat
Every road leads home to me
Shopfronts asleep in their shutters of grey
A fox on the corner looks the other way
I wrote your name in the fog on the pane
The bus took the corner, I wrote it again
Window seat, window seat
Hold me while the city sleeps
Window seat, window seat
Every road leads home to me
Doors sigh open and nobody climbs
The clock on the church has run out of chimes
And if I miss my stop, well, I won't mind
There's always another one further down the line
Window seat, window seat
Every road leads home to me""".split("\n")

SIZE = 1000


def hexrgb(h):
    return tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))


def cover(path, palette, style, seed):
    rnd = random.Random(seed)
    bg, a, b = (hexrgb(c) for c in palette)
    img = Image.new("RGB", (SIZE, SIZE), bg)
    d = ImageDraw.Draw(img)
    # A soft vertical gradient from the background towards the second colour.
    for y in range(SIZE):
        t = y / SIZE * 0.35
        d.line([(0, y), (SIZE, y)], fill=tuple(int(bg[i] * (1 - t) + a[i] * t) for i in range(3)))
    if style == "moon":
        d.ellipse([560, 140, 860, 440], fill=b)
        for i in range(6):
            y = 640 + i * 50
            d.rectangle([0, y, SIZE, y + 18], fill=a)
    elif style == "waves":
        for i in range(9):
            pts = [(x, 380 + i * 60 + 30 * math.sin(x / 90 + i)) for x in range(0, SIZE + 10, 10)]
            d.line(pts, fill=a if i % 2 else b, width=16)
    elif style == "rings":
        for r in range(420, 40, -60):
            d.ellipse([500 - r, 500 - r, 500 + r, 500 + r], outline=a if r % 120 else b, width=22)
    elif style == "grid":
        for i in range(0, SIZE, 100):
            d.line([(i, 0), (i, SIZE)], fill=a, width=4)
            d.line([(0, i), (SIZE, i)], fill=a, width=4)
        d.rectangle([300, 300, 700, 700], fill=b)
    elif style == "petals":
        for k in range(8):
            ang = k * math.pi / 4
            cx, cy = 500 + 220 * math.cos(ang), 500 + 220 * math.sin(ang)
            d.ellipse([cx - 150, cy - 150, cx + 150, cy + 150], fill=a if k % 2 else b)
        d.ellipse([400, 400, 600, 600], fill=bg)
    elif style == "stripes":
        for i in range(-SIZE, SIZE, 120):
            d.polygon([(i, SIZE), (i + 60, SIZE), (i + 60 + SIZE, 0), (i + SIZE, 0)], fill=a)
        d.ellipse([350, 350, 650, 650], fill=b)
    elif style == "orbit":
        d.ellipse([440, 440, 560, 560], fill=b)
        for r in (160, 280, 400):
            d.ellipse([500 - r, 500 - r, 500 + r, 500 + r], outline=a, width=6)
            ang = rnd.random() * 2 * math.pi
            x, y = 500 + r * math.cos(ang), 500 + r * math.sin(ang)
            d.ellipse([x - 30, y - 30, x + 30, y + 30], fill=b)
    img = img.filter(ImageFilter.GaussianBlur(1.2))
    img.save(path, quality=88)


def flac(path, seconds, tags):
    wav = path.with_suffix(".tmp.wav")
    subprocess.run(["sox", "-V1", "-n", "-r", "44100", "-b", "16", "-c", "2", str(wav),
                    "synth", str(seconds), "pinknoise", "vol", "0.004"], check=True)
    subprocess.run(["flac", "-s", "-f", "-o", str(path), str(wav)], check=True)
    wav.unlink()
    subprocess.run(["metaflac", "--remove-all-tags"]
                   + [f"--set-tag={k}={v}" for k, v in tags.items()] + [str(path)], check=True)


def main():
    root = Path(sys.argv[1])
    rnd = random.Random(7)
    for n, (artist, album, year, palette, style, titles) in enumerate(ALBUMS):
        folder = root / artist / f"{album} ({year})"
        folder.mkdir(parents=True, exist_ok=True)
        cover(folder / "cover.jpg", palette, style, n)
        for i, title in enumerate(titles, 1):
            seconds = rnd.randint(150, 260) if n == 0 else 30
            name = folder / f"{i:02} - {title}.flac"
            flac(name, seconds, {
                "ARTIST": artist, "ALBUMARTIST": artist, "ALBUM": album,
                "TITLE": title, "DATE": str(year), "TRACKNUMBER": str(i),
                "TRACKTOTAL": str(len(titles)), "DISCNUMBER": "1", "GENRE": "Indie",
            })
            # Every song has (the same invented) lyrics, so the album screen
            # shows no "find lyrics" buttons.
            step = seconds / (len(LYRICS) + 2)
            lines = [f"[{int(t // 60):02}:{t % 60:05.2f}] {w}"
                     for t, w in ((step * (k + 1), w) for k, w in enumerate(LYRICS))]
            name.with_suffix(".lrc").write_text("\n".join(lines) + "\n")
    print(root)


if __name__ == "__main__":
    main()
