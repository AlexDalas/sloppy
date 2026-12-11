#!/usr/bin/env python3
"""Developer tool: draw the app icon (a CD on the app's blue) into
packaging/icons: PNGs at the sizes the Linux packages use, and a
multi-size .ico for Windows. Needs Pillow.

    python3 scripts/make-icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw

BLUE = (0, 96, 192)  # Theme.accent (light)
DEEP = (0, 64, 140)
S = 1024


def draw():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    # Rounded square with a gentle top-to-bottom shade.
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([40, 40, S - 40, S - 40], radius=210, fill=255)
    shade = Image.new("RGBA", (S, S))
    sd = ImageDraw.Draw(shade)
    for y in range(S):
        t = y / S
        sd.line([(0, y), (S, y)], fill=tuple(int(BLUE[i] * (1 - t) + DEEP[i] * t) for i in range(3)) + (255,))
    img.paste(shade, (0, 0), mask)
    # The disc: white with a faint rainbow sheen, a groove ring and a hole.
    c, r = S // 2, 330
    d.ellipse([c - r, c - r, c + r, c + r], fill=(245, 248, 252, 255))
    sheen = [(255, 214, 102), (130, 210, 255), (200, 160, 255)]
    for k, col in enumerate(sheen):
        rr = r - 40 - k * 34
        d.arc([c - rr, c - rr, c + rr, c + rr], start=200 + k * 8, end=260 + k * 8, fill=col + (255,), width=22)
    d.ellipse([c - 120, c - 120, c + 120, c + 120], fill=(210, 220, 232, 255))
    d.ellipse([c - 52, c - 52, c + 52, c + 52], fill=(0, 0, 0, 0))
    # Punch the hole through to transparent.
    hole = Image.new("L", (S, S), 255)
    ImageDraw.Draw(hole).ellipse([c - 52, c - 52, c + 52, c + 52], fill=0)
    img.putalpha(Image.composite(img.getchannel("A"), Image.new("L", (S, S), 0), hole))
    return img


def main():
    out = Path(__file__).resolve().parent.parent / "packaging" / "icons"
    out.mkdir(parents=True, exist_ok=True)
    big = draw()
    for size in (32, 64, 128, 256, 512):
        big.resize((size, size), Image.LANCZOS).save(out / f"{size}x{size}.png")
    big.resize((256, 256), Image.LANCZOS).save(
        out / "icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    )
    print(out)


if __name__ == "__main__":
    main()
