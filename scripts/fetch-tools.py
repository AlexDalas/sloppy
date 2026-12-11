#!/usr/bin/env python3
"""Download the bundled tools pinned in tools/versions.toml, check their
SHA-256, and lay them out for the installers:

    tools/bin/<platform>/tools/cyanrip[.exe], rclone[.exe]
    tools/bin/<platform>/licences/...

Only the files it downloads are replaced; anything else in that folder
(the Linux cyanrip build) stays.

    python3 scripts/fetch-tools.py windows-x64
    python3 scripts/fetch-tools.py linux-x64
    python3 scripts/fetch-tools.py linux-x64 --check   (no download: print the plan)

A tool with no URL for the platform (cyanrip on Linux, decision 0001) is
skipped with a note. Any checksum mismatch stops with an error and leaves
nothing behind. Uses only the Python standard library.
"""

import hashlib
import io
import shutil
import sys
import tomllib
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLATFORMS = ("windows-x64", "linux-x64")


def download(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "sloppy-fetch-tools"})
    with urllib.request.urlopen(req, timeout=300) as r:
        return r.read()


def checked(name: str, url: str, sha256: str) -> bytes:
    data = download(url)
    got = hashlib.sha256(data).hexdigest()
    if got != sha256:
        sys.exit(f"{name}: checksum mismatch for {url}\n  expected {sha256}\n  got      {got}")
    print(f"{name}: {url} ({len(data) / 1e6:.1f} MB, SHA-256 ok)")
    return data


def main() -> None:
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if len(args) != 1 or args[0] not in PLATFORMS:
        sys.exit(f"usage: fetch-tools.py {{{'|'.join(PLATFORMS)}}} [--check]")
    platform, check = args[0], "--check" in sys.argv
    exe = ".exe" if platform.startswith("windows") else ""
    pins = tomllib.loads((ROOT / "tools" / "versions.toml").read_text())

    # Downloads go to a temporary folder first and are moved into place
    # only when every checksum matched; other files there (the Linux
    # cyanrip build) are left alone.
    out = ROOT / "tools" / "bin" / platform
    tmp = out.with_name(platform + ".partial")
    if not check:
        shutil.rmtree(tmp, ignore_errors=True)
        (tmp / "tools").mkdir(parents=True)
        (tmp / "licences").mkdir()

    for name in ("cyanrip", "rclone"):
        tool = pins[name]
        pin = tool.get(platform, {})
        if not pin.get("url"):
            print(f"{name}: no {platform} download pinned; skipped (see tools/versions.toml)")
            continue
        if check:
            print(f"{name} {tool['version']}: would fetch {pin['url']}")
            continue
        data = checked(name, pin["url"], pin["sha256"])
        if pin["url"].endswith(".zip"):
            with zipfile.ZipFile(io.BytesIO(data)) as z:
                inner = [n for n in z.namelist() if n.endswith(f"/{name}{exe}")]
                if len(inner) != 1:
                    sys.exit(f"{name}: expected one {name}{exe} in the zip, found {inner}")
                (tmp / "tools" / f"{name}{exe}").write_bytes(z.read(inner[0]))
                for n in z.namelist():
                    if Path(n).name.upper() in ("LICENSE", "LICENSE.TXT", "COPYING"):
                        (tmp / "licences" / f"{name}-LICENSE.txt").write_bytes(z.read(n))
        else:
            (tmp / "tools" / f"{name}{exe}").write_bytes(data)
        target = tmp / "tools" / f"{name}{exe}"
        target.chmod(0o755)
        (tmp / "licences" / f"{name}-SOURCE.txt").write_text(
            f"{name} {tool['version']} ({tool['licence']}), included as a separate program.\n"
            f"Source code: {tool['source_url']}\n"
        )

    if check:
        return
    for f in tmp.rglob("*"):
        if f.is_file():
            dest = out / f.relative_to(tmp)
            dest.parent.mkdir(parents=True, exist_ok=True)
            f.replace(dest)
    shutil.rmtree(tmp)
    print(out)


if __name__ == "__main__":
    main()
