# CD Ripper & Player: Master Implementation Plan

Dec 6, 2026 · @AlexDalas

## Stack verdict

**Keep Rust + Slint for the app, and hand the two risky jobs to proven tools.** The app itself (UI, metadata, covers, lyrics, tagging, library, playback) stays in Rust + Slint. CD reading and copying to the server are done by bundled, battle-tested command-line tools that the app drives and reports on in plain words. This follows the maintainer's preference for stability over new implementations, and it removes the two biggest risks from the first plan.

**Ripping: [cyanrip](https://WWW.GITHUB.COM/cyanreg/cyanrip) on both Windows and Linux.** cyanrip (LGPL-2.1, v0.9.3.1) is built on libcdio and cd-paranoia, the same proven engine used by cdparanoia on Linux. It does paranoia error correction, drive read-offset correction (auto-detected from AccurateRip), AccurateRip v1/v2 and EAC CRC verification, and encodes FLAC through FFmpeg. It ships an automated Windows build (`cyanrip-win64.exe`) and is packaged in Debian, Arch and other distros. One engine on both OSes means the maintainer's Linux machine and his the Windows test PC machine rip identically, and a bug found on one is found on both. The app runs cyanrip with its own metadata lookup switched off, then does the Picard-quality tagging, cover art and lyrics itself, so the metadata quality bar is unchanged.

**Copying to the server: [rclone](https://rclone.org/smb) on both OSes.** rclone (MIT) is a single binary that copies to SFTP and to SMB shares without mounting anything, resumes cleanly, skips unchanged files and reports progress the app can show. rsync was considered and rejected because Windows has no native rsync.

**Unraid: recommend an SMB share over SFTP.** Unraid only gives SSH/SFTP access to root ([Unraid forum, 2026](https://forums.unraid.net/topic/199568-adding-ssh-permissions-to-non-root-users-seeking-updated-answers-for-2026-731/)), so today's SFTP setup means the Windows PC holds the server's root password. An SMB share with its own Unraid share user is Unraid's native way in, can be limited to the music share with write access only, and writes files with the ownership Navidrome's container expects. SFTP stays fully supported for the maintainer's current setup.

|  | SMB share (recommended) | SFTP (current) |
| --- | --- | --- |
| Unraid setup | Create a share user, give it write access to the music share | Nothing new; uses root over SSH |
| Credentials on the Windows test PC | Share user that can only reach music | Server root password or key |
| File ownership for Navidrome | Matches Unraid share defaults | Files owned by root; may need a permissions fix |
| Speed on home network | Usually faster | Slower (encryption overhead) |
| Works outside the home | Only over VPN | Yes, if SSH is exposed (not advised) |
| A safer SFTP alternative |  | SFTPGo or OpenSSH container on Unraid with a non-root user |

**What this changes from the first plan:** the in-house drive reader, verification module and FLAC encoder are gone (cd-da-reader, cdtoc and flacenc dropped); the in-house sync engine becomes an rclone runner. Slint is still used under its Royalty-free licence with the "About Slint" attribution, which keeps the app's own licence open for later.

**One follow-up to confirm in M1:** cyanrip prints its results as text, not JSON, so the app parses its log. The bundled cyanrip version is pinned and the parser is covered by tests on saved logs, so an upstream format change cannot break a release silently.

## Product goals

The app lets a non-technical person put a CD in, press one button, and end up with a correctly tagged, cover-art'd, lyric-synced FLAC album that plays locally and appears on their Navidrome server. Working name in this doc: **Sloppy CD Organiser** (may change; keep the name in one constant).

**Target user.** A home user who is comfortable with Windows Media Player, not with file formats, tag editors or command lines. Every screen must make sense without reading documentation, and every failure must explain itself in plain words with one obvious next step.

**Must do:**

1. Play music from a local library folder: albums, artists, songs, queue, shuffle, repeat, volume, seek, now-playing view with time-synced lyrics.
2. Rip audio CDs with a single "Rip this CD" action, verified for accuracy, encoded to FLAC.
3. Identify the disc and tag it to MusicBrainz Picard quality without user effort, asking only when there is a real choice (several matching releases).
4. Fetch cover art: Apple Music first at about 1200x1200, then Cover Art Archive, then embedded or manual.
5. Fetch lyrics from LRCLIB at rip time: synced `.lrc` when available, plain text otherwise.
6. "Send to server": one button that mirrors the library to the Navidrome music folder.
7. Dark and light themes, driven by tokens in one theme file.
8. Run on Windows 10/11 (x64) and mainstream Linux (x64; Ubuntu 22.04+, Fedora 40+, Arch).

**Non-goals for v1:** lossy copies (everything is FLAC, phones stream from Navidrome), streaming services, podcasts, video, CD burning, playlists editing beyond a simple queue, tag editing of arbitrary existing files, macOS, ARM builds, multi-user libraries, auto-update with silent install (an update *check* is in scope).

## Technology stack

The app is pure Rust; ripping and server copying use two bundled, proven executables (cyanrip and rclone), so one installer per platform still needs no separate installs. Versions are the latest seen in December 2026; Claude Code should pin the newest compatible release at project start and record it in `Cargo.lock`.

| Concern | Choice | Licence | Notes | Fallback |
| --- | --- | --- | --- | --- |
| UI | [Slint](https://slint.dev/blog/slint-1.17-released) 1.17 (winit + Skia or FemtoVG renderer) | Royalty-free with attribution (app licence undecided) | Declarative `.slint` files, global `Theme` singleton for tokens, system tray since 1.17 | None needed |
| Async runtime | tokio | MIT | Network, subprocess supervision, background jobs |  |
| HTTP | reqwest with rustls | MIT/Apache | One shared client with per-host rate limiters |  |
| CD ripping, verification, FLAC encoding | [cyanrip](https://WWW.GITHUB.COM/cyanreg/cyanrip) 0.9.3.x, bundled binary, run as a subprocess | LGPL-2.1 (separate executable) | libcdio + cd-paranoia, AccurateRip v1/v2, offset auto-detect, FLAC via FFmpeg | Linux: distro `cdparanoia` + `flac` CLIs behind the same runner trait |
| Disc identification | cyanrip `-I` info mode (TOC and MusicBrainz disc ID) | LGPL-2.1 | No ripping, no offset needed in info mode |  |
| Decode | [Symphonia](https://www.github.com/pdeljanov/Symphonia/releases) (via rodio) | MPL-2.0 | FLAC, MP3, AAC, ALAC, Vorbis, WAV; gapless |  |
| Audio output | [rodio](https://docs.rs/crate/rodio/0.23.0) 0.23 over cpal | MIT/Apache | WASAPI on Windows, ALSA (PipeWire/Pulse via ALSA) on Linux | Direct cpal + Symphonia if rodio limits gapless or seeking |
| Tags | [lofty](https://docs.rs/crate/lofty/latest) 0.25 | MIT/Apache | Rewrites all tags after cyanrip; Vorbis comments, embedded pictures, lyrics, MusicBrainz IDs |  |
| Metadata | MusicBrainz WS/2, thin in-house client on reqwest + serde | ours | Full control over `inc=` and the 1 request/second limit | `musicbrainz_rs` crate |
| Cover art | iTunes Search API, Cover Art Archive | public | Image resize/thumbnails with the `image` crate |  |
| Lyrics | [LRCLIB](https://context7.com/tranxuanthang/lrclib/llms.txt) `/api/get` and `/api/search` | public | Own small LRC parser |  |
| Library DB | rusqlite (bundled SQLite) | MIT | Index of tracks, albums, play state; files stay the source of truth |  |
| File watching | notify | CC0/MIT | Picks up files added outside the app |  |
| Copy to server | [rclone](https://rclone.org/smb), bundled binary, run as a subprocess | MIT | SMB (Unraid share) and SFTP targets; `copy` never deletes; JSON log for progress | Linux: system `rsync` over SSH as an advanced option |
| Settings | serde + toml, `directories` crate | MIT | Per-user config path on each OS |  |
| Secrets | `keyring` crate | MIT/Apache | Share or SFTP password in the OS keychain; passed to rclone at run time, never written to an rclone config file |  |
| Logging | tracing + rolling file appender | MIT | "Copy diagnostics" button for support; includes cyanrip and rclone output |  |
| Packaging | cargo-packager or WiX (MSI) on Windows; AppImage + .deb on Linux |  | See Packaging |  |

**Licence posture.** The app is GPL-3.0-or-later (decided 9 Dec 2026; was undecided when this plan was written). Slint is used under its Royalty-free licence, so an "About" page with the `AboutSlint` widget is required from M0. cyanrip (LGPL-2.1) and rclone (MIT) ship as separate executables, which keeps them from constraining the app's licence; the installer must include their licence texts and a link to their source. Check the licence of the FFmpeg build inside the Windows cyanrip binary (LGPL vs GPL build) before the first release. Symphonia is MPL-2.0 (file-level copyleft, fine either way).

## Architecture

One process, a Slint UI thread, and a core that owns all state and work. The UI never blocks: it sends `Command`s to the core and renders `Event`s back. This keeps every long task (rip, lookup, sync, scan) cancellable and testable without a GUI.

&#91;embedded content: Sloppy CD Organiser architecture · UI, core, four crate groups, outside world\]

Shaded boxes are the outside world; each is reached through one crate group and a trait, so tests swap in fakes.

**Threads.**

- **UI thread:** Slint event loop only. Receives core events via `slint::invoke_from_event_loop` and updates models.
- **Core runtime:** a tokio multi-thread runtime hosting the job manager, network clients, library scanner and the tool runners.
- **Tool runners:** cyanrip and rclone run as child processes via `tokio::process`. Their stdout/stderr are read line by line, parsed into progress events, and logged in full. Cancel sends a graceful stop, then kills after a timeout, and cleans up partial files.
- **Audio thread:** owned by cpal/rodio. The player module talks to it through a small control channel; no locks shared with the UI.

**Workspace layout (Cargo workspace, one crate per concern):**

| Crate | Responsibility | Depends on |
| --- | --- | --- |
| `app` | Binary: starts runtime, loads settings, builds Slint window, wires bridge | all |
| `ui` | `.slint` files, `Theme` global, view models, Command/Event bridge | `core-api` |
| `core-api` | Shared types: `Command`, `Event`, `Album`, `Track`, `RipJob`, errors | none |
| `core` | Job manager, app state, orchestration of rip pipeline and sync | most crates below |
| `tools` | Locating bundled binaries, version check, spawning, line streaming, cancellation | tokio |
| `rip` | `Ripper` trait; cyanrip runner (info mode, rip mode), log and progress parser, drive list, eject; staging folder handling | `tools` |
| `meta` | MusicBrainz client, release matching, tag mapping (Picard-compatible) | reqwest, serde |
| `art` | iTunes Search and Cover Art Archive clients, image validation and resizing | reqwest, image |
| `lyrics` | LRCLIB client, LRC parser and writer | reqwest |
| `tags` | Writing and reading tags and embedded art via lofty | lofty |
| `library` | SQLite index, scanner, file watcher, queries for views | rusqlite, notify |
| `player` | Queue, playback state machine, gapless, lyric clock | rodio, symphonia |
| `sync` | `Uploader` trait; rclone runner (SMB, SFTP), plan preview via `--dry-run`, JSON progress parsing, Navidrome scan trigger | `tools` |
| `settings` | Typed settings, load/save/migrate, defaults | serde, toml |
| `net` | Shared HTTP client, User-Agent, per-host rate limiter, retry with backoff, offline detection | reqwest |

**Data model.** Files on disk are the source of truth; SQLite is a rebuildable index. Deleting the database and rescanning must lose nothing except play counts and window state.

- `albums(id, mb_release_id, mb_release_group_id, title, album_artist, date, original_date, label, catalog, barcode, disc_total, folder_path, cover_path)`
- `tracks(id, album_id, disc_no, track_no, title, artist, duration_ms, path, mtime, size, mb_recording_id, mb_track_id, isrc, has_synced_lyrics, has_plain_lyrics)`
- `artists(id, mb_artist_id, name, sort_name)` and `track_artists(track_id, artist_id, role)`
- `rip_log(id, mb_disc_id, accuraterip_id, started_at, finished_at, result, per-track verification JSON)`
- `sync_`runs(id, target, started\_at, finished\_at, files\_sent, bytes\_sent, result) for the "Last sent" display (rclone itself works out what changed)
- `play_stats(track_id, play_count, last_played)`

**Library folder layout** (configurable template, Picard-style):

```
Music/
  Album Artist/
    Album (Year)/
      cover.jpg               (1200x1200 or best found)
      01 - Track Title.flac   (tags + embedded cover)
      01 - Track Title.lrc    (synced lyrics, if found)
      rip.log                 (human-readable verification report)
```

Multi-disc releases use `Disc 1/`, `Disc 2/` subfolders or a `1-01` filename prefix, chosen in settings. Navidrome reads the embedded tags, `cover.jpg` and sidecar `.lrc` files directly, so the synced folder needs no server-side processing.

## Core flows

### Ripping a CD

cyanrip does the reading, error correction, verification and FLAC encoding into a staging folder; the app does identification, tagging, covers and lyrics, then moves the finished album into the library. Metadata lookup runs while the disc is ripping. The user's only required action is pressing **Rip**; a release picker appears only when MusicBrainz returns more than one plausible release. Exact cyanrip flags below are from its README and must be confirmed against the pinned version in M1.

1. **Detect.** List optical drives with OS calls (Windows: drive letters of type CD-ROM; Linux: `/dev/sr*`). Every 2 s, check each idle drive for media. On a new disc, run `cyanrip -I -N -d <drive>` (info only, no MusicBrainz) and parse the TOC and MusicBrainz disc ID. Switch the UI to the CD view with "Looking up this CD...".
2. **Identify.** Call `GET /ws/2/discid/{id}?inc=artists+recordings+release-groups+labels+isrcs+media+artist-credits&cdstubs=no`. If no match, fall back to a TOC fuzzy lookup (`?toc=...`).
3. **Choose release.** Score candidates: exact disc ID match, track count, country matching the preferred-country setting, format "CD", earliest official release, presence of barcode. One clear winner is picked silently. Otherwise show a picker with cover thumbnails, year, country and label. No match at all: offer "Rip anyway as Unknown Album" with editable album and artist names.
4. **Drive offset.** The first time a drive model is seen, rip with `-f` so cyanrip finds the offset from AccurateRip (needs a disc that is in the AccurateRip database), then store it per drive model in settings and pass `-s <offset>` from then on. If the first disc is not in AccurateRip, use the drive's published AccurateRip offset (looked up by model; both users have LG USB drives, so M1 records the exact models and offsets) and tell the user verification will start working on the next well-known disc.
5. **Rip.** Run `cyanrip -N -d <drive> -s <offset> -o flac -P max -r <retries> -D <staging dir> -F <track number>` with the selected tracks (`-l`) if not all. Parse progress lines into per-track progress bars. Rips go to a staging folder inside the music folder (same disk, so the final move is an instant rename).
6. **Verify.** Parse cyanrip's log for each track's AccurateRip v1/v2 result and confidence. Show *Verified*, *Not in database* or *Possible errors* in plain words. For *Possible errors*, offer "Rip this track again" (re-runs cyanrip for that track only) and "Keep anyway".
7. **Tag.** Remove the tags cyanrip wrote and write the full Picard-compatible set (tag map below) with lofty, so all metadata comes from one place in our code.
8. **Cover art.** Fetched once per album in parallel with the rip (see below). Saved as `cover.jpg` and embedded in every track.
9. **Lyrics.** Per track, in parallel, rate-limited (see below). Write `.lrc` sidecar and the embedded `LYRICS` tag.
10. **Finish.** Rename files to the naming template, move the album from staging into the library, keep cyanrip's log as `rip.log` and its CUE sheet, index the album, show a summary card ("12 tracks ripped, 12 verified, lyrics for 10"), and eject if the setting is on.

Cancelling stops cyanrip and deletes the staging folder; nothing half-finished ever reaches the library. A rip of the same disc again offers "Replace" or "Skip". If cyanrip is missing or fails to start, the app says so in plain words and offers "Copy diagnostics".

**Picard-compatible tag map (Vorbis comments).** Matches the [Picard tag mapping](https://picard-docs.musicbrainz.org/en/appendices/tag_mapping.html) so Navidrome, Picard and other players read it identically:

| Field | Vorbis key |
| --- | --- |
| Title, Artist, Album, Album artist | `TITLE`, `ARTIST`, `ALBUM`, `ALBUMARTIST` |
| Sort names | `ARTISTSORT`, `ALBUMARTISTSORT` |
| Multiple artists | `ARTISTS` (one value per artist) |
| Track and disc | `TRACKNUMBER`, `DISCNUMBER`, `DISCSUBTITLE`, and totals as both `TRACKTOTAL`/`TOTALTRACKS` and `DISCTOTAL`/`TOTALDISCS` for player compatibility |
| Dates | `DATE` (release), `ORIGINALDATE`, `ORIGINALYEAR` |
| Release info | `LABEL`, `CATALOGNUMBER`, `BARCODE`, `MEDIA`, `RELEASECOUNTRY`, `RELEASESTATUS`, `RELEASETYPE`, `SCRIPT` |
| Identifiers | `ISRC`, `MUSICBRAINZ_TRACKID` (recording), `MUSICBRAINZ_RELEASETRACKID`, `MUSICBRAINZ_ALBUMID`, `MUSICBRAINZ_RELEASEGROUPID`, `MUSICBRAINZ_ARTISTID`, `MUSICBRAINZ_ALBUMARTISTID`, `MUSICBRAINZ_DISCID` |
| Genre | `GENRE` from MusicBrainz genres (top 1 to 3 by votes), setting to disable |
| Lyrics | `LYRICS` (synced LRC text or plain) |
| Provenance | `ENCODEDBY` = app name and version; `COMMENT` left empty |

The exact key names must be checked against the [Picard tag documentation](https://picard-docs.musicbrainz.org/en/variables/tags_basic.html) and its tag mapping appendix during M2, and confirmed by tagging a test file in Picard and diffing.

### Cover art lookup

Apple Music is tried first because its artwork is consistently high resolution; Cover Art Archive (CAA) is the fallback and the source of truth for odd or regional releases.

1. **Apple by barcode.** If the release has a barcode, call the iTunes lookup API with `upc=<barcode>&entity=album`. An exact barcode hit is accepted without fuzzy checks.
2. **Apple by search.** Otherwise call `https://itunes.apple.com/search?term=<artist album>&entity=album&limit=10&country=<setting>`. Accept a result only if normalised artist and album titles match closely (e.g. Jaro-Winkler above 0.9 after stripping "Deluxe", "Remastered" and bracketed suffixes) and `trackCount` equals the disc's track count, or differs only for a known bonus-track edition.
3. **Resize.** Take `artworkUrl100` and replace the `100x100bb` size segment with `{N}x{N}bb` where N is the setting (default 1200). Download, decode with the `image` crate, and confirm the result is square and at least 600 px.
4. **CAA fallback.** `https://coverartarchive.org/release/{mbid}/front-1200` (falls back to `front-500`, then the release group's front image).
5. **Nothing found.** Album gets a generated placeholder (initials on a themed tile), and the album page shows "Add cover" (choose file or paste image).

In settings, the source order can be changed (Apple first, CAA first, CAA only). Because the Apple URL trick is undocumented, the `art` crate must treat any failure there as a silent fallback, never a user-visible error.

### Lyrics lookup

1. Call `GET https://lrclib.net/api/get?track_name=..&artist_name=..&album_name=..&duration=<seconds>`; LRCLIB matches duration within about 2 seconds.
2. On 404, try `/api/search?track_name=..&artist_name=..` and accept the closest result whose duration is within 2 seconds.
3. Prefer `syncedLyrics`; otherwise `plainLyrics`; if `instrumental` is true, record that and write nothing.
4. Respect HTTP 503 `Retry-After`. Limit to 2 concurrent requests and send the app's User-Agent.
5. A "Find missing lyrics" action re-runs this for any album later, and the library offers it per album and for the whole library.

### Playback

The `player` crate owns a queue and a state machine (`Stopped`, `Loading`, `Playing`, `Paused`, `Error`). It decodes with Symphonia via rodio, pre-loads the next track for gapless transitions, and emits position ticks at about 10 Hz. The lyrics view binds to those ticks: the active LRC line is found with a binary search and scrolled to centre, and clicking a line seeks to its time. Plain lyrics scroll freely. Media keys and OS media controls (Windows SMTC, Linux MPRIS) are wired via the `souvlaki` crate. Volume, shuffle, repeat and the queue persist across restarts.

### Send to server

1. User presses **Send to server**. If no server is set up, a three-step wizard opens: choose "Unraid or Windows share (SMB)" or "SFTP", enter the address and login, then **Test** (runs `rclone lsd` and a small write-and-delete test in the target folder).
2. The app runs `rclone copy <music folder> <target> --dry-run --use-json-log` and turns the result into a plain summary: "18 new albums, 2 updated, 3.4 GB", with a big **Send** button.
3. On **Send**, it runs the same `rclone copy` for real with `--use-json-log --stats 1s` and shows overall and per-file progress. rclone uploads to a temporary name and renames when done, skips unchanged files by size and modified time, and retries failed transfers.
4. Only FLAC, `.lrc`, `cover.jpg` and `rip.log` files are sent (`--include` filters); staging folders are excluded.
5. Deletions are off by default: the app uses `rclone copy`, which never deletes. An advanced setting switches to `rclone sync` ("Also remove from the server what I deleted here"), and the dry-run list of deletions must be confirmed every time.
6. After a successful push, optionally call Navidrome's Subsonic `startScan` endpoint with stored credentials so new music appears immediately.

Remotes are passed to rclone on the command line as connection strings (for example `:smb,host=tower,user=music:music` or `:sftp,host=tower,user=root:/mnt/user/music`), with the password supplied through an environment variable from the OS keychain, so there is no rclone config file for the user to manage. For Unraid, the wizard recommends SMB with a dedicated share user (see Stack verdict); SFTP host keys are pinned on first connect. A plain local or mapped-drive folder is also accepted as a target.

## UI, settings and theming

The window has a left sidebar, a main view and a persistent now-playing bar at the bottom, like Windows Media Player. Three actions are always one click away: **Play**, **Rip CD** and **Send to server**. Colours and sizes live in `ui/theme.slint`.

**Screens:**

| Screen | Purpose | Key elements |
| --- | --- | --- |
| Library: Albums | Default home | Cover grid, sort (artist, title, year, recently added), search box |
| Library: Artists, Songs | Browse | Artist list with album strip; sortable song table |
| Album | Detail | Large cover, track list, play/shuffle, "Find lyrics", "Change cover", "Fix album info" |
| Now Playing | Full-screen listening | Large cover, synced lyrics (active line highlighted, click to seek), queue drawer |
| CD | Ripping | Disc cover and title once identified, track list with checkboxes (all on), big **Rip** button, per-track progress and verification badges, summary card |
| Release picker | Disambiguation (modal) | Candidate cards with cover, year, country, label, track count; "None of these" |
| Send to server | Sync | Last sync time, plan summary, big **Send** button, progress, error list in plain words |
| Settings | Configuration | Sections below |
| First-run wizard | Setup | Pick music folder, theme, optional server; three screens max |

**UX rules for a non-technical user:**

- Plain words: "Checking the CD for errors", not "AccurateRip CRC mismatch". Technical detail lives behind a "Details" link and in `rip.log`.
- Every error has one action button ("Try again", "Rip anyway", "Open settings").
- No modal dialogs during a rip except the release picker. The app keeps working offline: ripping still works, metadata and lyrics are queued and filled in when the network returns.
- Large click targets, keyboard navigation, screen-reader names on all controls (Slint accessibility properties), and text that scales with an app-level size setting.

**Settings** (TOML, with sensible defaults so the user never needs to open them):

| Section | Settings | Default |
| --- | --- | --- |
| General | Music folder; language; text size; start minimised to tray; check for updates | `~/Music` or `%USERPROFILE%\Music` |
| Appearance | Theme: System, Light, Dark | System |
| Ripping | Paranoia level (cyanrip `-P`); max retries (`-r`); eject when done; auto-rip on insert; drive offset per drive model (auto-detected, overridable) | max; 10; on; off |
| Files | Folder and file naming template; multi-disc layout; replace or skip existing | `{albumartist}/{album} ({year})/{track:02} - {title}` |
| Metadata | Preferred release country; prefer original release date; write genres; write `ARTISTS` multi-value | system locale country; on; on; on |
| Cover art | Source order; target size; save `cover.jpg`; embed in files; max embedded size | Apple, CAA; 1200; on; on; 1200 px |
| Lyrics | Fetch at rip time; save `.lrc` sidecar; embed in tags; prefer synced | on; on; on; on |
| Server | Type (SMB share or SFTP); host, share or path, user; password in OS keychain; delete on server; trigger Navidrome scan; bandwidth limit | none; off; on; none |
| Playback | Output device; gapless; ReplayGain (later) | default; on |
| Advanced | Path to cyanrip and rclone (bundled by default; Linux may use system copies); extra cyanrip/rclone arguments; log level; open log folder; reset database | bundled; none; info |

**Theming.** All visual values come from one Slint global, so colours and sizes can change without touching screen code:

```
export global Theme {
    in-out property <bool> dark;
    // colours
    out property <brush> bg: dark ? #121212 : #ffffff;
    out property <brush> surface; out property <brush> text; out property <brush> text-muted;
    out property <brush> accent; out property <brush> danger; out property <brush> success;
    // type scale, spacing, radii, icon sizes
    out property <length> font-body; out property <length> space-m; out property <length> radius-m;
}
```

Screens may only reference `Theme.*` tokens, never literal colours or sizes (enforced by a lint script in CI that greps `.slint` files outside `theme.slint` for `#` colour literals). "System" theme follows the OS colour scheme via Slint's `Palette.color-scheme`. The colours above were the first sketch; the ones in `theme.slint` are final (decided 10 Dec 2026).

## Milestones

Eight milestones, each ending in something the maintainer can run. The riskiest unknown, reading real CDs accurately on both OSes, is proven in M1 before any UI polish, so a backend change (if ever needed) happens early and cheaply.

**M0. Skeleton.** Cargo workspace with all crates stubbed, Slint window with `Theme` global and light/dark toggle, settings load/save, logging, CI building on Windows and Linux.

- [x] `cargo build` and `cargo test` pass on GitHub Actions for `windows-latest` and `ubuntu-latest` (12 Dec 2026, first runs on GitHub).
- [x] App opens an empty window that switches theme live.

**M1. Ripping spike (go/no-go).** A small Rust CLI, `sloppy-rip`, that finds drives, runs cyanrip in info mode and rip mode, parses its progress and log, and prints disc IDs and AccurateRip results. Test on the maintainer's Linux machine and the the Windows test PC with their LG USB drives.

- [x] Rips at least 5 commercial CDs on each OS with the LG drives, with AccurateRip *Verified* on discs present in the database.
- [x] Disc IDs match what MusicBrainz Picard computes for the same discs.
- [x] LG drive models and offsets recorded; offset auto-detection works on first use.
- [x] cyanrip runs from a standard (non-admin) Windows account and a normal Linux user (in the `cdrom`/`optical` group).
- [x] Log parser has tests against saved cyanrip logs from both OSes; pinned cyanrip version recorded.

**M2. Metadata pipeline.** MusicBrainz client, release scoring, tag mapping, retagging cyanrip's FLACs, folder naming and the staging-to-library move. The CLI rips a disc to fully tagged FLAC in the library.

- [x] Tags on 5 test discs are identical (key and value) to what Picard writes with default settings, checked by an automated diff script.
- [x] Rate limit never exceeds 1 request/second (unit test with a mock clock).

**M3. Covers and lyrics.** `art` and `lyrics` crates wired into the CLI pipeline.

- [x] For 20 popular albums, Apple returns art at 1200x1200 for at least 16; the rest fall back to CAA without errors.
- [x] Synced `.lrc` files written where LRCLIB has them; instrumental tracks write nothing.

**M4. Library and playback.** Scanner, SQLite index, file watcher, player with gapless, Albums/Artists/Songs/Album/Now Playing screens, synced lyrics view, media keys.

- [x] 5,000-track library scans in under 60 s cold and opens in under 2 s warm.
- [x] No audible gap between tracks of a gapless album; lyrics line changes within 100 ms of its timestamp.

**M5. Rip UI.** CD screen, release picker, progress, verification badges, summary, offline queueing, eject, error states.

- [x] ~~A non-technical tester rips a CD without help on first try (observed session).~~ Moved to M7 on 9 Dec 2026.
- [x] Pulling the network cable mid-rip still produces playable FLACs; metadata fills in after reconnect.

**M6. Send to server.** rclone runner, SMB and SFTP targets, setup wizard with connection test, dry-run summary, progress, optional Navidrome scan trigger. Tested against the maintainer's Unraid server over both SMB and SFTP.

- [x] Initial push of 50 GB completes and resumes correctly after interruption; a second push with no changes finishes in under 30 s for 5,000 files.
- [x] Album appears in Navidrome with cover and synced lyrics after push; files are readable by the Navidrome container without a permissions fix.
- [x] No password is ever written to disk in plain text (checked by grepping the config and log folders).

**M7. Polish and release.** First-run wizard, settings screen complete, accessibility pass, installers built on GitHub Actions, update check, user guide (one page with screenshots). The current colours are final: no separate style guide (decided 10 Dec 2026). No code-signing certificate for now (decided 10 Dec 2026): installers are unsigned, so Windows shows its SmartScreen warning on first run.

- [ ] The Windows installer (unsigned, NSIS per-user; decision 0009) installs and uninstalls cleanly on a fresh Windows 11 VM; AppImage and .deb run on fresh Ubuntu 24.04 and Fedora.
- [x] A non-technical tester rips a CD without help on first try (observed session, 9 Dec 2026; moved here from M5).
- [x] First-run wizard: music folder, theme, optional server; three screens, shown only on a first start (done 11 Dec 2026; see `docs/milestones/M7.md`).
- [x] Settings screen complete: retries, prefer synced lyrics, speed limit, and an Advanced part (own cyanrip/rclone, detailed log, log folder, rebuild library). Language, tray, output device, extra tool arguments and per-drive offsets are left out, with reasons in `docs/milestones/M7.md` (11 Dec 2026).
- [x] Accessibility pass: text size (100 to 150%, in Settings and the welcome), every clickable reachable by keyboard with a focus ring, sliders on arrow keys, Escape closes dialogs, screen-reader names checked (11 Dec 2026; see `docs/milestones/M7.md`). Not yet tried with a real screen reader.
- [x] Update check: on start (Settings > About, on by default) the app asks GitHub for the newest release and, if it is newer, shows "Version X is available" with a Download button that opens the release page (done 10 Dec 2026).
- [x] Carried over from M1: offset measuring on Windows, without our own cyanrip build (decided 11 Dec 2026). Done 11 Dec 2026: AccurateRip's published drive list replaces the hard-coded offsets; drives not on it are measured by the app, on both OSes (decision 0006, update of 11 Dec). Measuring tried on a live drive (11 Dec 2026, MCR read at offset 0 on the GP60NB50: +6 among the matches).
- [x] Carried over from M1: replace the hand-written test logs (mismatch, not-in-database) with real ones if such a disc turns up. Not-in-database: covered by the real Windows logs (11 Dec 2026). Mismatch: a real one, read at a wrong offset on purpose (11 Dec 2026).
- [x] Same music on every computer: Send and Download each mirror one side, with a trash folder and "Download first / Send anyway" (decision 0007, done 11 Dec 2026).
- [x] User guide (one page with screenshots) and README (11 Dec 2026).
- [x] **Copy diagnostics works and is offered wherever the app asks for it** (done 10 Dec 2026; see `docs/milestones/M7.md`) (found in the Windows tray test, 10 Dec 2026). Today the action is a stub (`run_action` in `crates/app` only logs it), and the CD screen's "cyanrip could not be started... Copy the diagnostics" is plain text with no button, so the user cannot tell where the diagnostics are. Done when: every message that mentions diagnostics carries a **Copy diagnostics** button; one click puts a plain-text report on the clipboard (app version, OS, drives, tool paths and versions or "not found", recent log lines including cyanrip/rclone output, no passwords or server credentials) and the app confirms "Diagnostics copied. Paste them into your report."; the message names where to report (the project's GitHub issues page).

## Risks

The top risk is now the glue: depending on two external command-line tools whose text output we parse. M1 and M6 prove both on the real machines and server.

| Risk | Effect | Mitigation |
| --- | --- | --- |
| cyanrip log or progress format changes between versions | Wrong progress or verification shown | Pin and bundle one cyanrip version; parser tests on saved logs; upgrade only deliberately, re-running the tests |
| cyanrip Windows build is less tested than Linux, or misbehaves with the LG USB drives | Rips fail on the Windows test PC | M1 tests the exact drives on Windows first; fallback is building cyanrip ourselves with MinGW in CI; last resort on Windows is CUETools' CUERipper as an external tool |
| cyanrip development slows (small project, one main maintainer) | No fixes upstream | It is a thin layer over libcdio-paranoia and FFmpeg, both long-lived; the `Ripper` trait allows a `cdparanoia` + `flac` CLI backend on Linux |
| FFmpeg inside the Windows cyanrip build is a GPL build | Licence obligations | Check at M1; build an LGPL-only cyanrip in CI if needed |
| Linux user lacks access to `/dev/sr0` | Drive not visible | Detect the error, show a plain-words fix (add user to `cdrom`/`optical` group) with a copy button |
| SFTP to Unraid requires root | Root password stored on the Windows test PC | Recommend SMB share user; or an SFTPGo/OpenSSH container with a non-root user; password only in OS keychain |
| Files uploaded as root are unreadable to Navidrome | Music missing in Navidrome | Prefer SMB; for SFTP, document Unraid's "New Permissions" tool or set permissions with rclone options; tested in M6 |
| Antivirus flags bundled executables on Windows | Rip or sync blocked | Sign our installer; ship official upstream binaries with checksums; document an exclusion if needed |
| Apple artwork URL pattern changes or iTunes Search API is rate-limited | No Apple covers | Silent fallback to CAA; source order is a setting; cache results per release |
| MusicBrainz has no entry for an obscure disc | Untagged album | TOC fuzzy lookup; manual "Unknown Album"; later "Fix album info" search by artist/title |
| LRCLIB downtime or 503 load shedding | Missing lyrics | Retry-After handling; background queue; "Find missing lyrics" later |
| Gapless or seeking limits in rodio | Audible gaps | Player abstracted; can drop to direct cpal + Symphonia |
| Slint gaps for media UI (large cover grids, image memory) | Slow library view | Thumbnails cached at 256 px; `ListView` virtualisation; images loaded off-thread |
| Slint attribution forgotten | Licence breach | "About" page with `AboutSlint` widget is in M0 acceptance |

## Testing

Most of the app is tested without a CD drive or network, because every external edge sits behind a trait with a fake implementation.

- **Unit tests** per crate: LRC parser, naming templates, release scoring, tag mapping, rate limiter (mock clock), rclone JSON log parser, cyanrip output parser.
- **Fake tools.** Small fake `cyanrip` and `rclone` executables (built from a test crate) that replay recorded output, exit codes and timing, and write sample files. The whole rip and sync pipelines run in CI against them, including cancel and failure paths.
- **Recorded tool output.** Real cyanrip logs and progress output captured in M1 from both OSes (verified, not-in-database, mismatch, retries) are committed as fixtures.
- **Recorded HTTP fixtures.** MusicBrainz, iTunes, CAA and LRCLIB responses stored as JSON and served by `wiremock`; no live network calls in CI. A separate `cargo test --features live` suite hits real APIs, run manually.
- **Golden tag tests.** For each fixture release, the expected Vorbis comments are stored as a sorted text file and diffed against what we write.
- **Sync integration tests.** Real rclone against a Samba container and an SFTP container (Linux CI), including interruption and resume.
- **UI tests.** Slint's testing backend for view-model behaviour: button states, picker appears only with multiple candidates, error messages map to actions.
- **Manual hardware matrix** before each release: both LG USB drives on their OSes, a scratched disc, a multi-disc set, an enhanced CD (data track), a pre-emphasis disc, a CD with no MusicBrainz entry; push to the real Unraid server over SMB and SFTP.
- **Usability check:** one observed session with the Windows tester at M5 and M7, noting every hesitation.

## Packaging

One installer per platform, with cyanrip and rclone inside it, built in CI from a tag, with no runtime dependencies beyond what the OS ships.

| Platform | Artefact | Bundled tools | Notes |
| --- | --- | --- | --- |
| Windows 10/11 x64 | Installer `.exe` (NSIS via `cargo-packager`, per-user, no admin; decision 0009) plus portable ZIP | `cyanrip.exe` (pinned upstream build) and `rclone.exe` in a `tools\` folder next to the app | Per-user install, no admin; code-sign the installer and app to reduce SmartScreen and antivirus warnings |
| Linux x64 | AppImage and .deb | Both bundle cyanrip (built from the pinned source in CI) and rclone (decision 0009) | Built on Ubuntu 22.04 for glibc compatibility; Flatpak deferred (needs optical drive device access) |

- **Build:** GitHub Actions matrix on `windows-latest` and `ubuntu-22.04`, `cargo build --release` with LTO, artefacts attached to a GitHub Release.
- **Renderer:** ship with the Skia renderer on Windows for best text rendering; FemtoVG on Linux if Skia build size or GPU issues appear. Software renderer as automatic fallback for old GPUs and VMs.
- **Update check:** on launch (setting), fetch the latest release tag from GitHub and show "A new version is available" with a download link. No silent self-update in v1.
- **Data locations:** settings and database in the OS config/data dirs (Windows: settings in `%APPDATA%\SloppyCDOrganiser`, library, thumbnails and logs in `%LOCALAPPDATA%\SloppyCDOrganiser` (decided 8 Dec 2026); Linux: `~/.config/sloppy-cd-organiser`, `~/.local/share/sloppy-cd-organiser`); uninstall leaves the music folder untouched.

## Instructions for Claude Code

Work milestone by milestone, in order, and do not start a milestone until the previous one's acceptance checks pass. Paste this section into the repository's `CLAUDE.md` at M0.

1. **Start of project:** create the workspace exactly as in Architecture. Pin current versions of every crate in the stack table, and pin the exact cyanrip and rclone versions that get bundled, recording their download URLs and checksums in \`tools/versions.toml\`.
2. **Research before coding** any external API: fetch the live docs for MusicBrainz WS/2, Picard tag mapping, iTunes Search API, Cover Art Archive, LRCLIB, and the cyanrip README and rclone docs for the pinned versions, and record the endpoints used in `docs/apis.md`.
3. **Boundaries:** UI code never calls network, disk or audio directly; it only sends `Command`s. Every external edge (cyanrip, rclone, HTTP, audio out, clock) is a trait with a fake for tests.
4. **Network etiquette:** one shared client, User-Agent `SloppyCDOrganiser/<version> ( <project URL> )`, MusicBrainz at most 1 request/second, honour `Retry-After` everywhere.
5. **Safety of user files:** never overwrite or delete music without an explicit user action; write to temp then rename; never touch files outside the configured music folder and sync target.
6. **Errors:** library crates use `thiserror`; the app maps each error to a plain-words message and one action. No `unwrap()` outside tests.
7. **Theming:** no colour or size literals outside `ui/theme.slint`.
8. **Definition of done per milestone:** acceptance checks ticked in this doc, CI green on both OSes, `cargo clippy -- -D warnings` clean, and a short `docs/milestones/Mx.md` noting what was built and any deviation from this plan.
9. **When something in this plan proves wrong** (a crate does not work, an API changed), stop, write the finding and a proposed alternative in `docs/decisions/`, and ask the maintainer before switching components.

**Decisions from the maintainer (6 Dec 2026):**

- **Name:** Sloppy CD Organiser for now; it may change, so keep it in one constant. Include the Slint attribution. App licence: GPL-3.0-or-later (decided 9 Dec 2026).
- **Server:** Navidrome currently receives files over SFTP. Unraid-friendly options are welcome; SMB with a share user is recommended, SFTP stays supported.
- **Formats:** FLAC only. The app's job is to put FLACs with lyrics and covers on the server; phones stream from Navidrome.
- **Hardware:** both users have LG USB drives. The maintainer uses Linux, the Windows tester uses Windows; test on both from M1.
- **Prefer proven tools** for reading CDs and copying to the server over new implementations: hence cyanrip and rclone. Do not write custom drive or transfer code without asking the maintainer first.

**Settled:** the LG drive models are recorded in M1; SMB with a share user is the recommended way to send, SFTP stays supported.

## Sources

- [cd-da-reader 1.0.0 on docs.rs](https://docs.rs/crate/cd-da-reader/1.0.0)
- [Redbook announcement (Windows-only Rust CD ripper, Sep 2026)](https://users.rust-lang.org/t/redbook-glue-hardware-access-for-cd-audio/142424)
- [riprip (Linux/macOS secure ripper, reference for AccurateRip/CTDB handling)](https://github.com/Blobfolio/riprip)
- [cdtoc](https://github.com/blobfolio/cdtoc)
- [cdparanoia Rust bindings 0.1.0](https://docs.rs/crate/cdparanoia/latest)
- [Slint 1.17 release notes](https://slint.dev/blog/slint-1.17-released) and [Slint licence](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md)
- [Symphonia releases](https://www.github.com/pdeljanov/Symphonia/releases)
- [rodio 0.23.0](https://docs.rs/crate/rodio/0.23.0)
- [lofty](https://docs.rs/crate/lofty/latest)
- [flacenc](https://docs.rs/crate/flacenc/latest/source/src/lib.rs)
- [MusicBrainz API rate limiting](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting)
- [LRCLIB API reference](https://context7.com/tranxuanthang/lrclib/llms.txt)
- [Apple Music artwork URL sizing notes](https://gist.github.com/micycle1/4167702052335771427c3081c4c1b697)
- [Picard basic tags](https://picard-docs.musicbrainz.org/en/variables/tags_basic.html)
- [cyanrip README](https://WWW.GITHUB.COM/cyanreg/cyanrip) and [releases](https://www.github.com/cyanreg/cyanrip/releases)
- [rclone SMB backend](https://rclone.org/smb)
- [Unraid forum: SSH/SFTP for non-root users (2026)](https://forums.unraid.net/topic/199568-adding-ssh-permissions-to-non-root-users-seeking-updated-answers-for-2026-731/)
