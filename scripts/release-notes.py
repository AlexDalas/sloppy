#!/usr/bin/env python3
"""Write the GitHub release notes: what each file is for, its SHA-256, and
the licences of the app and of what it includes.

    python3 scripts/release-notes.py <folder with the release files> > notes.md

Tool versions come from tools/versions.toml. Used by .github/workflows/release.yml.
"""

import hashlib
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "https://github.com/AlexDalas/sloppy"


def what_for(name: str) -> str:
    if name.endswith("-setup.exe"):
        return "Windows 10 and 11: installer (no administrator needed)"
    if name.endswith("-portable.zip"):
        return "Windows 10 and 11: portable, no install (unpack and run)"
    if name.endswith(".deb"):
        return "Linux: Debian, Ubuntu and similar"
    if name.endswith(".AppImage"):
        return "Linux: any distribution (make it executable, then run it)"
    return ""


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    files = sorted(p for p in Path(sys.argv[1]).iterdir() if p.is_file())
    versions = tomllib.loads((ROOT / "tools/versions.toml").read_text())
    cyanrip = versions["cyanrip"]["version"]
    ffmpeg = versions["ffmpeg"]["version"]
    rclone = versions["rclone"]["version"]

    out = ["## Downloads", "", "| File | For |", "| --- | --- |"]
    out += [f"| `{p.name}` | {what_for(p.name)} |" for p in files]
    out += [
        "",
        "Windows shows a SmartScreen warning because the installer is not signed: "
        "choose **More info**, then **Run anyway**.",
        "",
        "## Checksums (SHA-256)",
        "",
        "| File | SHA-256 |",
        "| --- | --- |",
    ]
    out += [f"| `{p.name}` | `{sha256(p)}` |" for p in files]
    out += [
        "",
        "## Licences",
        "",
        f"**Sloppy CD Organiser** is free software under the "
        f"[GPL-3.0-or-later]({REPO}/blob/main/LICENSE). Source code: [{REPO}]({REPO}).",
        "",
        "Two tools are included and run as separate programs:",
        "",
        "| Tool | What it does | Licence |",
        "| --- | --- | --- |",
        f"| [cyanrip](https://github.com/cyanreg/cyanrip) {cyanrip} | Reads the CDs | "
        "LGPL-2.1. It is built with FFmpeg (LGPL-2.1-or-later) and libcdio and "
        "libcdio-paranoia (GPL-3.0-or-later), so the program as included is under "
        "GPL-3.0-or-later. |",
        f"| [rclone](https://rclone.org) {rclone} | Copies music to and from your server | MIT |",
        "",
        "Also in the app: [Slint](https://slint.dev) (user interface, under its GPL-3.0 "
        "option), Google's Material Icons (Apache-2.0), and Rust libraries, mostly under "
        "MIT or Apache-2.0 (some BSD, ISC, Zlib, MPL-2.0 and others; all listed).",
        "",
        f"On Linux, cyanrip comes with FFmpeg {ffmpeg}, built for this release without its "
        "GPL or non-free parts, and the libraries it needs.",
        "",
        "The full licence texts, the source of each tool, and the list of every Rust "
        "library are in the `licences` folder that comes with the app:",
        "",
        "- Windows: `licences` next to `sloppy-cd-organiser.exe`.",
        "- .deb: `/usr/lib/sloppy-cd-organiser/licences`.",
        "- AppImage: `usr/lib/sloppy-cd-organiser/licences` inside it "
        "(`--appimage-extract` to see it).",
        "",
        "Album data from [MusicBrainz](https://musicbrainz.org), covers from the "
        "[Cover Art Archive](https://coverartarchive.org) and Apple Music, lyrics from "
        "[LRCLIB](https://lrclib.net), checks against "
        "[AccurateRip](https://www.accuraterip.com) and the "
        "[CUETools database](http://db.cuetools.net).",
    ]
    print("\n".join(out))


if __name__ == "__main__":
    main()
