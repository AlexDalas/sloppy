//! `sloppy-rip`: developer CLI for the M1 ripping spike.
//!
//! `drives` and `parse-log` never touch a drive. `info`, `find-offset` and
//! `rip` read the disc in the given drive.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use sloppy_rip::cyanrip::{Cyanrip, PINNED_VERSION_PREFIX};
use sloppy_rip::{
    CancellationToken, DiscAccurateRip, DiscInfo, MAX_PARANOIA, ProgressLine, RipError, RipLog,
    RipRequest, Ripper, TrackInfo, Verification, drives, offsets, parse,
};
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(name = "sloppy-rip", about = "Ripping spike for Sloppy CD Organiser")]
struct Cli {
    /// Path to cyanrip (default: bundled copy, then PATH).
    #[arg(long, global = true)]
    cyanrip: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List optical drives (does not touch them).
    Drives,
    /// Open a drive's tray.
    Eject {
        #[arg(short, long)]
        drive: String,
    },
    /// Show the cyanrip version and whether it is the pinned one.
    Version,
    /// Read the disc's table of contents, IDs and AccurateRip status (no ripping).
    Info {
        #[arg(short, long)]
        drive: String,
    },
    /// Measure the drive's read offset. Needs a disc that is in AccurateRip.
    FindOffset {
        #[arg(short, long)]
        drive: String,
    },
    /// Rip the disc to FLAC in a new, empty folder.
    Rip {
        #[arg(short, long)]
        drive: String,
        /// Empty folder to rip into (created if missing).
        #[arg(short, long)]
        out: PathBuf,
        /// Read offset in samples (required; AccurateRip's drive list has it).
        #[arg(long, allow_hyphen_values = true)]
        offset: Option<i32>,
        /// Tracks to rip, e.g. 1,3,5. Default: all.
        #[arg(long, value_delimiter = ',')]
        tracks: Vec<u32>,
        #[arg(long, default_value_t = MAX_PARANOIA)]
        paranoia: u8,
        #[arg(long, default_value_t = 10)]
        retries: u32,
        #[arg(long)]
        eject: bool,
    },
    /// Read a cyanrip log file and print the verification results.
    ParseLog { file: PathBuf },
}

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
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode, RipError> {
    match cli.command {
        Cmd::Eject { drive } => match drives::eject(&drive) {
            Ok(()) => {
                println!("{drive} ejected.");
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => {
                eprintln!("Could not eject: {e}");
                Ok(ExitCode::FAILURE)
            }
        },
        Cmd::Drives => {
            let list = drives::list();
            if list.is_empty() {
                println!("No optical drives found.");
            }
            for d in list {
                let disc = if drives::media_key(&d.path).is_some() {
                    "disc in"
                } else {
                    "empty"
                };
                println!(
                    "{}  {}  ({disc})",
                    d.path,
                    d.model_name().unwrap_or_else(|| "model unknown".into())
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::ParseLog { file } => {
            let text = std::fs::read(&file).map_err(|source| RipError::Staging {
                path: file.clone(),
                source,
            })?;
            let log = parse::parse_report(&String::from_utf8_lossy(&text));
            print_disc(&log.disc);
            print_verification(&log);
            Ok(ExitCode::SUCCESS)
        }
        cmd => {
            let (cyanrip, found) = Cyanrip::locate(cli.cyanrip.as_deref())?;
            eprintln!("Using {} ({:?})", found.path.display(), found.source);
            run_tool(cyanrip, cmd).await
        }
    }
}

async fn run_tool(cyanrip: Cyanrip, cmd: Cmd) -> Result<ExitCode, RipError> {
    let cancel = CancellationToken::new();
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("\nStopping...");
                cancel.cancel();
            }
        });
    }
    match cmd {
        Cmd::Version => {
            let v = cyanrip.version().await?;
            let pinned = v.starts_with(PINNED_VERSION_PREFIX);
            println!(
                "{v}{}",
                if pinned {
                    "  (pinned version)"
                } else {
                    "  (NOT the pinned version)"
                }
            );
            Ok(if pinned {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Info { drive } => {
            let disc = cyanrip.disc_info(&drive, cancel).await?;
            print_disc(&disc);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::FindOffset { drive } => {
            let (tx, rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(print_progress(rx));
            let result = cyanrip.find_offset(&drive, tx, cancel).await;
            let _ = printer.await;
            let m = result?;
            println!(
                "Measured offset: {:+} samples (agreed by {} tracks)",
                m.offset, m.confidence
            );
            println!(
                "One disc measures drive plus pressing offset: the app trusts an offset \
                 once {} different discs agree.",
                offsets::DISCS_TO_AGREE
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Rip {
            drive,
            out,
            offset,
            tracks,
            paranoia,
            retries,
            eject,
        } => {
            let offset = offset.ok_or_else(|| {
                RipError::InvalidRequest(
                    "pass --offset (AccurateRip's drive list has it: +6 for the LG drives)".into(),
                )
            })?;
            eprintln!(
                "Ripping {drive} with offset {offset:+} into {}",
                out.display()
            );
            let req = RipRequest {
                drive,
                offset,
                staging_dir: out,
                tracks,
                paranoia,
                retries,
                eject_when_done: eject,
            };
            let (tx, rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(print_progress(rx));
            let result = cyanrip.rip(&req, tx, cancel).await;
            let _ = printer.await;
            match result {
                Ok(outcome) => {
                    print_disc(&outcome.log.disc);
                    print_verification(&outcome.log);
                    println!("\nLog: {}", outcome.log_file.display());
                    for (n, f) in &outcome.files {
                        println!("Track {n:>2}: {}", f.display());
                    }
                    Ok(ExitCode::SUCCESS)
                }
                Err(RipError::Incomplete { missing, log }) => {
                    print_verification(&log);
                    eprintln!("Tracks not ripped: {missing:?}");
                    Ok(ExitCode::FAILURE)
                }
                Err(e) => Err(e),
            }
        }
        Cmd::Drives | Cmd::Eject { .. } | Cmd::ParseLog { .. } => Ok(ExitCode::SUCCESS),
    }
}

async fn print_progress(mut rx: mpsc::UnboundedReceiver<ProgressLine>) {
    let mut last_whole = None;
    while let Some(p) = rx.recv().await {
        match p {
            ProgressLine::TrackProgress {
                track,
                percent,
                eta_secs,
                errors,
            } => {
                // One line per whole percent, so output stays readable.
                let whole = (track, percent as u32);
                if last_whole != Some(whole) {
                    last_whole = Some(whole);
                    let eta = eta_secs.map_or(String::new(), |s| format!(", about {s}s left"));
                    let errs = if errors > 0 {
                        format!(", {errors} read errors")
                    } else {
                        String::new()
                    };
                    eprint!("\rTrack {track}: {percent:5.1}%{eta}{errs}        ");
                }
            }
            ProgressLine::TrackDone { track } => {
                eprintln!("\rTrack {track}: done.                         ")
            }
            ProgressLine::TrackStarting { track } => eprintln!("Reading track {track}..."),
            ProgressLine::Repeating { detail, .. } => eprintln!("\n{detail}"),
            ProgressLine::OffsetCandidate { offset } => eprintln!("Offset candidate: {offset:+}"),
            ProgressLine::OffsetFound { .. } => {}
            ProgressLine::Problem(p) => eprintln!("\nProblem: {p:?}"),
        }
    }
}

fn print_disc(d: &DiscInfo) {
    let s = |o: &Option<String>| o.clone().unwrap_or_else(|| "-".into());
    println!("Drive:         {}", s(&d.device_model));
    println!("cyanrip:       {}", s(&d.cyanrip_version));
    println!("MusicBrainz:   {}", s(&d.disc_id));
    println!("CDDB:          {}", s(&d.cddb_id));
    if let Some(mcn) = &d.mcn {
        println!("Barcode (MCN): {mcn}");
    }
    let ar = match d.accuraterip {
        DiscAccurateRip::Found => "in database (rips can be verified)",
        DiscAccurateRip::NotFound => "not in database (rips cannot be verified)",
        DiscAccurateRip::Mismatch => "database entry does not match this disc",
        DiscAccurateRip::Error => "lookup failed",
        DiscAccurateRip::Disabled => "disabled",
        DiscAccurateRip::Unknown => "-",
    };
    println!("AccurateRip:   {ar}");
    if let Some(o) = d.offset {
        println!("Offset used:   {o:+}");
    }
    println!("Tracks:        {}", d.tracks.len());
    for t in &d.tracks {
        println!(
            "  {:>2}  {}{}{}",
            t.number,
            duration(t),
            if t.preemphasis { "  pre-emphasis" } else { "" },
            t.isrc
                .as_deref()
                .map(|i| format!("  ISRC {i}"))
                .unwrap_or_default()
        );
    }
}

fn duration(t: &TrackInfo) -> String {
    if t.is_data {
        return "data track".into();
    }
    t.duration_ms().map_or("-".into(), |ms| {
        let s = ms / 1000;
        format!("{}:{:02}", s / 60, s % 60)
    })
}

fn print_verification(log: &RipLog) {
    println!("\nVerification:");
    for t in &log.disc.tracks {
        let words = match t.verification {
            Verification::Verified {
                confidence,
                version,
            } => {
                format!("Verified ({confidence} matching rips, AccurateRip {version:?})")
            }
            Verification::PartlyVerified { confidence } => {
                format!("Mostly verified (edges differ; {confidence} matching rips)")
            }
            Verification::NotMatched => "Possible errors (no matching rip in AccurateRip)".into(),
            Verification::NotInDatabase => "Not in database".into(),
            Verification::Disabled => "Not checked".into(),
            Verification::Unknown => "-".into(),
        };
        let crc = t
            .eac_crc
            .map(|c| format!("  CRC {c:08X}"))
            .unwrap_or_default();
        println!("  {:>2}  {words}{crc}", t.number);
    }
    if let Some((a, b)) = log.summary.accurate {
        println!("Accurately ripped: {a}/{b}");
    }
    if let Some(e) = log.summary.ripping_errors {
        println!("Read errors: {e}");
    }
}
