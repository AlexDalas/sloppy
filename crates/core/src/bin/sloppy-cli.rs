//! `sloppy-cli`: the whole rip pipeline from a terminal (M2/M3 goal), until
//! the app's CD screen arrives in M5.
//!
//! - `rip`: rip the disc in a drive, identify, tag, add cover and lyrics,
//!   move into the music folder.
//! - `tag`: the same for an already ripped cyanrip folder.
//! - `lookup`: show what MusicBrainz offers for a ripped folder.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use sloppy_core::accuraterip::{ArChecked, recheck_log};
use sloppy_core::options;
use sloppy_core::pipeline::{self, Candidate, Identified, RipFiles};
use sloppy_meta::MusicBrainz;
use sloppy_meta::naming::NamingOptions;
use sloppy_meta::score::Preferences;
use sloppy_net::{Client, ReqwestTransport};
use sloppy_rip::cyanrip::Cyanrip;
use sloppy_rip::{
    CancellationToken, DiscInfo, ProgressLine, RipLog, RipRequest, Ripper, Verification, offsets,
    parse,
};
use sloppy_settings::{AppDirs, Settings};
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(
    name = "sloppy-cli",
    about = "Rip, tag and file CDs (Sloppy CD Organiser)"
)]
struct Cli {
    /// Settings file (default: the app's own).
    #[arg(long, global = true)]
    settings: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Args)]
struct Filing {
    /// Music folder the album goes into.
    #[arg(long)]
    library: PathBuf,
    /// Use this MusicBrainz release instead of the best match.
    #[arg(long)]
    release: Option<String>,
    /// Naming pattern (default: from settings), e.g.
    /// "{albumartist}/{album}/{tracknumber:02} - {title}".
    #[arg(long)]
    naming: Option<String>,
    /// Skip cover art.
    #[arg(long)]
    no_cover: bool,
    /// Skip lyrics.
    #[arg(long)]
    no_lyrics: bool,
    /// Show what would happen, change nothing.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Rip the CD in a drive and file it in the music folder.
    Rip {
        #[arg(short, long)]
        drive: String,
        /// Read offset in samples (default: settings, then AccurateRip's list as the app last fetched it).
        #[arg(long, allow_hyphen_values = true)]
        offset: Option<i32>,
        #[arg(long)]
        cyanrip: Option<PathBuf>,
        #[command(flatten)]
        filing: Filing,
    },
    /// Tag and file an already ripped cyanrip folder (the one with rip.log).
    /// The files are moved out of it.
    Tag {
        folder: PathBuf,
        #[command(flatten)]
        filing: Filing,
    },
    /// List the MusicBrainz releases for a ripped folder (changes nothing).
    Lookup { folder: PathBuf },
    /// Check a ripped folder's tracks against AccurateRip, also when
    /// cyanrip's own lookup failed, then against AccurateRip's other
    /// pressings and the CUETools database (changes nothing).
    Verify { folder: PathBuf },
    /// Index a music folder (reads only) and show timings and counts. The
    /// database and thumbnails go to --db (and a `thumbs` folder beside it).
    Scan {
        #[arg(long)]
        library: PathBuf,
        #[arg(long)]
        db: PathBuf,
    },
    /// Compare our tags with Picard's for the same album (two folders of
    /// FLACs, paired by disc and track number). Exit code 1 on differences.
    PicardDiff { ours: PathBuf, picard: PathBuf },
}

type Net = Client<ReqwestTransport>;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let settings_path = match cli.settings {
        Some(p) => p,
        None => AppDirs::from_os()
            .map_err(|e| e.to_string())?
            .settings_file(),
    };
    if let Cmd::PicardDiff { ours, picard } = &cli.command {
        return picard_diff(ours, picard);
    }
    if let Cmd::Scan { library, db } = &cli.command {
        return scan(library, db);
    }
    let settings = Settings::load_or_default(&settings_path);
    let net = Client::new(ReqwestTransport::new().map_err(|e| e.to_string())?);
    match cli.command {
        Cmd::Lookup { folder } => {
            let (disc_dir, log) = read_rip_folder(&folder)?;
            let _ = disc_dir;
            let mb = MusicBrainz::new(net.clone());
            let album = pipeline::identify(&mb, &log.disc, &prefs(&settings), None)
                .await
                .map_err(|e| e.to_string())?;
            print_candidates(&album);
            Ok(())
        }
        Cmd::Verify { folder } => {
            let (_, mut log) = read_rip_folder(&folder)?;
            let by_app = recheck_log(&net, &mut log).await;
            for t in log.disc.tracks.iter().filter(|t| !t.is_data) {
                println!("  {:>2}  {:?}", t.number, t.verification);
            }
            print_verification(&log);
            if by_app {
                println!("  (checked by the app: cyanrip's own AccurateRip lookup had failed)");
            }
            // Every pressing in AccurateRip, and the CUETools database.
            let files = numbered_flacs(&folder)?;
            match sloppy_core::second_opinion::look_up(&net, &log.disc).await {
                Some(lookups) => {
                    let opinions = tokio::task::spawn_blocking(move || {
                        sloppy_core::second_opinion::check(&lookups, &files)
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                    print!("{}", sloppy_core::second_opinion::log_text(&opinions));
                }
                None => println!("  Second opinion: neither database knows this disc."),
            }
            Ok(())
        }
        Cmd::Tag { folder, filing } => {
            let (disc_dir, mut log) = read_rip_folder(&folder)?;
            recheck_log(&net, &mut log).await;
            print_verification(&log);
            let files = pipeline::staged_tracks(&disc_dir).map_err(|e| e.to_string())?;
            let album = identify(&net, &log.disc, &settings, filing.release.as_deref()).await?;
            file_album(&net, &settings, &filing, &album, &files, &disc_dir).await
        }
        Cmd::PicardDiff { .. } | Cmd::Scan { .. } => Ok(()),
        Cmd::Rip {
            drive,
            offset,
            cyanrip,
            filing,
        } => rip(&net, &settings, &drive, offset, cyanrip, &filing).await,
    }
}

fn prefs(settings: &Settings) -> Preferences {
    options::preferences(settings)
}

/// The folder cyanrip wrote: `rip.log` in it, or in its `disc/` subfolder.
fn read_rip_folder(folder: &Path) -> Result<(PathBuf, RipLog), String> {
    let dir = if folder.join("rip.log").exists() {
        folder.to_path_buf()
    } else if folder.join("disc/rip.log").exists() {
        folder.join("disc")
    } else {
        return Err(format!("no rip.log in {}", folder.display()));
    };
    let text = std::fs::read(dir.join("rip.log")).map_err(|e| e.to_string())?;
    Ok((dir, parse::parse_report(&String::from_utf8_lossy(&text))))
}

async fn identify(
    net: &Net,
    disc: &DiscInfo,
    settings: &Settings,
    forced: Option<&str>,
) -> Result<Identified, String> {
    let mb = MusicBrainz::new(net.clone());
    let album = pipeline::identify(&mb, disc, &prefs(settings), forced)
        .await
        .map_err(|e| e.to_string())?;
    print_candidates(&album);
    Ok(album)
}

fn print_candidates(album: &Identified) {
    let show = |c: &Candidate| {
        format!(
            "{} – {} ({}, {}, {}, barcode {}) [{} points: {}]\n      {}",
            c.artist,
            c.title,
            c.date.as_deref().unwrap_or("no date"),
            c.country.as_deref().unwrap_or("no country"),
            c.formats,
            c.barcode.as_deref().unwrap_or("none"),
            c.score,
            c.reasons.join(", "),
            c.release_id
        )
    };
    println!("MusicBrainz releases for this disc:");
    for (i, c) in album.candidates.iter().enumerate() {
        let mark = if c.release_id == album.release.id {
            "→"
        } else {
            " "
        };
        println!("  {mark} {}. {}", i + 1, show(c));
    }
    if !album.clear {
        println!(
            "  Several releases fit equally well; using the first. Pick another with --release <id>."
        );
    }
}

fn print_verification(log: &RipLog) {
    let mut verified = 0;
    let mut problems = Vec::new();
    for t in log.disc.tracks.iter().filter(|t| !t.is_data) {
        match t.verification {
            Verification::Verified { .. } => verified += 1,
            Verification::NotMatched => problems.push(t.number),
            _ => {}
        }
    }
    let total = log.disc.audio_track_count();
    println!("Rip check: {verified} of {total} tracks verified by AccurateRip.");
    if !problems.is_empty() {
        println!("  Possible errors on tracks {problems:?}; consider ripping those again.");
    }
}

fn naming_options(settings: &Settings, filing: &Filing) -> NamingOptions {
    let mut n = options::naming(settings);
    if let Some(t) = &filing.naming {
        n.template = t.clone();
    }
    n
}

async fn file_album(
    net: &Net,
    settings: &Settings,
    filing: &Filing,
    album: &Identified,
    files: &[(u32, PathBuf)],
    disc_dir: &Path,
) -> Result<(), String> {
    let tag_opts = options::tags(settings);
    let plan = pipeline::plan_album(album, files, &tag_opts, &naming_options(settings, filing))
        .map_err(|e| e.to_string())?;
    println!(
        "Album folder: {}",
        filing.library.join(&plan.album_dir).display()
    );
    for t in &plan.tracks {
        println!("  {:>2} → {}", t.number, t.dest.display());
    }
    let conflicts = plan.conflicts(&filing.library);
    if !conflicts.is_empty() {
        return Err(format!(
            "already in the music folder: {}. Nothing was changed.",
            conflicts[0].display()
        ));
    }
    if filing.dry_run {
        println!("Dry run: nothing changed.");
        return Ok(());
    }

    let mut extras_opts = options::extras(settings);
    extras_opts.cover = !filing.no_cover;
    extras_opts.lyrics = extras_opts.lyrics && !filing.no_lyrics;
    println!("Looking for the cover and lyrics...");
    let extras = pipeline::fetch_extras(net, &plan, &extras_opts).await;

    let finish_opts = options::finish(settings);
    let rip_files = RipFiles {
        log: Some(disc_dir.join("rip.log")).filter(|p| p.exists()),
        cue: Some(disc_dir.join("rip.cue")).filter(|p| p.exists()),
        staging_dir: Some(disc_dir.to_path_buf()),
    };
    let library = filing.library.clone();
    let done = tokio::task::spawn_blocking(move || {
        pipeline::finish(&library, &plan, &extras, &rip_files, &finish_opts)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    let n = done.moved.tracks.len();
    println!("Done: {n} tracks in {}", done.album_dir.display());
    println!(
        "  Cover: {}. Lyrics: {} synced, {} plain, {} instrumental, {} not found.",
        if done.cover { "yes" } else { "none found" },
        done.lyrics_synced,
        done.lyrics_plain,
        done.instrumental,
        n.saturating_sub(done.lyrics_synced + done.lyrics_plain + done.instrumental)
    );
    Ok(())
}

async fn rip(
    net: &Net,
    settings: &Settings,
    drive: &str,
    offset: Option<i32>,
    cyanrip_path: Option<PathBuf>,
    filing: &Filing,
) -> Result<(), String> {
    let configured = cyanrip_path.or_else(|| settings.advanced.cyanrip_path.clone());
    let (cyanrip, _) = Cyanrip::locate(configured.as_deref()).map_err(|e| e.to_string())?;
    // AccurateRip is checked by the app when cyanrip could not (decision 0006).
    let cyanrip = ArChecked::new(cyanrip, net.clone());
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("Stopping the rip...");
                cancel.cancel();
            }
        });
    }

    println!("Reading the disc...");
    let info = cyanrip
        .disc_info(drive, cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    let model = info.device_model.clone().unwrap_or_default();
    let offset = offset
        .or_else(|| {
            settings
                .ripping
                .drive_offsets
                .get(&offsets::normalise(&model))
                .copied()
        })
        .or_else(|| {
            // The app's copy of AccurateRip's drive list, if it has one.
            let dirs = AppDirs::from_os().ok()?;
            let text = std::fs::read_to_string(dirs.drive_list()).ok()?;
            offsets::DriveList::from_text(&text).offset(&model)
        })
        .ok_or_else(|| {
            format!(
                "the read offset of drive \"{model}\" is unknown; rip one CD with the app first, or pass --offset"
            )
        })?;
    println!(
        "Drive {model}, offset {offset:+}, {} tracks.",
        info.audio_track_count()
    );

    // Check the music folder first, so a finished rip never waits on a conflict.
    let staging_root = filing.library.join(".sloppy-staging");
    let staging = staging_root.join(format!(
        "{}-{}",
        info.disc_id
            .as_deref()
            .unwrap_or("disc")
            .replace(['/', '\\'], "_"),
        std::process::id()
    ));
    if filing.dry_run {
        let album = identify(net, &info, settings, filing.release.as_deref()).await?;
        let fake: Vec<(u32, PathBuf)> = info
            .tracks
            .iter()
            .filter(|t| !t.is_data)
            .map(|t| (t.number, staging.join(format!("disc/{}.flac", t.number))))
            .collect();
        return file_album(net, settings, filing, &album, &fake, &staging.join("disc")).await;
    }

    let req = RipRequest {
        drive: drive.to_string(),
        offset,
        staging_dir: staging.clone(),
        tracks: Vec::new(),
        paranoia: settings.ripping.paranoia,
        retries: settings.ripping.max_retries,
        eject_when_done: settings.ripping.eject_when_done,
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let progress = tokio::spawn(async move {
        let mut last = (0u32, -1i32);
        while let Some(line) = rx.recv().await {
            if let ProgressLine::TrackProgress { track, percent, .. } = line {
                // Print every 10 %.
                let step = (percent / 10.0) as i32;
                if (track, step) != last {
                    last = (track, step);
                    println!("  track {track}: {:.0}%", percent);
                }
            }
        }
    });
    println!("Ripping (identifying the CD at the same time)...");
    let (ripped, album) = tokio::join!(
        cyanrip.rip(&req, tx, cancel.clone()),
        identify(net, &info, settings, filing.release.as_deref())
    );
    let _ = progress.await;
    let outcome = match ripped {
        Ok(o) => o,
        Err(e) => {
            // cyanrip removes a stopped rip; remove our empty staging folders too.
            let _ = std::fs::remove_dir(&staging);
            let _ = std::fs::remove_dir(&staging_root);
            return Err(e.to_string());
        }
    };
    print_verification(&outcome.log);
    let disc_dir = outcome
        .log_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| staging.join("disc"));
    let album = album.map_err(|e| {
        format!(
            "{e}\nThe ripped files are kept in {}; file them later with `sloppy-cli tag`.",
            disc_dir.display()
        )
    })?;
    file_album(net, settings, filing, &album, &outcome.files, &disc_dir)
        .await
        .map_err(|e| format!("{e}\nThe ripped files are kept in {}.", disc_dir.display()))
}

fn picard_diff(ours: &Path, picard: &Path) -> Result<(), String> {
    use sloppy_core::picard_diff::{Difference, compare_dirs};
    let tracks = compare_dirs(ours, picard)?;
    let mut bad = 0;
    for t in &tracks {
        if t.differences.is_empty() {
            continue;
        }
        bad += 1;
        println!("Disc {} track {}:", t.disc, t.track);
        for d in &t.differences {
            match d {
                Difference::MissingTrack { ours: true, .. } => {
                    println!("  only in our folder")
                }
                Difference::MissingTrack { ours: false, .. } => {
                    println!("  only in Picard's folder")
                }
                Difference::Order { key } => println!("  {key}: same values, different order"),
                Difference::Values { key, ours, picard } => {
                    println!("  {key}:\n    ours:   {ours:?}\n    Picard: {picard:?}")
                }
            }
        }
    }
    println!(
        "{} of {} tracks identical (ignoring ENCODEDBY, REPLAYGAIN_*, LYRICS, ACOUSTID_ID and cyanrip leftovers).",
        tracks.len() - bad,
        tracks.len()
    );
    if bad == 0 {
        Ok(())
    } else {
        Err(format!("{bad} tracks differ"))
    }
}

fn scan(library: &Path, db: &Path) -> Result<(), String> {
    use sloppy_library::{AlbumSort, Library};
    let thumbs = db.with_file_name("thumbs");
    let t = std::time::Instant::now();
    let mut lib = Library::open(db, library, &thumbs).map_err(|e| e.to_string())?;
    let report = lib
        .scan(&|p| eprint!("\r  read {}/{}   ", p.done, p.total))
        .map_err(|e| e.to_string())?;
    eprintln!();
    println!("Scan: {report:?} in {:.1} s", t.elapsed().as_secs_f64());
    drop(lib);
    // "Opening": a fresh connection and the queries the first screen needs.
    let t = std::time::Instant::now();
    let lib = Library::open(db, library, &thumbs).map_err(|e| e.to_string())?;
    let albums = lib
        .albums(AlbumSort::Artist, "")
        .map_err(|e| e.to_string())?;
    let artists = lib
        .artists(sloppy_library::ArtistSort::Name, "")
        .map_err(|e| e.to_string())?;
    let songs = lib
        .songs(sloppy_library::SongSort::Artist, "")
        .map_err(|e| e.to_string())?;
    println!(
        "Open + albums/artists/songs queries: {} albums, {} artists, {} songs in {:.0} ms",
        albums.len(),
        artists.len(),
        songs.len(),
        t.elapsed().as_secs_f64() * 1000.0
    );
    let no_cover = albums.iter().filter(|a| a.thumb.is_none()).count();
    println!("Albums without a cover thumbnail: {no_cover}");
    for a in albums.iter().filter(|a| a.thumb.is_none()).take(10) {
        println!("  {} – {}", a.artist, a.title);
    }
    Ok(())
}

/// The folder's FLACs as tracks 1, 2, ...: cyanrip's `NN.flac`, or tagged
/// files whose names start with the track number.
fn numbered_flacs(folder: &Path) -> Result<Vec<(u32, PathBuf)>, String> {
    let mut files: Vec<(u32, PathBuf)> = std::fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("flac"))
        })
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
            Some((digits.parse().ok()?, p))
        })
        .collect();
    files.sort();
    Ok(files)
}
