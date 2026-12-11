# 0006: The pinned Windows cyanrip cannot look up about half of all discs in AccurateRip

Date: 8 Dec 2026 (the Windows test PC). Status: **option 2 accepted and built**
(decided 8 Dec 2026: "fix that issue"). Option 1 (our own Windows cyanrip
build) is not wanted (11 Dec 2026); offset measuring is to be done without it,
see the update at the end.

## What was built

- `sloppy_rip::accuraterip` (pure): AccurateRip IDs and the CDDB ID from
  the TOC in the log, the URL, the record parser, and cyanrip's verdict
  rules. The parser now keeps each track's logged v1/v2/450 checksums.
- `sloppy_core::accuraterip::ArChecked`: wraps the ripper. After the disc
  info it marks a disc AccurateRip has as `Found` (so fast-first ripping
  works); after a rip it judges every ripped track. Records are cached per
  disc ID, so a re-read of a few tracks is judged too. A failed lookup
  leaves cyanrip's result. Used by the app, `cd_live` and `sloppy-cli rip`.
- `sloppy-cli verify <folder>` re-checks an existing rip.
- First real use: the MCR disc on Windows, 13/13 verified with the same
  confidences as the Linux rip of the same disc.

## Finding

On Windows every one of the five test discs said `AccurateRip: not found`,
including the My Chemical Romance disc (DiscID `CcIn7Q4pv122cwPiqQxlcmga9.s-`)
that verified 13/13 on Linux.

The cause is one line in the pinned source, `src/accurip.c:102`:

```c
uint32_t cddb_id = strtol(cddb_id_str, NULL, 16);
```

On Windows `long` is 32 bits, so `strtol` saturates every CDDB ID at or
above `0x80000000` to `0x7fffffff`. cyanrip then asks AccurateRip for a
file that does not exist (it also checks the ID inside the reply, line
187). On Linux `long` is 64 bits, so the same source works there.

Shown three ways:

- cyanrip's request through a local proxy:
  `GET .../f/6/5/dBAR-013-0012956f-00ba1ed6-7fffffff.bin`
  (the disc's CDDB ID is `B1094E0D`).
- The correct URL (`...-b1094e0d.bin`) returns 200, 3,640 bytes.
- All five Windows test discs have CDDB IDs from `8908C80B` to `D210950D`,
  all above `0x7FFFFFFF`. The first byte of a CDDB ID is a checksum of the
  track start times, so roughly half of all discs are affected.

Effect: on Windows these discs are ripped correctly but shown as "not in
AccurateRip", with no verification. `find-offset` cannot work on them
either. Rips are not damaged: cyanrip still writes every track's
`Accurip v1` and `Accurip v2` checksums to the log.

Upstream `master` has fixed it (the CDDB ID is computed as a `uint32_t`,
no `strtol`), but there is no release after v0.9.3.1 (June 2024).

## Options

1. **Build cyanrip for Windows ourselves** from a pinned upstream `master`
   commit (or v0.9.3.1 with a one-line patch, `strtol` → `strtoul`), cross-
   compiled in CI with mingw, and bundle that instead of the upstream exe.
   Fixes it at the source; also gets the data-track lookup fix on master.
   Cost: we own a Windows build of cyanrip and its FFmpeg/libcdio stack
   (the same work decision 0001 already expects for the Linux AppImage).
2. **Check AccurateRip ourselves** after each rip: compute the AccurateRip
   IDs from the TOC (we already have it), fetch the `dBAR` file through
   the shared HTTP client, and compare with the v1/v2 checksums cyanrip
   logs. About 100 lines plus tests; works with any cyanrip on any OS and
   lets the app retry a lookup that failed for network reasons. Cost: new
   network code, and our verdict can differ from cyanrip's log.
3. Keep the upstream exe and accept "not verified" on Windows for half of
   all discs. Not recommended: verification is a core promise of the app.

## Proposal

Option 2 now (it needs no new component and also covers a network blip
during a rip), and option 1 at M7 packaging together with decision 0001.

For the M1 acceptance runs on Windows the five rips were verified by hand
with exactly the option 2 method (`ar-verify.ps1`, kept in the M1 notes):
it reproduces cyanrip's own Linux results for the MCR disc checksum for
checksum and confidence for confidence.

## Update (11 Dec 2026): offset measuring without our own cyanrip

The maintainer would rather not maintain a cyanrip build (option 1), and
decided (11 Dec 2026) to use AccurateRip's published drive list instead of
our three hard-coded LG offsets. Built that day:

1. **AccurateRip's drive list.** Fetched the first time a drive has no
   offset (at most once per run), kept in the data folder, and matched on
   vendor and model (`sloppy_rip::offsets::DriveList`). The live list
   (4,783 drives) gives all three LG drives +6, as before, from the names
   cyanrip reports on Linux and Windows. The hard-coded list is gone. If
   the list cannot be fetched and no copy is kept, the drive is measured.
2. **Measuring in the app, for drives not on the list (or purged).** The
   app reads three tracks from the middle of the disc with offset 0
   (upstream cyanrip, `-s 0`, fast mode), and computes the middle track's
   AccurateRip v1 checksum at every offset in ±2,940 samples (it slides
   in constant time). The v2 checksum is computed where the v1 checksum
   or the 450th frame's checksum matched. Only whole-track matches count
   (`sloppy_rip::offset_search`, run by `ArChecked::find_offset`).
   `cyanrip -f` is no longer used by the app.

**Finding from the real test rips** (five discs ripped at +6, 11 Dec):
every pressing that shares a disc's table of contents matches at its own
offset, and the most confident match is often not the disc in the drive.
From these rips the most confident matches were +36 (A7X), +12 (MCR), -68
(NSYNC) and 0 (R.E.M.) away from the true offset; the true offset was among
every disc's matches. So the app keeps **all** of a disc's matches, and
trusts an offset once 3 discs share it and no other offset is shared as
widely (decision 0002's rule, applied to sets). On these discs: two discs
still share several offsets; three share only +6.

Not yet done: measuring on a live drive. The code that reads the three
tracks is the normal rip path. The checksum search was tested on the five
real rips and on synthetic audio.
