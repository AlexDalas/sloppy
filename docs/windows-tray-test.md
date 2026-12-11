# Windows test: tray open / checking the drive (9 Dec 2026)

The app now asks a Windows drive about its tray with the SCSI command
TEST UNIT READY (read-only, nothing is written to the drive or disc). This
was only compile-checked from Linux. Please try it on the Windows test PC (or any
Windows PC with the LG drives), unelevated (not "Run as administrator").

## Build

Same as before on the PC: `cargo fast` from the project folder (or the
release build you used for M1).

## Steps (one drive is enough; two if you can)

1. Start the app with the drive **empty and closed**. Rip a CD screen:
   expected "No CD in the drive", drive list "Empty".
2. Press the drive's **own eject button** (not the app's). Within about
   2 seconds: "The tray is open", drive list "Tray open", button
   **Close the tray**.
3. Click **Close the tray**. Expected: "Checking the drive" with a spinner,
   then "No CD in the drive" a few seconds later.
4. Open the tray by hand again, put a CD in, push the tray in **by hand**.
   Expected: "Checking the drive", then "Reading the CD", then the album.
5. Eject with the app's **Eject** button, take the CD out, push the tray
   in by hand. Expected: "Tray open" → "Checking the drive" → "No CD".

## If something differs

- **Step 2 never shows "Tray open"** (only after the app's Eject): the
  drive or Windows did not answer the command. The app then falls back to
  remembering trays it opened itself, as before. Send the log file
  `%LOCALAPPDATA%\SloppyCDOrganiser\logs\` from that day.
- **Anything slow, a "insert a disc" Windows pop-up, or a rip failing**
  after these steps: note what you saw and send the log.
- Write down which steps passed in this file (or tell Claude), so
  `docs/milestones/M5.md` can be ticked.

## Results

Tested 10 Dec 2026 on Windows 11 Pro (unelevated), HL-DT-ST DVDRAM GP60NB50
USB on D:, `fast-dev` build.

- [x] Step 1
- [x] Step 2
- [x] Step 3 (after the fix below)
- [x] Step 4 (after the fix below)
- [x] Step 5

First run: step 3 went straight to "No CD", and step 4 stayed on "Tray
open" until "Reading the CD". A probe calling `drives::tray` every 250 ms
showed why: with a CD pushed in, the drive's answer took **20 s** while
Windows mounted the disc, and the CD screen waited with it. Fixed by asking
the drives off the CD task (see `docs/milestones/M5.md`); steps 3–5 then
passed. The first run's "cyanrip could not be started" was only cyanrip
missing from this PC (not in `tools\` or PATH). The retest used cyanrip
0.9.4-rc3 from PATH, not the pinned 0.9.3.1; disc reads worked.
