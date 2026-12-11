# 0002: cyanrip 0.9.3.1 behaves differently from the plan in four ways

Date: 6 Dec 2026 · Status: **recorded; small corrections, no component change**

Found by running the AUR package `cyanrip 0.9.3.1-2` on Linux, and from the
README at tag v0.9.3.1.

1. **Paranoia flag.** `-P` takes an integer from 0 to 3 (3 = max, the default),
   not `-P max` as PLAN.md step 5 says. Use `-P 3`; the settings value "max" maps to 3.
2. **Offset is mandatory.** Without `-s`, a rip stops with
   `Offset is unset! To continue with an offset of 0, run with -s 0!`.
   Info mode (`-I`) does not need it.
3. **Exit code 0 on that failure.** The run above exited with status 0 and
   wrote no files. The runner must not trust the exit code alone: it must
   recognise known error lines and check that the expected files exist.
4. **Version string.** The 0.9.3.1 binary prints `cyanrip 0.9.3 (523e132)` for
   `-V`. The version check in `tools` must expect that string, not "0.9.3.1".

## Drive offsets (AccurateRip drive database, 6 Dec 2026)

| Drive (the maintainer's Linux PC) | Offset | Submissions |
| --- | --- | --- |
| HL-DT-ST BD-RE BP60NB10 (x2) | +6 | 277 |
| HL-DT-ST DVDRAM GP60NB50 (x2) | +6 | 637 |
| HL-DT-ST DVDRAM GP65NB60 | +6 | 1146 |

Windows (the Windows test PC, 8 Dec 2026): the same LG models, GP65NB60 and
GP60NB50, both +6 (confirmed by 5 fully verified rips). On Windows:

- `-d D:` (letter and colon) is the form cyanrip accepts; the app's
  `Drive.path` was already that, no change.
- The Windows exe reports `cyanrip 0.9.3 (063d848)` (Linux: `523e132`).
- Its AccurateRip lookup and `find-offset` fail for CDDB IDs ≥
  `0x80000000`: decision 0006.
- A read error (libcdio 007) ends the whole rip instead of being retried,
  and cyanrip sometimes then crashes (`0xC0000005`), leaving a log cut off
  at 4 or 8 KiB. Seen with four drives on one bus-powered hub and once
  with a marked disc. The app treats it as a failed rip.

## Also noted

- Info mode prints to stdout and needs no root on Linux (access comes from the
  udev `uaccess` ACL, not the `optical` group).
- The four discs tried were in neither MusicBrainz nor AccurateRip, so AccurateRip
  verification and `-f` offset detection still need well-known pressed CDs.
  Info-mode output from them is saved as fixtures in `crates/rip/tests/fixtures/info/`.

## More findings from the source (6 Dec 2026, M1 code)

- The exit code is `!!total_error_count`: 1 only for unreadable frames. All
  other failures exit 0 (see `docs/apis.md`).
- `Duration:` values have a garbage fractional part (`msec = tot - sec` in
  `utils.h`), so lengths are computed from `Samples:`.
- `-f` exits after the offset search; it never rips.
- `-Q` (eject) only ejects when there were no read errors.
- stdout is block-buffered when piped (no `setvbuf`), but cyanrip prints a
  progress line per frame, so updates still arrive many times per second.

## First hardware runs (6–7 Dec 2026, the maintainer's Linux PC)

- **MusicBrainz outage breaks cyanrip's own lookup.** `cyanrip -I` without `-N`
  stopped with `MusicBrainz query failed: 503 ...` and printed no disc info.
  Our runner always passes `-N` for info and rip; `-f` turns MusicBrainz off by
  itself (`cyanrip_main.c`, "disabling MusicBrainz").
- **`-f` measures drive offset + pressing offset.** (Since 11 Dec 2026 the
  app measures offsets itself and no longer runs `-f`; see decision 0006.) It only accepts a match with
  the highest-confidence AccurateRip entry for each track. On a disc in
  AccurateRip in the GP65NB60 (sr4) it reported **+594 on all 18 tracks**.
  594 = 6 + 588 (one sector), so this copy is most likely a different pressing
  from the most-submitted one, not a drive at +594. One disc cannot separate
  the two, so the app must not save a `-f` result as the drive offset on its
  own. Proposal: accept a measured offset only when it equals the published
  offset, or when 3 different discs agree (EAC does the same); otherwise keep
  the published offset and log the measurement.
- **A stuck read can last for days.** A paranoia-3 rip of that same disc sat at
  1% of track 1 for 17 minutes (cyanrip's ETA: ~14 days); k3b had also
  failed on it earlier. SIGINT did not stop cyanrip (blocked in a drive read);
  the 10 s grace then kill worked and `sloppy-rip` reported "the rip was
  stopped". The app needs a "no progress for N minutes" warning offering
  Stop or Skip this track (M3/M4), and must clean up the empty `disc/` folder
  left behind (0-byte `01.flac`, `rip.cue`, `rip.log`).

## First full rip (7 Dec 2026)

My Chemical Romance CD on sr0 (BP60NB10) at +6, paranoia max: 13/13 tracks
AccurateRip verified (v2 confidence 108–111), 0 read errors, about 9 minutes.
The real log differed from the hand-written fixtures in a way that mattered:

- In rip mode a track's section **starts with** `Track N ripped and encoded
  successfully!` (then `Summary:`, loudness, properties, checksums, metadata,
  files). There is no `Track N info:` header; that is info mode only.
- A track that fails gets **no section at all**, so the runner now counts the
  expected tracks from the header's `Disc tracks:` instead of from the sections
  present. (The old logic would have missed a failed track.)
- `Album Loudness Summary:` follows the last track.
- `End LSN:` can read `15211 (with offset: 15212)`.
- cyanrip writes ReplayGain and R128 tags (track and album) into the FLACs.
