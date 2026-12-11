# Quickstart: running Sloppy CD Organiser

For trying the app on your Linux PC while it is being built. Last updated
7 Dec 2026 (M4: library and playback).

## Launch

From the project folder:

```sh
cargo fast
```

This is the quick build for development (the `fast-dev` profile; `cargo
fast` is an alias in `.cargo/config.toml` for
`cargo run --profile fast-dev -p sloppy-app`). The first build takes
about a minute and a half; after a change it rebuilds in seconds, not the
2+ minutes `--release` takes. It is optimised enough to play and rip
normally. The program is `target/fast-dev/sloppy-cd-organiser`.

For the build you'd hand to someone (smaller and a little faster, but
slow to compile):

```sh
cargo run --release -p sloppy-app
```

That one is `target/release/sloppy-cd-organiser`.

## What it touches

- **Reads** your music folder: `~/Music` by default. It never writes,
  moves or deletes anything there.
- **Writes** only its own files:
  - `~/.config/sloppy-cd-organiser/settings.toml`: settings (theme, volume)
  - `~/.local/share/sloppy-cd-organiser/library.db`: the music index, a
    cache that is safe to delete
  - `~/.local/share/sloppy-cd-organiser/thumbs/`: small album covers
  - `~/.local/share/sloppy-cd-organiser/logs/`: one log file per day
- **Does not touch the CD drives.** The "Rip a CD" page is still a
  placeholder, so it is safe to run while you rip.

The first start reads all 6,093 songs (a couple of seconds; the status
line above the albums shows progress). Later starts only read what
changed. Songs you add to `~/Music` while the app is open appear about
2 seconds after copying finishes.

To use another music folder, close the app and add this to
`settings.toml` (there is no folder picker in Settings yet):

```toml
[general]
music_folder = "/path/to/music"
```

## Check 3: no gap between tracks

What to listen for: tracks that run straight into each other must not have
a click, a dropout or a moment of silence at the change.

1. **Music → Albums**, open **Pink Floyd – The Dark Side Of The Moon**
   and press **Play**. "Speak to Me" runs straight into "Breathe" after
   about 1 minute.
2. Don't want to wait for a track to end? Drag the bar along the bottom to
   about 10 seconds before the end of the track and listen to the change.
3. More good tests in your library:
   - My Chemical Romance – The Black Parade: "The End." → "Dead!"
   - Green Day – American Idiot: the songs that run into each other
   - Linkin Park – Road to Revolution: Live at Milton Keynes (crowd noise
     must carry on across every track change)
4. While it plays, open **Now playing** in the sidebar: the lyric line
   being sung is bold and kept in view. Clicking a line jumps there.

Please note any album where you hear a gap, and the track numbers either
side of it.

## What works and what doesn't yet

Works: albums grid with covers, "Sort by" and search; Artists (with
search); Songs; album
page with Play and Shuffle; Now Playing with synced lyrics; play/pause,
previous, next, seek, shuffle, repeat (icons in the bottom bar), volume
(remembered); light, dark or
"same as computer" theme in Settings.

Also works: keyboard media keys and your desktop's player controls (the
panel's media widget): play/pause, next, previous, seek, volume.

Not yet: the play queue is forgotten when you close the app; "Rip a CD"
and "Send to server" are placeholders (M5, M6). The layout is plain on purpose until the style
guide.

## If something goes wrong

- Run it with more detail in the log:
  `RUST_LOG=debug cargo fast`
- The log is in `~/.local/share/sloppy-cd-organiser/logs/`.
- Albums look wrong or out of date: close the app, delete `library.db` and
  the `thumbs` folder, and start it again. It rebuilds them from your
  music.
