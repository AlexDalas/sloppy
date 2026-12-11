# cyanrip output fixtures

All real output is from cyanrip 0.9.3.1 (Arch/AUR) on the LG test drives.

- `info/linux-srN-info.txt`: **real** stdout of `cyanrip -I -N -d /dev/srN`
  (6 Dec 2026). Those discs are not in MusicBrainz or AccurateRip.
- `info/linux-sr0-ar-found-info.txt`: **real** info output (7 Dec 2026) for a
  disc that *is* in AccurateRip and MusicBrainz (My Chemical Romance, *Three
  Cheers for Sweet Revenge*), with barcode (MCN) and ISRCs.
- `log/linux-sr0-bp60nb10-verified.log`: **real** rip log of that disc
  (BP60NB10, offset +6, paranoia max, 7 Dec 2026): 13/13 AccurateRip verified,
  0 read errors.
- `log/synthetic-*.log`: **synthetic**, for cases no real rip has produced yet
  (mismatch, partly verified, not in database, retries). Rewritten on 7 Dec
  2026 to the real layout: in a rip log, "Track N ripped and encoded
  successfully!" heads each track's section, and a failed track has no
  section. Replace them with real logs when such rips happen (Linux and Windows).
- **Not in database, real (checked 11 Dec 2026):** the `log/windows-*.log`
  rips (8 to 10 Dec 2026) are real cyanrip logs in which AccurateRip found
  nothing for every track (the Windows lookup bug, decision 0006; cyanrip
  logs that case exactly as for a disc AccurateRip does not have), and
  `real_windows_rip_log` parses one as `NotFound`. The synthetic
  not-in-database log stays only as the fake cyanrip's script.
- `log/linux-sr1-gp60nb50-mismatch.log`: **real** mismatch (11 Dec 2026).
  My Chemical Romance, tracks 1 to 3, read on the GP60NB50 with offset 0
  instead of +6 on purpose (paranoia 0): AccurateRip has the disc and no
  pressing matches, so every track is "not found, either a new pressing, or
  bad rip". The same read was used to test offset measuring on a live drive.
