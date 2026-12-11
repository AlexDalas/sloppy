# 0008: Send and download every music format (12 Dec 2026)

**Status:** decided by the maintainer, 12 Dec 2026; built the same day.

## Finding

The maintainer put a single bought elsewhere into the music folder
(`Foxes/Youth`: one MP3 of 10 MB and its `.lrc`). The send screen showed
"1 file, 0 MB": the send filter let through only the app's own kinds of
files (FLAC, lyrics, covers, rip logs, cue sheets), so the MP3 was skipped
and only the 1.6 KB lyrics file was offered. With decision 0007 (the same
music on every computer) that means anything not in FLAC never reaches the
other computer. Nothing was at risk: files the filter leaves out are never
touched on either side.

## Options

- **A. Send every common music format** (chosen). Ripping stays FLAC only
  (the 6 Dec decision); only what is copied changes.
- B. Stay FLAC only and say on the send screen what was skipped.

## Decision

A. Send and Download now carry FLAC, MP3, M4A/M4B (AAC and ALAC), AAC,
Ogg/Oga, Opus, WAV, AIFF, WavPack, APE and WMA
(`sloppy_sync::MUSIC_EXTENSIONS`), matched without regard to case
(`--ignore-case`), alongside lyrics, covers, rip logs and cue sheets.

Not changed: the app's own **Music** screen still shows FLAC only. Showing
other formats there (the player can already decode them) is a separate
step if wanted.
