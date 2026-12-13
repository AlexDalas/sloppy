# External tools and APIs

Endpoints and command lines the app relies on, with the version each was checked
against. Update this file whenever a pinned version changes.

## cyanrip 0.9.3.1

Checked against the README and source at tag v0.9.3.1
(`src/cyanrip_main.c`, `src/cyanrip_log.c`) and the AUR build on Linux. The
binary reports itself as `cyanrip 0.9.3 (523e132)`.

| Use | Command (run by `sloppy_rip::cyanrip`) |
| --- | --- |
| Version | `cyanrip -V` |
| Disc info (no rip) | `cyanrip -I -N -U -d <drive>`, run from the temp folder |
| Find offset | `cyanrip -f -d <drive>`, run from the temp folder; exits after the search |
| Rip | `cyanrip -N -U -G -d <drive> -s <offset> -o flac -P <0-3> -r <retries> -D disc -F {track} -L rip -M rip [-l 1,2] [-Q]`, run from the staging folder |

Flags: `-N` no MusicBrainz, `-U` no cover-art download, `-G` no cover
embedding (the app does all three); `-P` is 0 to 3 (3 = max); `-s` is required
for rips; `-Q` ejects only if there were no read errors.

Rip output: `<staging>/disc/NN.flac`, `<staging>/disc/rip.log`, `<staging>/disc/rip.cue`.
File paths are taken from the log's `File(s):` lines rather than predicted.

**Exit codes are not a success signal.** cyanrip returns `!!total_error_count`:
1 only when frames failed to read; every other failure (bad device, missing
offset, encoder error) returns 0. Success = no fatal problem line + every
requested track printed `Track N ripped and encoded successfully!` + its file exists.

**Stopping.** First SIGINT: graceful stop ("Stopping, ripping incomplete!").
Second SIGINT: immediate exit. On Windows the runner kills the process.

**Output formats** parsed by `sloppy_rip::parse`:

- Progress (stdout only, `\r`-redrawn):
  `Ripping and encoding track N, progress - P%, ETA - [Hh ]Mm|Ss[, errors - E]`
  (`Ripping track N, …` while re-reading with `-Z`).
- Per-track block: `Track N info:`, `Samples:`, `Frames:`, `Pregap LSN:`,
  `Start LSN:`, `End LSN:`, `EAC CRC32:`, `Accurip:` (`disc found in database
  (max confidence: N)` | `not found` | `disabled`), `Accurip v1:`/`v2:`
  (`(accurately ripped, confidence N)`), `Accurip 450:` (partial match),
  `Metadata:` key/values, `File(s):`.
- Finish report: `Tracks ripped accurately: a/b`, `Tracks ripped partially
  accurately: a/b`, `Ripping errors: N`, `Ripping finished at <time>`.
- Offset search: `Drive offset of +N found (confidence: C)!`, or
  `No track had AccuRip entry…`, `No track was long enough…`. Nothing specific
  is printed when the disc is not in AccurateRip at all (only `AccurateRip: not found`).
- `Duration:` values have a wrong fractional part (bug in
  `cyanrip_samples_to_duration`); lengths come from `Samples:` / 44100.
- ISRC `000000000000` means "none".

**Windows build** (`cyanrip-win64.exe`, reports `cyanrip 0.9.3 (063d848)`;
checked on 8 Dec 2026, Windows 11):

- Drive: `-d D:` and `-d \\.\D:` work; `-d D:\` does not ("Unable to init
  cdio context"). The app passes `D:`.
- Runs from a non-elevated terminal.
- Log files use `\n` line endings, like Linux; `System device:` is `F:`;
  the model has no ` SCSI CD-ROM` suffix (`HL-DT-ST DVDRAM GP65NB60  PF00`).
- **AccurateRip lookup is wrong for CDDB IDs ≥ `0x80000000`** (decision
  0006): `strtol` saturates on 32-bit `long`, so it fetches
  `…-7fffffff.bin` and reports `not found`. The app checks those discs
  itself (below).
- A read the drive cannot complete ends the whole rip (`cdio error: 007:
  Unknown, unrecoverable error reading data`); the process sometimes then
  crashes (exit code `0xC0000005`) before its log buffer is written.

## AccurateRip database (checked by the app, decision 0006)

Used only when cyanrip reports a disc as not found or the lookup failed
(`sloppy_core::accuraterip::ArChecked`; pure code in `sloppy_rip::accuraterip`).
Plain HTTP (no HTTPS), through the shared client at 1 request per second.

- `GET http://www.accuraterip.com/accuraterip/{a}/{b}/{c}/dBAR-{nnn}-{id1:08x}-{id2:08x}-{cddb:08x}.bin`
  where `a`, `b`, `c` are the lowest three hex digits of `id1`, low first.
  `id1` = sum of track start LSNs + lead-out LSN; `id2` = sum of
  `max(start, 1) × track number` + `lead-out × (tracks + 1)` (both wrap at
  32 bits); `cddb` is the FreeDB disc ID. 404 = not in the database.
- Body: repeated sets of `[tracks:u8][id1:u32le][id2:u32le][cddb:u32le]` then
  per track `[confidence:u8][crc:u32le][crc450:u32le]` (one set per
  pressing). Sets whose header differs are skipped.
- Verdict per track, as cyanrip: the first entry whose CRC equals the
  logged `Accurip v1` or `v2` → verified with that entry's confidence;
  otherwise the logged `Accurip 450` (if not 0) matching an entry with
  confidence above ¾ of the track's highest → partly verified; otherwise
  possible errors.
- Discs with data tracks are not handled here (their IDs use other rules);
  cyanrip's own result stands for them.

## AccurateRip drive offsets (checked live 11 Dec 2026)

- `GET http://www.accuraterip.com/driveoffsets.htm` (plain HTTP, about
  1.7 MB, Windows-1252 HTML). One table row per drive: `Vendor - Model`,
  offset (`+6`, or `[Purged]` when the drive's offset is not constant),
  submissions, percentage agree. 4,783 rows on 11 Dec 2026.
- The page notes HL-DT-ST drives are listed as LG Electronics, JLMS as
  Lite-ON and Matshita as Panasonic; the app maps those vendor names.
- Fetched through the shared client only when a drive has no offset yet,
  at most once per run, and kept as `drive-offsets.txt` in the data
  folder (`sloppy_core::drive_list`, parsing in `sloppy_rip::offsets`).
- Drives not listed, or purged, are measured by the app on discs that
  AccurateRip has (`sloppy_rip::offset_search`, decision 0006, update of
  11 Dec 2026). `cyanrip -f` is no longer used by the app.

## CUETools database (CTDB) (researched and checked live 13 Dec 2026, decision 0010)

A second list of other people's rips, with more pressings than AccurateRip.
Used only for tracks AccurateRip did not confirm (`sloppy_core::second_opinion`;
pure code in `sloppy_rip::ctdb`). Sources: the CUETools client
(`CUETools.CTDB/CUEToolsDB.cs`, `CUETools.AccurateRip/AccurateRip.cs`,
`CUETools.AccurateRip/CDRepair.cs`, LGPL) and live answers.

- `GET http://db.cuetools.net/lookup2.php?version=3&ctdb=1&fuzzy=1&metadata=none&toc={toc}`
  through the shared client. `toc`: each track's start LSN and the lead-out
  LSN, without the 150-sector lead-in, joined with `:`
  (e.g. `0:15212:25625:...:178695`). No account, key or rate limit is
  documented; one lookup per CD.
- Answer: XML `<ctdb>` with one `<entry confidence="" crc32="" hasparity=""
  id="" npar="" stride="5880" syndrome="" toc="" trackcrcs="hex hex ...">`
  per submission group. Entries whose `toc` differs (fuzzy matches) or whose
  track count differs are skipped. Unknown disc: no entries.
- Track CRC: standard CRC-32 (zlib) of the track's samples as 16-bit
  little-endian stereo bytes. The first 5880 samples of the disc are left
  out of track 1; 5880 samples plus (disc length mod 5880) are left out of
  the last track (`CDRepair.laststride`).
- Each pressing has its own alignment, unrelated to AccurateRip's: rips are
  matched at every shift within ±2939 samples (5 sectors less one), with a
  rolling CRC (zlib's `crc32_combine` method). A rip of My Chemical
  Romance's *Three Cheers* matched the 3,862-rip entry at −511 samples.
- Licence: the database contents are public domain; the client and server
  code is LGPL (we use neither, only the HTTP answer).

The same step also checks the AccurateRip record at other shifts
(`sloppy_rip::offset_search::pressing_check`): the shift most middle
tracks match at (one pressing is one shift for the whole disc), then every
track at that shift, the first track without its first 2939 samples and
the last without its last 2940 (as AccurateRip; checked on a real rip).

## MusicBrainz WS/2 (researched 7 Dec 2026, for M2)

The documentation pages on musicbrainz.org currently serve a browser check to
automated fetchers, so these findings come from **live API responses** (one
lookup of a real disc) and from the Picard 3.0.6 source, which is the client we
must match. Re-check against the docs page by hand before M2 ships.

- Base: `https://musicbrainz.org/ws/2/`. JSON via `Accept: application/json`
  (worked); the error body points to `https://musicbrainz.org/development/mmd`.
- User-Agent sent: `SloppyCDOrganiser/<version> ( https://github.com/AlexDalas/sloppy )`
  (since 9 Dec 2026; the research lookups before that used
  `( development build, no project URL yet )`).
  **Never put the maintainer's email in it.**
- Rate limit: we keep the plan's 1 request/second. Responses carry
  `x-ratelimit-limit: 1900`, `x-ratelimit-remaining`, `x-ratelimit-reset`
  (Unix time), which are server-wide figures. On 503 back off and honour
  `Retry-After` if present.
- **Disc ID lookup:** `GET /ws/2/discid/{discid}?inc=artists+recordings+release-groups+labels+isrcs+artist-credits&cdstubs=no`
  - **`media` is not allowed** in `inc` for this resource (HTTP 400:
    "media is not a valid option for the inc parameter for the discid
    resource unless you specify one of the following other inc parameters:
    releases"). Media and tracks are returned anyway. The plan's list is
    corrected here.
  - Response: `{id, sectors, offset-count, offsets[], releases[]}`. Each
    release has `id, title, status, date, country, barcode, asin, packaging,
    quality, disambiguation, text-representation{language, script},
    release-events[{date, area{iso-3166-1-codes}}], label-info[{catalog-number,
    label{id, name}}], artist-credit[{name, joinphrase, artist{id, name,
    sort-name, country, disambiguation}}], release-group{id, title,
    primary-type, secondary-types[], first-release-date?, artist-credit},
    media[{position, title, format, track-count, track-offset, discs[{id}],
    tracks[{id, number, position, title, length, artist-credit, recording{id,
    title, length, disambiguation, first-release-date, isrcs[], video,
    artist-credit}}]}]`. Only the media containing the disc ID are returned.
  - Fixture: `crates/meta/tests/fixtures/musicbrainz/discid-CcIn7Q4pv122cwPiqQxlcmga9.s-.json`
    (My Chemical Romance, *Three Cheers for Sweet Revenge*, 5 candidate releases).
- **TOC fuzzy lookup:** `GET /ws/2/discid/-?toc=…` (not yet tried live). TOC
  string confirmed from cyanrip's own MusicBrainz URL for the same disc:
  `first+last+leadout+offset1+…+offsetN`, each offset = track start LSN + 150,
  lead-out = last track end LSN + 1 + 150. Example:
  `1+13+178845+150+15362+25775+…`.
- **Release lookup** (what Picard requests): `GET /ws/2/release/{mbid}?inc=aliases+annotation+artist-credits+artists+collections+discids+isrcs+labels+media+recordings+release-groups`
  plus, because Picard's `release_ars` is **on** by default,
  `artist-rels+recording-rels+label-rels+release-group-level-rels+release-rels+series-rels+url-rels+work-rels`.
  Genres (`genres`) only if the user turns genres on.
- **Release choice signal found on the test disc:** the disc's MCN
  `0093624861522` equals the release barcode `093624861522` with a leading
  zero. 4 of the 5 candidates share it (US, GB, XE and a second US entry); the
  AU release does not. Score: barcode/MCN match, then preferred country, then
  earliest date.

## Picard tag mapping (Picard 3.0.6 source, 7 Dec 2026, for M2)

picard-docs.musicbrainz.org pages for the tag mapping now return 404; the
source lives in `metabrainz/picard-docs` (`appendices/tag_mapping.rst`) and the
behaviour below is read from Picard's code (`picard/formats/vorbis.py`,
`picard/mbjson.py`, `picard/album.py`, `picard/options.py` at `release-3.0.6`).

**Vorbis key rule:** the internal tag name upper-cased, one field per value,
with these exceptions:

| Picard internal name | Vorbis key |
| --- | --- |
| `musicbrainz_recordingid` | `MUSICBRAINZ_TRACKID` |
| `musicbrainz_trackid` (release track) | `MUSICBRAINZ_RELEASETRACKID` |
| `totaltracks` | `TOTALTRACKS` **and** `TRACKTOTAL` |
| `totaldiscs` | `TOTALDISCS` **and** `DISCTOTAL` |
| `lyrics:<desc>` | `LYRICS` |
| `~anything` | not written (internal) |

**Where values come from (default settings):**

| Tag | Source |
| --- | --- |
| `ALBUM` | release `title` |
| `TITLE` | track `title` (falls back to recording title) |
| `ARTIST`, `ARTISTSORT` | track artist-credit, names + joinphrases concatenated |
| `ARTISTS` | one value per credited artist |
| `MUSICBRAINZ_ARTISTID` | one per credited artist |
| `ALBUMARTIST`, `ALBUMARTISTSORT`, `ALBUMARTISTS`, `MUSICBRAINZ_ALBUMARTISTID` | release artist-credit; Various Artists id → name from setting "Various Artists" |
| `TRACKNUMBER` | track `position` (not `number`) |
| `TOTALTRACKS` | medium `track-count` (+1 if a pregap track) |
| `DISCNUMBER`, `DISCSUBTITLE`, `MEDIA` | medium `position`, `title`, `format` (album-level `MEDIA` joins formats with " / ") |
| `TOTALDISCS` | number of media in the release |
| `DATE`, `RELEASECOUNTRY`, `BARCODE`, `ASIN` | release fields (dates are sanitised: `YYYY-00-00` → `YYYY`) |
| `RELEASESTATUS` | release `status`, **lower case** (`official`) |
| `RELEASETYPE` | primary type then secondary types, lower case, **one value each** |
| `ORIGINALDATE`, `ORIGINALYEAR` | release-group `first-release-date`, and its first 4 chars |
| `LABEL`, `CATALOGNUMBER` | unique values from `label-info`, multi-valued |
| `SCRIPT` | `text-representation.script` (release language is internal only) |
| `ISRC` | recording `isrcs`, multi-valued |
| `MUSICBRAINZ_ALBUMID`, `MUSICBRAINZ_RELEASEGROUPID` | release / release-group id |
| `MUSICBRAINZ_DISCID` | disc IDs of that medium that were used for the lookup |
| `COMPILATION` | `1` only when the album artist is Various Artists |
| `GENRE` | **off by default** in Picard (`use_genres = False`) |

**Defaults that matter for the M2 diff:** `release_ars = True` (release-level
relationship credits such as producer/engineer are written), `track_ars =
False` (no composer/lyricist/work tags), `use_genres = False`,
`standardize_artist_names = VARIATIONS`, `clear_existing_tags = False`,
`save_images_to_tags = True`, translations off, no preferred countries.

**Deviations from Picard defaults (agreed 7 Dec 2026):**

1. `GENRE` is written (Picard: off). Same rule as Picard's
   `track.py::_genres_to_metadata`: genre vote counts merged from recording,
   release and release group; drop genres under 90% of the top count
   (`min_genre_usage`); keep the top N; `titlecase`; sort alphabetically; one
   value per genre. We use N = 3 (Picard: 5) and fall back to the artists'
   genres when none were found. The diff compares against Picard with "Use
   genres from MusicBrainz" on and max genres = 3.
2. `ENCODEDBY=SLCDORG` (Picard: not written). Excluded from the diff.
3. Release-relationship credits are written, as Picard does by default.
4. `REPLAYGAIN_TRACK_GAIN/PEAK`, `REPLAYGAIN_ALBUM_GAIN/PEAK` and
   `REPLAYGAIN_REFERENCE_LOUDNESS` are always written (Picard: not by
   default); taken from cyanrip's measurement. `R128_*` dropped from FLAC.
   Excluded from the diff.

**More Picard behaviour (read 7 Dec 2026, implemented in `meta::picard`):**

- Artist names: default `standardize_artist_names = VARIATIONS` writes the
  artist's own MusicBrainz name, not the credited spelling, unless the
  credited name is an *ended* "artist name" alias (a real name change).
  Sort names follow the same choice. Joinphrases go into `ARTIST` and
  `ARTISTSORT` (`*NSYNC feat. Nelly` / `NSYNC feat. Nelly`); `ARTISTS` and
  `MUSICBRAINZ_ARTISTID` have one value per artist.
- Credits come from **release and release-group** relationships only
  (recording-level credits need `track_ars`, off). Mapped types: arranger
  (incl. instrument/vocal arranger, orchestrator), engineer (audio, engineer,
  live sound, sound), composer (+`COMPOSERSORT`, `MUSICBRAINZ_COMPOSERID`),
  conductor, lyricist (incl. librettist), mixer (mix), djmixer (mix-DJ, per
  medium if "medium N" is given), producer, remixer, director, writer,
  performer (vocal/instrument/performer → `PERFORMER=Name (role)`, e.g.
  `Howard Benson (Hammond organ)`; standardised instrument names). Not
  mapped (Picard comments them out): mastering, recording; nor booking,
  design, photography, A&R etc.
- URL relationships: `amazon asin` fills `ASIN` only if the release has none;
  `license` → `LICENSE`.
- Genres: recordings carry their own genre votes, so genres can differ per
  track (MCR: Rock / Punk / Emo, Pop Punk, Punk...). Default genre filter
  excludes "seen live", "favorites", "fixme", "owned". Title case capitalises
  after spaces and punctuation (`Post-Hardcore`, `R&B`), not after an
  apostrophe following a letter.
- Dates: `DATE`/`ORIGINALDATE` cleaned (`1980-00-00` → `1980`); `ORIGINALYEAR`
  is the first 4 characters of the release group's first release date.
- `MUSICBRAINZ_DISCID` only appears when the release was loaded by disc ID
  (Picard: "Lookup CD"); our pipeline always has it.
- Picard is GPL-2.0: the behaviour is re-implemented in Rust from these
  notes, not translated line by line.

**For the Picard diff (piece 7):**

- Load each test disc in Picard with **Tools → Lookup CD** and choose the same
  release MBID as ours, so `MUSICBRAINZ_DISCID` and release fields match.
- Picard's default `clear_existing_tags = False` keeps cyanrip's own tags
  (`DISC_MCN`, `DISCID`, `CDDB`, `MEDIA_TYPE`, `DESCRIPTION`, `CREATION_TIME`,
  `R128_*`, lower-case `tracktotal`...). We remove them by design, so the diff
  ignores cyanrip's leftover keys (`DISCID`, `DISC_MCN`, `CDDB`,
  `MEDIA_TYPE`, `DESCRIPTION`, `CREATION_TIME`, `ENCODER`, `R128_*`) when
  only Picard's copy has them, plus `LYRICS` (M3).
- Expected differences: `GENRE` only where our artist-genre fallback kicks
  in (Picard's `artists_genres` is off); `ENCODEDBY`; `REPLAYGAIN_*`.

**Live behaviour seen:** MusicBrainz answered 503 with `Retry-After: 1`
several times during fixture downloads at 1 request per 1.5–2 s; the client's
retry handles exactly this.

## Apple iTunes Search API (researched 7 Dec 2026, for M3)

Sources: performance-partners.apple.com/search-api (current) and the
archived developer.apple.com iTunes Search API page (2017).

- Lookup by barcode: `GET https://itunes.apple.com/lookup?upc=<barcode>&entity=album&country=<CC>`.
  The MCR barcode `093624861522` returns one `collection` with
  `trackCount: 13` (fixture `crates/art/tests/fixtures/itunes-upc-093624861522.json`).
- Search: `GET https://itunes.apple.com/search?term=<artist album>&entity=album&limit=10&country=<CC>`
  (`+` for spaces, everything except letters, digits and `-._*` encoded).
  Fixture: BMTH search in the AU store.
- Results carry `artistName`, `collectionName`, `trackCount`,
  `artworkUrl100` (`…/100x100bb.jpg`). Replacing `100x100bb` with
  `1200x1200bb` gives a 1200 px JPEG: **undocumented**, so any failure falls
  through to the Cover Art Archive.
- **Cover picker (M5):** the barcode lookup plus one search with
  `limit=25`; up to 8 albums are offered, small pictures from
  `artworkUrl100` with `250x250bb`, saved at the cover size setting.
- Limit: "approximately 20 calls per minute": the client spaces
  `itunes.apple.com` requests 3 s apart.
- **Terms to know:** the page says promotional content (album art included)
  may be used "only to promote store content". Saving Apple's artwork into a
  personal library is outside that wording. PLAN.md chose Apple first; the
  "Cover Art Archive first / only" setting exists, so switching is a
  one-line default change. Question for the maintainer in `docs/STATUS.md`.
- Live check (M3 acceptance, `cargo test -p sloppy-art --test find_cover -- --ignored`):
  20 popular albums → Apple 1200×1200 for 17, Cover Art Archive for 3
  (Nevermind 1000 px, Hybrid Theory 1200 px, OK Computer 500 px), none
  missing.

## Cover Art Archive (researched 7 Dec 2026, for M3)

Source: wiki.musicbrainz.org `Cover_Art_Archive/API` (the musicbrainz.org
doc page is behind a bot check; the wiki API serves the same text).

- `GET https://coverartarchive.org/release/{mbid}/front-1200` (also `-250`,
  `-500`): 307 redirect to archive.org; the redirected thumbnail may itself
  404. 404 = no release or no front image. 503 = rate limited.
- Same for `/release-group/{mbid}/front[-250|-500|-1200]`.
- `GET /release/{mbid}/` lists all images (JSON; fixture for the MCR
  release: front, tray, back, each with 250/500/1200 thumbnails).
- Order used: release front-1200, release front-500, release group
  front-1200, release group front-500. Client spacing: 1 s.

- **Cover picker (M5):** `GET /release/{mbid}/` and
  `/release-group/{mbid}/` (JSON listing): images with `front: true` or
  type `Front` are offered; small picture `thumbnails.250` (else `small`),
  saved size `thumbnails.500`/`1200` by the cover size setting, the
  original `image` above 1200.

## LRCLIB (researched 7 Dec 2026, for M3)

Source: https://lrclib.net/docs.txt (plain-text version of /docs).

- `GET https://lrclib.net/api/get?track_name&artist_name&album_name&duration`:
  title and artist required; LRCLIB answers only when `duration` (seconds,
  1–3600) is within ±2 s of its record. 404 `TrackNotFound` otherwise.
- `GET /api/search?track_name&artist_name` (or `q`): up to 20 records.
- Record: `id`, `trackName`, `artistName`, `albumName`, `duration`,
  `instrumental`, `plainLyrics` and `syncedLyrics` (null when
  instrumental), `lyricsfile` (YAML, unused).
- Client identification: User-Agent with app name, version and a homepage
  link or email (ours: the GitHub repo URL).
  Identified clients get about 90 requests a minute per IP.
- Etiquette: **sequential** requests with 200–500 ms between them;
  honour `Retry-After` on 429 and 503 (503 usually 1 s). PLAN.md said "2
  concurrent"; the current docs ask for sequential, so we send one at a
  time, 700 ms apart. The docs also suggest up to 30% random jitter on
  retries; the client retries at exactly `Retry-After` (one app, one
  sequential stream), noted as a possible later change.
- **Choosing a record (M5, the maintainer: "the one that syncs best"):** both
  `/api/get` and `/api/search` are asked; records are ranked by fit (±2 s
  of the track's length and the last synced line no later than its end),
  synced before plain, same title, closest length. Example: for Helena
  (203 s) `/api/get` returns a 206 s record; the search has 203 s ones,
  which are used. When the length is unknown, `/api/get`'s record counts as
  fitting. One more request per track than before (still sequential).
- Live: Helena (MCR) synced; Orion (Metallica) `instrumental: true`.
  On the 5 test albums: 58 of 59 tracks synced, 1 instrumental (R.E.M.
  "Endgame"), nothing missing.

## MusicBrainz release search (checked live 7 Dec 2026, for M5)

For albums whose tags hold no disc ID (Picard's "Lookup"/"Scan"):
`GET /ws/2/release?query=release:"<album>" AND artist:"<album artist>"&limit=25`
with `Accept: application/json` (Lucene; `"` and `\` escaped inside the
phrases). Answer: `{created, count, offset, releases[]}`; each release has
`id`, `score`, `title`, `status`, `date`, `country`, `barcode`,
`artist-credit`, `release-group`, `label-info`, `track-count` and
`media[] {format, track-count}` (no `position` and no tracks: the chosen
release is then fetched with `/release/{id}`). Same 1 request/second rule.
Saved: `crates/meta/tests/fixtures/musicbrainz/search-three-cheers.json`.

## Fallback CD databases (researched 7 Dec 2026, for M5)

The maintainer: Picard (MusicBrainz) first; for CDs it has no release for, use what
K3b and Windows Media Player use (obscure and Greek CDs came up blank).

- **MusicBrainz CD stubs** (tried first, no extra setup):
  `GET /ws/2/discid/{discid}?cdstubs=yes`. For a disc with no release the
  answer is the stub itself: top-level `title`, `artist`, `barcode`,
  `disambiguation`, `track-count`, `tracks[] {title, artist|null, length}`
  (checked live on stub `T4smLXF4s9TZwbkhZzFSh0WLEqI-`; saved as
  `crates/meta/tests/fixtures/musicbrainz/cdstub-…json`). Same 1 req/s rule.
- **GnuDB** (what K3b uses; freedb's successor). Sources:
  https://gnudb.org/howto.php, https://gnudb.org/howtognudb.php,
  https://gnudb.org/gnudbformat.php, https://gnudb.org/why-request-fail.php.
  - Endpoint `https://gnudb.gnudb.org/~cddb/cddb.cgi?cmd=…&hello=…&proto=6`
    (proto 6 = UTF-8; spaces are `+`).
  - `hello=user+host+client+version`. GnuDB: "If the program is new or not
    yet registered with GnuDB, the hello string must include a valid email
    address that allows us to contact the developer." Non-compliant clients
    are blocked or throttled; 429 = too many requests. **So GnuDB is only
    used when the user enters an email in Settings** (never sent otherwise).
  - `cddb query <discid> <ntracks> <offset frames…> <total seconds>`:
    200 = one exact match on the status line; 210/211 = list of
    `category discid title` lines ending in `.`; 202 = none.
  - `cddb read <category> <discid>` → 210 + xmcd: `DTITLE=Artist / Album`,
    `DYEAR`, `DGENRE`, `TTITLEn` (0-based); repeated keys continue the value;
    escapes `\n \t \\`.
  - The CDDB disc ID comes from cyanrip's info output (`cddb_id`).
- **Windows Media Player** uses Gracenote, which is licensed only to
  commercial partners (no public API), so it is not used.

## rclone 1.76.0 (M6)

Read from the pinned binary's own docs (`rclone help backend smb|sftp`,
`rclone help flags`, `rclone copy --help`, `rclone obscure --help`) and
checked by running it, 8 Dec 2026.

- **Remotes as connection strings**, no rclone config file:
  `:smb,host=<host>,user=<user>:<share>/<path>` and
  `:sftp,host=<host>,user=<user>,port=<port>:<path>`.
- **Passwords** go in through the environment (`RCLONE_SMB_PASS`,
  `RCLONE_SFTP_PASS`) and must be **obscured** first: `rclone obscure -`
  reads the password from stdin (never argv, which other users can see).
  Obscuring is not encryption ("rclone can decrypt them"), so the real
  password lives only in the OS keychain and the obscured form only in the
  child's environment.
- **SMB:** `host`, `user`, `pass`, `port` (445), `domain` (`WORKGROUP`).
- **SFTP:** `host`, `user`, `port` (22), `pass` or `key_file`.
  Host keys: `host_keys` ("algo base64-key", the complete key, not its
  fingerprint) refuses any other key. `pin_host_key` records the key into
  the rclone config file, which we do not have, so the app keeps the key
  itself and passes `host_keys`. On an on-the-fly remote rclone says
  "cannot persist the pinned key", so the key is read on first connect
  with a throwaway config `[pin] type = sftp` and `--sftp-pin-host-key`
  (rclone writes `host_keys = algo base64` into it and logs
  `Pinned <algo> host key SHA256:... in config`). A mismatch fails with
  `host key mismatch for <host>: server offered ...`.
- **Preview:** `rclone copy <src> <dst> --dry-run --combined -` prints one
  line per file on stdout: `+ path` new, `* path` changed, `= path` same,
  `- path` only on the server. Sizes come from the JSON log on stderr
  (`"skipped":"copy","size":N,"object":"path"`).
- **Copy:** `rclone copy <src> <dst> --use-json-log -v --stats 1s
  --stats-log-level NOTICE`. stderr is one JSON object per line:
  - per file `{"level":"info","msg":"Copied (new)"|"Copied (replaced
    existing)","size":N,"object":"path"}`;
  - stats `{"level":"notice","stats":{"bytes","totalBytes","transfers",
    "totalTransfers","checks","totalChecks","errors","fatalError",
    "retryError","speed","eta","elapsedTime","transferring":[{"name",
    "bytes","size","percentage","speed","eta"}]}}` (`transferring` only
    while files are in flight);
  - nothing to do: `{"level":"info","msg":"There was nothing to transfer"}`.
- **Since decision 0007 (11 Dec 2026)** send and download use `rclone sync`
  with `--backup-dir <side>/.sloppy-trash/<YYYY-MM-DD HH.MM.SS>`: files that
  would be replaced or deleted are moved there instead. With a backup dir,
  rclone logs a replaced file as "Copied (new)"; the preview's `*` and `-`
  lines give the counts. After a failed file rclone logs "not deleting
  files/directories as there were IO errors" and deletes nothing. A missing
  destination folder shows as exit code 3 or 4, or "not found".
- Small files on the server: `rclone cat <remote>/.sloppy-sync.json`
  (read), `rclone rcat <remote>/<file>` with the content on stdin (write),
  `rclone size --json <remote>/.sloppy-trash` (`{"count","bytes"}`), and
  `rclone purge <remote>/.sloppy-trash` (empty the trash).
- `copy` never deletes; `sync` deletes (only through the backup dir above).
  Unchanged files are skipped by size and modification time; uploads go to
  a temporary name and are renamed (`--partial-suffix`, default
  `.partial`). `--retries` (3), `--low-level-retries` (10), `--bwlimit`.
- The music folder's `.sloppy-staging/` (rips waiting for album info) must
  be excluded: `--exclude "/.sloppy-staging/**"`, and so is the trash
  (`- /.sloppy-trash/**`). Music files in any common format are sent
  (decision 0008), with `--ignore-case` so filters match `.MP3` too.

## Navidrome (Subsonic API 1.16.1 + OpenSubsonic) (M6)

From navidrome.org/docs/developers/subsonic-api and subsonic.org/pages/api.jsp,
8 Dec 2026.

- `https://<server>/rest/<endpoint>` (`.view` optional); every call needs
  `v` (any value) and `c` (client name); `f=json`.
- Auth, best first: **API key** `apiKey=nds_...` (made in the web UI under
  "Players & API keys"; never with `u`/`p`/`t`/`s`, else error 43); token
  `u`, `t=md5(password + salt)`, `s=salt`; password `u`, `p`.
- `ping` checks the login; `startScan` (admins only; Navidrome adds
  `fullScan=true`) and `getScanStatus` return `scanStatus`.
- Errors come with HTTP 200: `status:"failed"` and `error.code`: 40 wrong
  login (or too many failed logins), 43 API key mixed with other auth,
  44 bad API key, 50 not allowed. Do not retry automatically after 40 or
  44: 5 failures in 20 s from one address are locked out for 20 s.
- Not confirmed by these pages: whether Navidrome watches the folder on its
  own (then the scan call is optional). Checked on the maintainer's server in M6.

## GitHub releases (update check, M7)

- `GET https://api.github.com/repos/AlexDalas/sloppy/releases/latest`
  with `Accept: application/vnd.github+json`, once per start when the
  setting is on. Only `tag_name` is read (`v0.2.0`). 404 means no release
  yet. Unauthenticated limit: 60 requests an hour per IP, far above one
  per start. The Download button opens
  `https://github.com/AlexDalas/sloppy/releases/latest` (never a URL from
  the response).
