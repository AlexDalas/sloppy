# 0007: The same music on every computer (proposal, 11 Dec 2026)

**Status:** decided 11 Dec 2026: **A**, built the same day (see "Decision"
at the end).

## What the maintainer wants

Edit music on one computer (fix tags, change a cover, add lyrics, delete or
rename an album), send it to the server, then go to another computer,
download from the server, and end up with exactly the same folder.

## What the app does today (M6)

- **Send** is `rclone copy` from the music folder to the server. New files
  go up. A file whose size or date differs is replaced on the server, even
  when the server's copy is the newer one (edited on another computer and
  sent from there). Nothing is ever deleted, so a renamed or deleted album
  stays on the server under its old name as well.
- **Download music from server** is `rclone copy --ignore-existing` from the
  server. Only files this computer does not have at all come down. A tag
  fix, new lyrics or a new cover made elsewhere never arrive, and
  deletions never arrive either.

So the two folders drift apart: the server collects every old name, and
the second computer never gets edits.

## Options

### A. Two mirror buttons, with the server as the master copy (recommended)

- **Send** makes the server match this computer: `rclone sync` music folder
  → server. Before it runs, the dry run lists what would be removed or
  replaced on the server, and the user confirms each time (as PLAN.md
  already asks for deletions). Removed and replaced server files are kept
  in a hidden `.sloppy-trash/<date>/` folder on the server (`--backup-dir`,
  excluded from Navidrome by the filters), so a mistake can be undone.
- **Download** makes this computer match the server: `rclone sync` server →
  music folder, again listing what would be removed or replaced here and
  asking first. Replaced and removed local files go to
  `.sloppy-trash/<date>/` in the music folder, never straight to deletion
  (the "never delete music without an explicit user action" rule).
- **A stamp on the server** stops the one way this can lose work. After
  every send the app writes a small `.sloppy-sync.json` on the server
  (which computer sent, when). Each computer remembers the last stamp it
  saw. If another computer has sent since, **Send** says "Another computer
  has sent changes since you last downloaded. Download them first?" with
  **Download first** and **Send anyway**. **Download** warns, in the same
  way, about local changes made since the last download.
- The habit it asks for is simple: download when you sit down, send when
  you are done.
- Same filters both ways (FLAC, `.lrc`/`.txt`, covers, `rip.log`, `.cue`),
  so other files in either folder are never touched.

Cost: about one milestone's worth of work in `sync` and `core::send` plus
the confirm screens. It uses only `rclone sync` and `--backup-dir`, both
long-proven.

### B. Automatic two-way sync (`rclone bisync`)

One **Sync** button merges both ways. Edits and deletions from either side
are carried over, and a file changed on both sides is kept twice
(`name.conflict1`).

- For: no "download first" habit; the closest to Dropbox.
- Against: bisync keeps state files per computer and needs a first full run
  (`--resync`). Its error messages are hard to turn into plain words.
  Conflict copies would show up in Navidrome as duplicate songs. It is
  younger than `sync` (its rework landed in rclone 1.66).

### C. Keep it as it is, plus an "also remove" switch

This is what PLAN.md planned: `rclone copy`, plus an advanced setting for
`rclone sync` when sending. Edits made elsewhere still never come down, so
it does not give the same folder on every computer.

## Recommendation

**A.** It gives exactly the same folder on every computer. Every removal is
listed, confirmed and kept in a trash folder, and the stamp catches
"forgot to download first". B can be added later if the download-first
habit turns out to be a nuisance.

Decisions needed:

1. A, B or C?
2. With A: how long to keep the `.sloppy-trash` folders (proposal: 30 days,
   then the app offers to empty them; nothing is emptied without asking)?
3. With A: should **Send** also be allowed when the server has newer changes
   ("Send anyway"), or should it always require downloading first?

## Decision (the maintainer, 11 Dec 2026)

**A**, with:

- **A trash folder** that is offered once the transfer is done and is easy
  to empty later: after each send or download the send screen shows a card
  with what the trash holds (on the server and in the music folder) and an
  **Empty trash** button. Emptying asks first ("Keep it" is the blue
  default). No automatic 30-day emptying: the trash stays until the user
  empties it.
- **Send anyway is allowed.** When another computer sent since this one
  last downloaded, the screen offers **Download first** (recommended, blue)
  and **Send anyway** (normal colour).

Built as described under A: `rclone sync` both ways with
`--backup-dir <side>/.sloppy-trash/<date time>`, the trash excluded from
every compare, `.ndignore` in the server trash, the stamp
`.sloppy-sync.json` on the server and `sync-seen.txt` per computer. Removed
files are listed before a send (and in the download question), and an empty
music folder never offers a send (it would empty the server).
