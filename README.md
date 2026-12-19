# Sloppy CD Organiser

Rip your CDs to FLAC with the album details, cover and lyrics filled in. Play
them, and keep them in step with your music server (Navidrome, Jellyfin, Plex
or a plain folder). For Windows and Linux.

![Your music](docs/images/music.png)

## What it does

- **Rips CDs** with [cyanrip](https://github.com/cyanreg/cyanrip), checks every
  track against [AccurateRip](http://www.accuraterip.com/) and the
  [CUETools database](http://db.cuetools.net/), and reads tracks again
  carefully when they don't match. Several drives can rip at once.
- **Tags like Picard**: album details from MusicBrainz, covers from Apple Music
  and the Cover Art Archive, lyrics (synced where possible) from LRCLIB, and
  ReplayGain.
- **Plays your music**, with a full-screen view that shows the cover and lyrics.
- **Sends to your server** over SMB, SFTP or to a folder, using
  [rclone](https://rclone.org/). **Send** and **Download** each make one side the
  same as the other. Nothing is deleted: replaced and removed files go into a
  trash folder that you empty when you're ready.

| Ripping | One album |
| --- | --- |
| ![Ripping a CD](docs/images/rip.png) | ![An album](docs/images/album.png) |

| Now playing, with lyrics | Sending to the server |
| --- | --- |
| ![Now playing](docs/images/now-playing.png) | ![Sending](docs/images/send.png) |

| Another computer sent first | The trash after a send |
| --- | --- |
| ![Download first](docs/images/download-first.png) | ![The trash](docs/images/trash.png) |

The bands, albums, covers and lyrics in these screenshots are made up
(`scripts/demo-library.py`). How to use it: [the user guide](docs/user-guide.md).

## Getting it

Download from [releases](https://github.com/AlexDalas/sloppy/releases).

To build it from source with Rust (stable):

```bash
cargo run --release -p sloppy-app
```

On Linux you need the ALSA, fontconfig and xkbcommon development packages, plus
`cyanrip` and `rclone` on your `PATH`, or set their paths in Settings.

## This is AI slop

What that means for you:

- **It works for us** on a handful of LG drives, an Unraid server and a few
  hundred CDs. Your setup may find bugs we didn't.
- **It is careful with your files.** It never deletes music without asking:
  sends and downloads move old files into a trash folder, and emptying it asks
  first. The proven tools do the hard parts: cyanrip reads the CDs and rclone
  copies the files.
- **You should always have a backup!**

Bug reports and PRs are welcome. Use **Copy diagnostics** in the app and open an issue.

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).

Built with [Slint](https://slint.dev). Bundled tools: cyanrip (LGPL-2.1) and
rclone (MIT), run as separate programs. Album data from
[MusicBrainz](https://musicbrainz.org), lyrics from [LRCLIB](https://lrclib.net),
covers from the [Cover Art Archive](https://coverartarchive.org) and Apple Music,
and rip checks from AccurateRip and the CUETools database.
