# 0010: A second opinion on unmatched tracks (13 Dec 2026)

**Status:** asked for by the maintainer, 13 Dec 2026 ("Do 1 to 3, and do
the CUEtools database"). Built.

## Why

On the Ubuntu test VM, *POST HUMAN: NeX GEn* matched AccurateRip on no
track. Both reads gave the same audio with no read errors: the copy was
almost certainly fine, but the app could only guess. AccurateRip often has
just one pressing of a CD, while MusicBrainz lists two editions with this
table of contents.

## What was built

1. **A track that reads the same twice is still asked about when other
   tracks of the CD matched.** If the pressing is known, a mismatch that
   reads the same way twice can be a scratch. The question says the track
   read the same twice, and that it's probably fine if the CD looks clean.
   When no track matched, it's still taken as an unknown pressing and not
   asked about.
2. **"Same twice" only counts for a read with no read errors** (cyanrip's
   per-track `errors - N` count). The automatic careful read now uses at
   least paranoia 1, even when Settings has 0, so the second read comes
   from the disc and not from the drive's cache of the first.
3. **Other pressings in AccurateRip.** The record already holds every
   pressing it knows, but each one lines up at its own shift. The app finds
   the shift where most middle tracks match (`offset_search::best_shift`),
   then checks every track at that shift, with AccurateRip's skips at the
   start and end of the disc.
4. **The CUETools database (CTDB)** is a new outside service, a second list
   of other people's rips that often has more pressings
   (`docs/apis.md`). For each track, the app compares a CRC-32 with the
   entries' track CRCs at every shift within ±2939 samples. It uses a
   rolling CRC, so a track takes milliseconds.

Both checks (`sloppy_core::second_opinion`) run once per set of reads,
only on a complete rip of an audio-only CD, and only when some track isn't
confirmed:

- after the fast read, so a track they confirm isn't read again;
- after the careful re-read.

Tracks they confirm with at least 2 matching rips show
**"Verified (other pressing)"** (`TrackState::VerifiedElsewhere`). What
they found is added to the rip log, under "Second opinion", which is also
how a kept rip remembers it. A failed lookup only means no second opinion;
the rip carries on as before.

## Checked on real rips

`sloppy-cli verify` now runs the same step:

- *Three Cheers for Sweet Revenge* (Fedora, AccurateRip-verified): all
  13 tracks match another AccurateRip pressing (+12 samples) and CTDB
  (−511 samples, 3,862 rips).
- *OK Computer* (Windows): tracks 1 to 11 match both, at +18 samples.
  Track 12, the damaged one, matches neither, as it should.

*POST HUMAN* itself couldn't be checked here: its rip stayed on the VM.
CTDB has an entry for it (confidence 551, plus others), so a re-rip there
will show whether the Ubuntu copy is one of them.

## Privacy and etiquette

The lookup sends only the CD's table of contents (track start positions),
as the AccurateRip lookup does. It goes through the shared client with the
app's User-Agent. There is one lookup per CD, and the answer is reused
for the re-read.

## Licences

The CTDB contents are public domain. Only its HTTP answer is used, not its
LGPL code. No new crates.
