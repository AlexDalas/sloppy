#!/usr/bin/env python3
"""Gather what the installers ship next to the app into target/bundle-extra
(the packager config in crates/app/Cargo.toml takes it from there):

    target/bundle-extra/tools/      cyanrip, rclone (+ lib/ on Linux)
    target/bundle-extra/licences/   every licence and source note

    python3 scripts/stage-package.py windows-x64|linux-x64

Run scripts/fetch-tools.py first (and, on Linux,
scripts/build-cyanrip-linux.sh) so tools/bin/<platform> is filled in.
"""

import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> None:
    if len(sys.argv) != 2 or sys.argv[1] not in ("windows-x64", "linux-x64"):
        sys.exit("usage: stage-package.py windows-x64|linux-x64")
    platform = sys.argv[1]
    exe = ".exe" if platform.startswith("windows") else ""
    src = ROOT / "tools" / "bin" / platform
    out = ROOT / "target" / "bundle-extra"
    shutil.rmtree(out, ignore_errors=True)
    shutil.copytree(src / "tools", out / "tools")
    for tool in ("cyanrip", "rclone"):
        if not (out / "tools" / f"{tool}{exe}").is_file():
            sys.exit(f"{tool}{exe} is missing from {src / 'tools'}")
    shutil.copytree(ROOT / "packaging" / "licences", out / "licences")
    for f in (src / "licences").iterdir():
        shutil.copy2(f, out / "licences" / f.name)
    shutil.copy2(ROOT / "LICENSE", out / "licences" / "LICENSE.txt")
    third = ROOT / "target" / "THIRD-PARTY.html"
    if third.is_file():
        shutil.copy2(third, out / "licences" / "THIRD-PARTY.html")
    else:
        print("note: target/THIRD-PARTY.html not found (made by cargo about in CI)")
    for p in sorted(out.rglob("*")):
        if p.is_file():
            print(p.relative_to(out))


if __name__ == "__main__":
    main()
