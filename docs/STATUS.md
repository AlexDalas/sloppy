# Where the project is up to

Last updated: 11 Dec 2026 (M7: first-run welcome, the rest of Settings, accessibility)
`docs/milestones/` and `docs/decisions/`.

| Milestone | State |
| --- | --- |
| M0 Skeleton | **Done.** Window, light/dark/system theme, settings, logging. CI green on GitHub for Linux and Windows (12 Dec 2026). |
| M1 Ripping spike | **Done on both OSes.** Linux 5/5 (7 Dec); Windows 5/5 fully verified on the Windows test PC (8 Dec), unelevated, disc IDs match Picard. The Windows cyanrip can't look discs up in AccurateRip, so the app now checks AccurateRip itself (decision 0006). |
| M2 Metadata | **Done.** Your Picard run: all 5 albums identical to Picard on the same release, genres included; two bugs it found are fixed. A real `sloppy-cli rip` (BMTH, 7 Dec) went start to finish: 9/9 AccurateRip-verified, Picard tags, cover, 9 synced lyrics. |
| M3 Covers and lyrics | **Done on Linux.** Covers: Apple 1200×1200 for 17 of 20 popular albums, the other 3 from the Cover Art Archive. Lyrics: 58 of 59 tracks on the test albums got synced lyrics; the instrumental one got nothing, as intended. |
| M4 Library and playback | **Done.** Your 6,093-track library indexes in 1.5 s; gapless confirmed by ear; all screens, synced lyrics, media keys. Your first-look fixes are in (one click, wrapping lyrics, Sort by, icons). Colours are final (no style guide, 10 Dec). |
| M5 Rip UI | **Done (9 Dec).** Multi-drive and cable tests passed (lyrics now catch up after an offline rip); drive drop-outs are explained and the rip carries on when the drive is back. The observed session moved to M7. |
| M6 Send to server | **Done (9 Dec).** SMB and SFTP sends of 51.7 GB with stop and carry on, a no-change send in about 2 s, albums in Navidrome with covers and lyrics. The 12 older root-owned folders needed a manual permissions fix. |
| M7 Polish and release | **In progress.** Done: observed session (9 Dec), Copy diagnostics and the update check (10 Dec), first-run welcome, the rest of Settings and the accessibility pass (11 Dec). Colours are final (no style guide); installers unsigned, built on GitHub. Offset measuring without our own cyanrip done (11 Dec: AccurateRip's drive list, and measuring in the app for unlisted drives). Real not-in-database logs: covered by the Windows logs. Same music on every computer (decision 0007, option A with a trash), a real mismatch log and the user guide and README done (11 Dec). Repo on GitHub with CI green on both OSes (12 Dec). Installers built (12 Dec, decision 0009): release workflow, Linux .deb and AppImage tested locally; the Windows installer is built only in CI. First release run done; draft v0.1.0 made (12 Dec). Fresh-install checks (12 Dec): Fedora AppImage flawless; fixes for the Windows runtime DLL, icons and app name, the release file names, size wording, a refused keychain (now kept for the run), and an empty careful re-read replacing a good first read (decision 0009, "Fixed after"). The Ubuntu VM rip (POST HUMAN: NeX GEn) disagreed with AccurateRip on every track, but both reads gave the same checksums with no errors; MusicBrainz has two editions with this TOC and AccurateRip one pressing, so it is most likely a pressing AccurateRip lacks. Such tracks now show "Same on both reads" and are not asked about. Second round (12 Dec): a damaged kept rip is explained and can be removed; clearer AccurateRip question. Second opinion (13 Dec, decision 0010): a rip AccurateRip doesn't confirm is checked against its other pressings and the CUETools database ("Verified (other pressing)"); "same twice" needs an error-free read at paranoia 1 or more, and is still asked about when other tracks matched. Left: rebuild the draft and check it (a POST HUMAN re-rip on the Ubuntu VM would test the CUETools check on that pressing). |

## M1: what is left

Nothing. Its two leftovers (`find-offset` on Windows with our own cyanrip
build; real logs for the hand-written mismatch and not-in-database
fixtures) are now M7 items in `PLAN.md`.

## Windows findings (8 Dec 2026, the Windows test PC)

- The pinned Windows cyanrip asks AccurateRip for the wrong file for about
  half of all discs (all 5 test discs). The app now does the AccurateRip
  check itself, on both OSes (decision 0006; your "fix that issue").
- Four slim drives on one bus-powered USB hub fail together; one drive per
  port works. A read error ends the whole rip on Windows (Linux retries);
  the app reports it and a retry works.
- Fixed on the PC: invisible text boxes on the light theme; light-grey
  boxes and drop-downs on the dark theme when Windows is light; a cancel
  now stops cyanrip/rclone at once on Windows; Windows-safe names can't be
  turned off on Windows; a `settings.toml` with a byte-order mark loads.
- Your calls, done: library, thumbnails and logs in `%LOCALAPPDATA%`
  (settings stay in `%APPDATA%`; old files are moved over once on first
  start). Drives are named "F: HL-DT-ST DVDRAM GP65NB60" (letter kept),
  and mounted ISO files are not listed as drives.
- **For M5:** release scoring gives a 3-CD box set and the single CD the
  same score (OK Computer: Picard picked the box, we picked the single CD,
  which is the right one, by luck).
- Fixed after your test: the window jumping between the 125% laptop and
  the 100% monitor and ending up below its minimum size; the small
  window's drive menu not picking a drive. The window now opens centred
  and fits small screens (size unchanged, 1100 x 720).
- Fixed after your recording (GLITCH.mp4): dragging between the monitors
  twitched sideways and flickered. It now changes size once per crossing,
  around the mouse pointer, like a browser window (you checked it).
- Windows code review, all fixed: the window opens inside the screen
  less the taskbar (wherever the taskbar is); minimum height 600 → 520 so
  it fits a test 1366 x 768 laptop at 125%; the Windows media overlay now
  shows the song (a cover path bug hid everything); media keys can no
  longer miss a slow start; titles like "Con. Air" get safe file names;
  old Roaming data no longer warns on every start. Worth a look on the Windows tester's
  laptop: the window at its minimum height.
- A stopped send on Windows can leave rclone `*.partial` files on the
  share (rclone is killed, not asked to stop). Harmless; see M6.

## Findings so far (all recorded in decision 0002)

- cyanrip's exit code can't be trusted; we read its log instead.
- Offset search on one disc gave +594 (= +6 plus one sector): a different
  pressing, not a different drive. The app now only trusts a measured offset
  if it matches the published one or 3 different discs agree.
- A bad disc can hang a rip for days. Stopping works (polite stop, then force
  after 10 s), and a stopped rip now cleans up after itself. The CD
  screen warns when a rip has not moved for 3 minutes (8 Dec, M5).
- MusicBrainz rejects the `inc=media` the plan used for disc ID lookups;
  corrected in `docs/apis.md`.

## M5: what is left

1. **First real run: done (7 Dec).** The real core on `/dev/sr4` (NSYNC,
   Greatest Hits): best-fit release picked on its own, 16/16 verified,
   lyrics for 16, 1200×1200 cover, staging cleaned up
   (`cargo run --release -p sloppy-app --example cd_live -- <drive> <music> <data>`).
2. **Multi-drive run on real drives: passed (9 Dec).** Two albums at
   once, both with the right names and tags.
3. **Network-cable test: passed (9 Dec)**, with one gap now fixed: the
   rip finished and was filed, but its lyrics were missed silently. Now
   the summary says so and the lyrics are downloaded by themselves once
   online; the album view shows songs without lyrics, with download
   buttons (see M5, 9 Dec).
4. **Observed session:** done (9 Dec; counted under M7).
6. **Windows tray check: passed (10 Dec)**, all 5 steps, GP60NB50,
   unelevated (`docs/windows-tray-test.md`). It found one bug, now fixed:
   the drive took 20 s to answer while a CD went in, and the screen sat
   on "Tray open" meanwhile; the drives are now asked off the CD task.
   The test `album_already_there_skip_keeps_the_old_one` failed on
   Windows only (it expected `/` in the album path); fixed 10 Dec.
   "Copy diagnostics" now works (M7, 10 Dec).
5. **Project URL** for the User-Agent: done (9 Dec 2026), every request
   now sends `SloppyCDOrganiser/0.1.0 ( https://github.com/AlexDalas/sloppy )`.

## Questions waiting for the maintainer

- None right now.

## Decided

- 12 Dec 2026 (the maintainer): Send and Download carry every common music
  format, not only FLAC (decision 0008). Ripping stays FLAC only.

- 11 Dec 2026 (the maintainer): same music on every computer is option A
  of decision 0007, with a trash folder offered after each transfer and
  emptied only on request, and "Download first" (blue) or "Send anyway".

- 9 Dec 2026 (the maintainer): the app is GPL-3.0-or-later (full text in
  `LICENSE`, `license` in every crate's `Cargo.toml`, one line on the
  About page). The repo goes on GitHub. Every current dependency is
  compatible (checked: MIT/Apache/BSD/ISC/Zlib, MPL-2.0 Symphonia, Slint
  GPL-3.0 option); cyanrip (LGPL-2.1) and rclone (MIT) stay separate
  programs.

- 8 Dec 2026 (Windows): data (library, thumbnails, logs) in
  `%LOCALAPPDATA%`, settings in `%APPDATA%`. Drives on Windows show the
  model but keep the letter first ("F: HL-DT-ST DVDRAM GP65NB60").

- 7 Dec 2026: genres on (sensible), `ENCODEDBY=SLCDORG`, credits written,
  ReplayGain always written. Genres per track, exactly as Picard does. Details in CLAUDE.md and `docs/apis.md`.
- 7 Dec 2026: naming is the user's choice (presets plus own pattern, like
  K3b); default `Album Artist/Album/01 - Title.flac`.
- 7 Dec 2026: finish M2 and M3 before any UI.
- 7 Dec 2026: cover source is a setting; Apple first by default (Apple's
  terms noted). Multi-disc albums go in `Album Artist/Album/Disc 0X/`.
- 7 Dec 2026: Symphonia 0.5.5 through rodio is fine (decision 0003).
- 7 Dec 2026: sample-rate conversion moved from rodio to rubato 5.1.0
  (decision 0005): rodio's crackled on 48 kHz sound cards.
- 7 Dec 2026: best-fit release is used automatically, "Change album"
  to pick another; eject when done is a setting (default on); fallback
  CD databases after MusicBrainz (CD stubs, GnuDB like K3b).
- 7 Dec 2026: GnuDB email is entered by each user in Settings.
- 7 Dec 2026 (second look): all drives read at start and rip in parallel
  (WMP-style tabs); lyrics ranked by how well their length fits; Change
  release searches by name when there is no disc ID; more settings incl.
  music folder; full-screen Now Playing from the bar; smallest window
  960 × 600.
- 7 Dec 2026 (third look): Now Playing fills the window, not the screen;
  drives read via udev (empty and open trays seen correctly); covers can
  be changed from the album view (Apple, Cover Art Archive, own picture);
  spinners while looking things up; music folder change clears the screen.
- 7 Dec 2026: offline rips wait in the hidden staging folder ("Waiting for
  their album info") and are filed once looked up; only fully tagged albums
  reach the library.

- 7 Dec 2026 (fourth look): lyrics go beside the songs by default, not
  inside them; unsynced lyrics are saved as `.txt` (synced stay `.lrc`).
  Click the cover on the CD screen to change it. Album view shows the
  files' format, size and bitrate (the library index rebuilds once for
  this). Icon buttons with tooltips for rescan, edit album, change
  release, eject, change album; a back arrow slides in before "Music"
  while an album is open.

- 7 Dec 2026 (fifth look): "Change release" matches songs by recording,
  title, then file name, never by old disc/track numbers (2 LPs → 1 CD
  mixed up the tags of a Foo Fighters album); unsure → nothing written.
  Two copies of a release in different folders are two albums. Settings
  in parts that open and close; album grids fill the width; bitrate per
  song in the album view.

- 7 Dec 2026: no "Loading the CD..." state. It would need the app to ask
  the drive for its status (a new kind of drive access); the maintainer chose
  wording only: the empty-drive text says a CD takes a few seconds to
  show up after the tray closes.

- 7 Dec 2026 (code review fixes): plain lyrics count as "in use" (`.txt`
  read too); with lyrics set to "Not saved" picking lyrics deletes
  nothing; the other kind's file (`.lrc`/`.txt`) is removed only after
  the new one is saved. Index rebuilds keep "Recently added" dates.
  "Change release" pairs leftover songs by order only when nothing matched
  by name (or one is left); file names lose only the track number
  ("03 - 7 Seconds"). The CD cover picker opens even with no covers
  found, for "picture of my own"; a cover picked after filing started
  says it was not used. Sizes round ("1.0 GB", not "1000 MB").

- 7 Dec 2026 (CD screen redesign): drives are listed down the left (any
  number; the list scrolls), each with its disc, state and a progress
  bar; a small window gets a drive menu instead. With one drive or none
  there is no choice, only the drive's name by the heading. Empty drive
  and no drive have their own screens; the rip shows an overall progress
  bar; the button says "Rip all 12 tracks". A drive unplugged while its
  album is still being ripped or filed stays listed as "Unplugged" until
  it is done; plugged back in, it is read like a new drive.

- 7 Dec 2026 (second code review fixes): without "prefer synced", synced
  lyrics found while ripping are saved as a plain `.txt` (were lost).
  "Disc 01 - <subtitle>" / "CD 2 (Bonus)" folders stay one album.
  "Change release" falls back to the album's own disc of the release (a
  12-song album on a 12+12 deluxe; titles repeated on another disc), and
  keeps a song's disc ID when MusicBrainz lists it for that disc. Lyrics
  "in the file" only remove old `.lrc`/`.txt` sidecars that would hide the
  new tag. A cover picked on the CD screen goes to the disc it was picked
  for, never the one shown now. Carried "first seen" dates are kept for
  songs a scan did not index. Retrying a failed filing overwrites
  sidecars in staging. Album refresh falls back to any remaining song,
  then the album id. CD-screen thumbnails are cleared at start.
- 8 Dec 2026: double CDs end up in one album (`Album/Disc 01`, `Disc 02`).
  A disc prefers a release another disc already went to (another drive,
  filed this run, or in the library index), and a disc in another drive
  that is not yet filed follows a multi-CD release its sibling found
  (never over "Change album"). Lookups that fail (MusicBrainz busy,
  offline) show "Looking up the album...", not "Unknown Album"; dropped
  requests are retried.
- 8 Dec 2026: a double CD's album ReplayGain is measured again over every
  disc once a second disc is filed (or moved in), rewriting the album
  values of the discs already there. A disc of a set already in the music
  folder as another album (disc 1 filed as the single CD) is offered on the
  CD screen ("Move it in" / "Not now"); yes retags it from the set's
  release and moves it, with its lyrics, cover and rip log, into the set's
  folder. Nothing is overwritten. The library index now keeps each song's
  disc ID (schema 4: rebuilt once, "first seen" kept).

- 8 Dec 2026: M6 starts while M1 (Windows rips) and M5 (cable test,
  observed session, project URL) stay open for another day. The maintainer has both
  SFTP and SMB set up to reach the music library: M6 builds and tests both.

- 8 Dec 2026 (M6): no Navidrome scan trigger: Navidrome picks up new
  files itself, and leaving it out keeps "Send to server" usable for any
  app that reads the folder (Jellyfin, Plex...). Tested against a home
  server over SMB (preferred) and over SFTP as root with SSH keys (no
  password stored). Server, login and folder are all settings.

- 8 Dec 2026: Now Playing restyled at the maintainer's request. The cover and
  lyrics grow with the window (cover up to 560 px, lyrics 18 to 36 px; the lyrics column is centred in the room right of the cover).
  The cover, title, artist and album are centred in the left part. The
  cover has a shadow and sinks back a little when paused. Synced lyrics
  light up the sung line, fade the others by their distance from it and
  scale them down a little (scaling shows with the normal renderer, not
  in the software-rendered screenshots). A soft wash of the cover's
  colours sits behind the screen. The screen uses a 1024 px copy of the
  cover, cached in the thumbnail folder's `large/` (16 kept), because the
  256 px thumbnail blurred at that size.

- 8 Dec 2026 (send screen polish, the maintainer): the send screen now looks like
  the CD screen (picture, headline, buttons, then every album being sent
  with its own state and progress). Saving a server compares at once.
  "Bring music from the server" moved back from Settings to the send
  screen; it lists what it found and asks "Copy this music to this
  computer?" before copying. Buttons: send, a blue "Check for new
  music", then "Download music from server". Details in
  `docs/milestones/M6.md`.

- 8 Dec 2026 (the maintainer): pressing Rip warns first ("Already in your music":
  Open it / Rip anyway / Don't rip) when the album's songs, its folder or
  this very CD (disc ID) are already in the music folder. Details in
  `docs/milestones/M5.md`.

- 8 Dec 2026 (the maintainer, "Yes, go ahead"): an empty drive with an open tray
  says so ("The tray is open", **Close the tray**). Linux asks the drive
  (`CDROM_DRIVE_STATUS`, opened non-blocking so the tray is not pulled
  in); only empty drives with nothing running are asked. Windows has no
  simple tray query: the app remembers trays it opened itself for two
  minutes. Closing uses `CDROMCLOSETRAY` / `IOCTL_STORAGE_LOAD_MEDIA`.
  Checked read-only on the maintainer's four drives (one closed, three open: all
  right). Not yet tried: the Close button on a real drive, and Windows.

## Rules in force

- Don't touch the optical drives without asking: you rip on them.
- Nothing is committed; all work is staged in git.
