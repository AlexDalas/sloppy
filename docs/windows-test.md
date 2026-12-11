# M1 Windows test (the Windows test PC)

**Done 8 Dec 2026**: 5/5 discs verified, results in `docs/milestones/M1.md`.
Kept for the next Windows run. What changed from the steps below:

- **One drive per USB port.** Four slim drives on one bus-powered hub
  failed together mid-rip.
- **AccurateRip:** the pinned Windows cyanrip says "not found" for about
  half of all discs (decision 0006). Judge rips with
  `cargo run -p sloppy-core --bin sloppy-cli -- verify <rip folder>`, not
  with cyanrip's own summary. `find-offset` cannot work on those discs; skip
  step 4 for the LG drives (+6 published).
- `sloppy-cli rip` checks AccurateRip itself and finds the offset from the
  drive model in cyanrip's info, so `--offset` is not needed there.
- The PC has no git, bash or `flac.exe`: run
  `scripts/check-theme-literals.sh` as its PowerShell equivalent, and check
  FLACs by playing them or with `sloppy-cli tag`.
- Windows PowerShell 5 writes files with a byte-order mark; use
  `[IO.File]::WriteAllText(path, text, (New-Object Text.UTF8Encoding $false))`
  for hand-written settings (the app now copes with a BOM anyway).
- The app exe is `sloppy-cd-organiser.exe`; it finds cyanrip and rclone in
  `target\debug\tools`. Its settings are in `%APPDATA%\SloppyCDOrganiser`,
  library and logs in `%LOCALAPPDATA%\SloppyCDOrganiser`.
- `sloppy-rip drives` now shows the drive model on Windows, so step 5's
  `--offset` is no longer needed.

Instructions for Claude Code running on the the Windows test PC, with the maintainer there.
Goal: finish the Windows half of M1 (see `docs/milestones/M1.md`). Linux is
already done: 5/5 CDs fully AccurateRip-verified on 7 Dec 2026.

Read `CLAUDE.md` first. The same rules apply here, plus:

- **Never touch a CD drive without asking the maintainer first.** Ask which drive and
  disc to use before every info, offset or rip run.
- **Run everything from a normal, non-administrator terminal.** Testing that
  cyanrip works without admin rights is one of the checks. Do not elevate.
- Only use the pinned cyanrip build below; check its SHA-256.
- Do not commit or push. Do not change app code beyond what is needed to make
  the test work; write down every change and every finding.

## What has to be shown (M1 acceptance, Windows half)

1. Rip at least **5 commercial CDs** with the LG drive, AccurateRip
   **Verified** on discs that are in the database.
2. **Disc IDs match MusicBrainz Picard** for the same discs.
3. **Drive model and offset recorded**; offset detection works.
4. cyanrip runs from a **standard (non-admin) Windows account**.
5. **Parser tests pass on saved Windows logs**; the pinned version is recorded.

## 1. Set up

1. Rust: install `rustup` (https://rustup.rs) with the default
   `stable-x86_64-pc-windows-msvc` toolchain. It needs the Visual Studio
   Build Tools "Desktop development with C++" workload; rustup's installer
   offers it.
2. Project: unzip the project folder the maintainer brought (no `target/` or
   `testdata/` inside). `cd` into it.
3. Build and run all checks:
   ```
   cargo build --workspace
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   ```
   Expected on Linux: 45 tests pass. The fake-cyanrip tests exercise the
   Windows-specific code paths (process spawning, cancel → kill) for the first
   time here, so failures are findings: record them in `docs/milestones/M1.md`
   and fix them only if the fix is clearly local.
4. cyanrip (pinned, from `tools/versions.toml`):
   ```
   mkdir target\debug\tools
   curl.exe -L -o target\debug\tools\cyanrip.exe https://github.com/cyanreg/cyanrip/releases/download/v0.9.3.1/cyanrip-win64.exe
   certutil -hashfile target\debug\tools\cyanrip.exe SHA256
   ```
   The hash must be
   `ea9075cad63ccecedfacefb8481c13b40d3ffb124a5c8c1bad7b408660a1c08d`.
   If it differs, stop and tell the maintainer. `sloppy-rip` finds it in the `tools`
   folder next to its own exe (or pass `--cyanrip <path>`).
5. Confirm the terminal is not elevated:
   `whoami /groups | findstr /i "S-1-16-12288"` must print **nothing**
   (that SID is the "High" integrity level of an elevated shell). Record the
   output of `whoami` and whether the account is an administrator account
   (`net user %USERNAME%`, "Local Group Memberships"): the check is
   "standard account", so if the Windows tester's account is an admin account, note it
   and run unelevated anyway; ideally also try a standard account.

## 2. Find the drive

```
cargo run -p sloppy-rip --bin sloppy-rip -- version
cargo run -p sloppy-rip --bin sloppy-rip -- drives
```

- `version` must say `cyanrip 0.9.3 (…)  (pinned version)`.
- `drives` lists drive letters (e.g. `D:`). On Windows it does not show the
  model, so the model comes from the info run below.

## 3. Disc info (ask the maintainer first)

```
cargo run -p sloppy-rip --bin sloppy-rip -- info -d D:
```

- **Unconfirmed:** whether cyanrip accepts `D:`. If it fails, try `-d D:\`
  and `-d \\.\D:`, and record which form works. If none work, run
  `target\debug\tools\cyanrip.exe -I -N -d D:` directly and save its output.
  The drive path form is a finding for `docs/decisions/0002-cyanrip-cli-findings.md`;
  if the app needs to change, fix `crates/rip/src/drives.rs` (`Drive.path`)
  and say so.
- Record the **Drive** line (model). Look the model up in the AccurateRip
  drive offset list (http://www.accuraterip.com/driveoffsets.htm); add it
  with its offset and submission count to `KNOWN` in
  `crates/rip/src/offsets.rs` and to the table in decision 0002.
- Save the raw output of `cyanrip.exe -I -N -d D:` for one disc as
  `crates/rip/tests/fixtures/info/windows-<model>-info.txt`.

## 4. Offset (ask the maintainer first; needs a disc that is in AccurateRip)

```
cargo run -p sloppy-rip --bin sloppy-rip -- find-offset -d D:
```

Takes about 6 minutes. Read decision 0002 first: a single measurement can be
off by whole sectors (588 samples) because of the pressing. If it matches the
published offset, good. If it differs by a multiple of 588, keep the
published offset. Otherwise measure on 2 more different discs.

## 5. Rip 5 CDs (ask the maintainer first, one disc at a time)

Use well-known, mass-market CDs that `info` reports as "in database".

```
cargo run -p sloppy-rip --bin sloppy-rip -- rip -d D: -o C:\Users\<user>\AppData\Local\Temp\sloppy-rip\<album> --offset <offset>
```

- `--offset` is needed because Windows does not report the drive model to
  `sloppy-rip` (published offsets for the maintainer's LG models are all +6; use the
  value found in step 3).
- The output folder must be new/empty.
- Expect "Accurately ripped: N/N" and "Read errors: 0". If a rip sits on the
  same percentage for more than about 5 minutes, press Ctrl+C once; it stops
  within about 10 s and removes the half-written files. Record it.
- Test-decode the files if `flac.exe` is available (`flac -t -s *.flac`);
  otherwise play one track.
- Copy each `disc\rip.log` to
  `crates/rip/tests/fixtures/log/windows-<model>-<album>.log`.

Record per disc: album, drive letter form used, tracks verified / total,
read errors, time taken, anything odd.

## 6. Picard disc ID check

Install MusicBrainz Picard (https://picard.musicbrainz.org). For each ripped
disc: put it in, choose **Tools → Lookup CD…**, pick the drive. Picard opens
the MusicBrainz lookup page; the disc ID is in that page's URL/title. It must
equal the `MusicBrainz:` line from `sloppy-rip info` for the same disc.
Record both.

## 7. Parser tests on the Windows logs

Add a test to `crates/rip/tests/parse_fixtures.rs` like
`real_rip_logs_from_all_three_drive_models`, over the Windows logs (expected
track counts, offset, `accurate == (n, n)`, `ripping_errors == Some(0)`,
every track `Verified`). Watch for Windows differences: `\r\n` line endings,
backslashes in the `File(s):` paths, the `System device:` value. Then run
all checks again (step 1.3).

## 8. Write it up

In `docs/milestones/M1.md`, under the acceptance checks: Windows version,
account type, drive model + offset, drive path form, the 5 discs with
results, Picard comparison, test results and any code changes. Update
`docs/STATUS.md`. Leave everything uncommitted and give the folder back to
The maintainer (zip it without `target\`).
