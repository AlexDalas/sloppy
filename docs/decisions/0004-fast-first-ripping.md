# 0004: Fast first read, careful re-read where AccurateRip disagrees

Date: 7 Dec 2026. Status: accepted by the maintainer ("yes, do the fast rip with
strict re-rip fallback, but also allow the user to change their paranoia").

## Finding

PLAN.md ripped every disc at cyanrip's most careful level (`-P 3`). On
The maintainer's drives that reads at about 2.8× (Avenged Sevenfold, 10 tracks: about
25 minutes), while every track then matched AccurateRip at confidence 9.
A paranoia-0 read of a 4:49 track took 58 s including start-up (about 5×,
so about 10–12 minutes an album, in line with other rippers).

## Decision

- Discs AccurateRip knows (`cyanrip -I` says `AccurateRip: found`) are read
  with `-P 0` and without eject. Every track AccurateRip does not confirm
  (mismatch, not in its database, unchecked) is then read again
  automatically at the careful level, replacing the fast copy in staging;
  only if that still does not match is the user asked, as before.
- Discs AccurateRip does not know are read carefully from the start
  (nothing could confirm a fast read).
- Settings → Ripping: "Rip fast, then re-read carefully..." (on by
  default) and "Careful reading" (paranoia 3 to 0, default 3).

## Eject

cyanrip cannot eject without ripping (`-I` turns `-Q` off; read from the
v0.9.3.1 source), so after a fast read that AccurateRip fully confirms, the
app ejects itself (found in testing: "Yes add it"): `sloppy_rip::drives::eject`, Linux
`CDROM_LOCKDOOR` 0 then `CDROMEJECT` (as util-linux `eject`), Windows
`IOCTL_STORAGE_EJECT_MEDIA` on the drive letter. The same call backs the CD
screen's Eject button (refused while the drive is ripped) and
`sloppy-rip eject -d <drive>`. A careful re-read still ejects through
cyanrip's `-Q`.
