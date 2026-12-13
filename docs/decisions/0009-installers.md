# 0009: Installers (12 Dec 2026)

**Status:** decided by the maintainer, 12 Dec 2026: **1A** (Windows: NSIS
installer, per-user, no admin, plus a portable ZIP) and **2A** (Linux:
build the pinned cyanrip in CI and bundle it in the AppImage and the .deb).

Groundwork done (needed whatever is chosen): the app icon
(`packaging/icons`, drawn by `scripts/make-icon.py`), a script that fetches
the pinned cyanrip and rclone and checks their SHA-256
(`scripts/fetch-tools.py`), and the licences folder (`packaging/licences`).

Packaging tool: **cargo-packager** 0.11.8 (MIT/Apache-2.0), as PLAN.md
allows. One config makes the Windows installer, the .deb and the AppImage;
`resources` puts `tools/cyanrip` and `tools/rclone` next to the app, where
the app already looks (`sloppy_tools::BUNDLED_DIR`).

## 1. Windows: the plan says "MSI, per-user, no admin"

cargo-packager's MSI (WiX) has no per-user option: it installs into
Program Files and needs an administrator. Its NSIS installer has
`install_mode = currentUser`: installs into the user's own folder, no admin.

- **A. NSIS `.exe` installer, per-user, no admin, plus a portable ZIP
  (recommended).** Same result for the user as the planned MSI; uninstalls
  from Windows Settings like any app.
- B. A per-user MSI through our own WiX template (or cargo-wix). Works, but
  per-user MSIs are fiddly (WiX validation warnings, upgrade quirks) and
  are more to maintain, for no gain to a home user.
- C. cargo-packager's MSI as it is: needs an administrator to install.

## 2. Linux: where cyanrip comes from (decision 0001, deferred to now)

cyanrip publishes no Linux binary. Distro packages (12 Dec 2026):
Ubuntu 22.04 none, 24.04 0.9.2, 26.04 0.9.3.1; Debian 12 none, 13 0.9.3.1;
Fedora (and RPM Fusion) none; Arch only in the AUR.

- **A. Build the pinned 0.9.3.1 from source in CI (Ubuntu 22.04, for an old
  enough glibc) and bundle it, with the libraries it needs (FFmpeg,
  libcdio-paranoia, libmusicbrainz5, libcurl), in both the AppImage and
  the .deb (recommended).** The same cyanrip version everywhere, which the
  log parser is tested against; works on Fedora, which has no package.
  Cost: a cyanrip build step in the release workflow, and larger packages
  (roughly 30 to 50 MB more).
- B. Bundle nothing: the .deb depends on the distro's `cyanrip`, the
  AppImage uses the system one. Small and simple, but Ubuntu 22.04,
  Debian 12 and Fedora users have no package to install, and Ubuntu
  24.04's 0.9.2 is a version our parser was never tested on.
- C. Mixed: the AppImage bundles (as A), the .deb depends on the distro
  package (as B).

rclone is no problem: it has an official static Linux binary, bundled in
every option.

## Built (12 Dec 2026)

- `.github/workflows/release.yml`: a `v*` tag builds everything and
  attaches it to a **draft** GitHub release (checked and published by the
  maintainer); "Run workflow" builds without a release. Linux on Ubuntu
  22.04: `.deb` and `.AppImage`. Windows: the NSIS installer (`.exe`,
  per-user) and a portable ZIP. The release notes (`scripts/release-notes.py`)
  say what each file is for and give its SHA-256 and the licences.
- `scripts/build-cyanrip-linux.sh`: FFmpeg 7.1.6 (pinned in
  `tools/versions.toml`; cyanrip 0.9.3.1 needs 5.1 or newer, Ubuntu 22.04
  has 4.4) built small and LGPL-only (FLAC encoder and muxer, raw PCM, the
  ReplayGain, de-emphasis and HDCD filters), then cyanrip linked to look in
  `tools/lib`, where every library a distro may lack is copied (about
  55 MB). Built and tested on Arch: runs with an empty environment.
- `scripts/fetch-tools.py` (pinned downloads, SHA-256 checked),
  `scripts/stage-package.py` (gathers `target/bundle-extra`), the
  cargo-packager config in `crates/app/Cargo.toml`, and cargo-about
  (`about.toml`, `packaging/about.hbs`) for `THIRD-PARTY.html`, the
  licences of the Rust libraries.
- The .deb puts the app in `/usr/bin` and the tools in
  `/usr/lib/sloppy-cd-organiser/tools`; the app now looks there too
  (`sloppy_tools::bundled_dirs`). The AppImage uses the same layout.

Local results (Arch): .deb 73 MB, AppImage 68 MB, both with cyanrip and
rclone running from inside the package.

Fixed after the first fresh-install checks (12 Dec 2026: Windows 11 VM,
Ubuntu 24.04 VM, Debian VM, Fedora laptop):
- Windows needed the Visual C++ Redistributable (`VCRUNTIME140.dll`): the
  C runtime is now linked in (`+crt-static` in `.cargo/config.toml`).
- No icon on Windows: the `.exe` now carries `packaging/icons/icon.ico`
  (`crates/app/build.rs`, `winresource`, MIT), and the window has an icon.
- Linux showed a generic icon and "Unknown" for the window: the window's
  app ID is now `sloppy-cd-organiser` (`sloppy_core_api::APP_ID`), the
  desktop entry's name, and the entry has `StartupWMClass`.
- The `.deb` now has AppStream data (licence, links) and a Debian
  `copyright` file. Ubuntu's App Center may still say "unknown" for a
  `.deb` opened from a file, as it does not read either from local files.
- The Windows files are named `..._windows-x64-setup.exe` and
  `..._windows-x64-portable.zip`.

Workarounds, both in the workflow:
- cargo-packager 0.11.8 saves its downloaded AppImage tools as
  `rwxrw-r--`; appimagetool refuses the AppRun copied from them. The
  workflow fixes the mode and retries.
- linuxdeploy's `strip` fails on Arch's newer libraries (`.relr.dyn`);
  locally use `NO_STRIP=1`. Not an issue on Ubuntu 22.04.

Not yet checked: the Windows installer (built only in CI), and whether the
Windows cyanrip build's FFmpeg is LGPL or GPL (fine either way for a
GPL-3.0 app; `packaging/licences/README.txt` names FFmpeg).
