# Sloppy CD Organiser

Rust + Slint desktop app that rips CDs (via bundled cyanrip), tags them to Picard
quality, plays them, and copies them to a Navidrome server (via bundled rclone).
The full plan is in `PLAN.md`; milestone notes are in `docs/milestones/`.
**Current progress and open questions: `docs/STATUS.md`** (keep it up to date).

## Repo notes

- Cargo workspace; one crate per concern in `crates/<name>`, package names are
  prefixed `sloppy-` (a package called `core` would shadow Rust's `core`).
- App name lives only in `sloppy_core_api::APP_NAME`.
- Checks that CI runs (run them before calling something done):
  `cargo fmt --all -- --check`, `scripts/check-theme-literals.sh`,
  `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`.
- The GitHub repo (`AlexDalas/sloppy`) uses SHA-256 object IDs: clone it
  with a recent git, and use `actions/checkout@v6.0.3` or later in CI.
- Windows compile check from Linux (no CI yet):
  `cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings`.
  Since M2 the TLS stack (rustls + aws-lc) needs `x86_64-w64-mingw32-gcc`
  (Arch: `mingw-w64-gcc`, installed on a test PC). Without it, exclude
  every crate that depends on `sloppy-net` (`cargo tree -i sloppy-net`).
- Untagged test rips of 5 verified discs: `testdata/rips/` (git-ignored).
  `testdata/picard-check/` holds our tagged copies and Picard's for the M2 diff.
- Developer CLIs: `sloppy-rip` (crate `rip`, M1 spike) and `sloppy-cli`
  (crate `core`: rip, tag, lookup, picard-diff). Never point them at
  `~/Music` or a drive without asking the maintainer.
- Linux build needs ALSA, fontconfig and xkbcommon dev packages (see `.github/workflows/ci.yml`).
- Bundled tool versions and checksums: `tools/versions.toml`.
- Installers (decision 0009): `.github/workflows/release.yml` on a `v*` tag
  (draft release) or by hand. Locally on Linux:
  `scripts/build-cyanrip-linux.sh`, `python3 scripts/fetch-tools.py linux-x64`,
  `cargo about generate -o target/THIRD-PARTY.html packaging/about.hbs`,
  `python3 scripts/stage-package.py linux-x64`, then
  `cargo packager -p sloppy-app --release --formats deb,appimage`
  (cargo-packager 0.11.8, cargo-about 0.9.3 with `--features cli`).

## Instructions for Claude Code

Work milestone by milestone, in order, and do not start a milestone until the previous one's acceptance checks pass.

1. **Start of project:** create the workspace exactly as in Architecture. Pin current versions of every crate in the stack table, and pin the exact cyanrip and rclone versions that get bundled, recording their download URLs and checksums in \`tools/versions.toml\`.
2. **Research before coding** any external API: fetch the live docs for MusicBrainz WS/2, Picard tag mapping, iTunes Search API, Cover Art Archive, LRCLIB, and the cyanrip README and rclone docs for the pinned versions, and record the endpoints used in `docs/apis.md`.
3. **Boundaries:** UI code never calls network, disk or audio directly; it only sends `Command`s. Every external edge (cyanrip, rclone, HTTP, audio out, clock) is a trait with a fake for tests.
4. **Network etiquette:** one shared client, User-Agent `SloppyCDOrganiser/<version> ( <project URL> )`, MusicBrainz at most 1 request/second, honour `Retry-After` everywhere.
5. **Safety of user files:** never overwrite or delete music without an explicit user action; write to temp then rename; never touch files outside the configured music folder and sync target.
6. **Errors:** library crates use `thiserror`; the app maps each error to a plain-words message and one action. No `unwrap()` outside tests.
7. **Theming:** no colour or size literals outside `ui/theme.slint`.
8. **Definition of done per milestone:** acceptance checks ticked in this doc, CI green on both OSes, `cargo clippy -- -D warnings` clean, and a short `docs/milestones/Mx.md` noting what was built and any deviation from this plan.
9. **When something in this plan proves wrong** (a crate does not work, an API changed), stop, write the finding and a proposed alternative in `docs/decisions/`, and ask the maintainer before switching components.

**Decisions from the maintainer (6 Dec 2026):**

- **Name:** Sloppy CD Organiser for now; it may change, so keep it in one constant. Include the Slint attribution. App licence: GPL-3.0-or-later (decided 9 Dec 2026).
- **Server:** Navidrome currently receives files over SFTP. Unraid-friendly options are welcome; SMB with a share user is recommended, SFTP stays supported.
- **Formats:** FLAC only. The app's job is to put FLACs with lyrics and covers on the server; phones stream from Navidrome.
- **Hardware:** both users have LG USB drives. The maintainer uses Linux, the Windows tester uses Windows; test on both from M1.
- **Prefer proven tools** for reading CDs and copying to the server over new implementations: hence cyanrip and rclone. Do not write custom drive or transfer code without asking the maintainer first.

**Decision from the maintainer (9 Dec 2026):** the app is **GPL-3.0-or-later** (`LICENSE`,
`license` in the workspace `Cargo.toml`). The repo goes on GitHub. Slint may
now be used under its GPL-3.0 option; keep the `AboutSlint` attribution anyway.
New dependencies must be GPL-3.0-compatible (no GPL-2.0-only, no
non-commercial licences).

**Decisions from the maintainer (7 Dec 2026), for M2 tagging:**

- **Genres:** written, but sensible: MusicBrainz curated genres only (not
  free-form tags), using Picard's rule (votes merged from recording, release
  and release group; keep genres with at least 90% of the top genre's votes;
  title case; sorted) capped at 3; artist genres only if none were found.
  Genres are per track, as Picard does ("whatever Picard normally does").
- **ENCODEDBY:** `SLCDORG` (fixed identifier; excluded from the Picard diff).
- **Credits:** written (Picard's default release relationships, e.g. producer).
- **ReplayGain:** always write track and album values (`REPLAYGAIN_*`). Keep
  cyanrip's measurements; drop `R128_*` (Opus-only). Album gain must be
  re-measured over the whole album when only some tracks are re-ripped.

**Settled:** the LG drive models are recorded in M1; SMB with a share user is the recommended way to send, SFTP stays supported.

