//! A stand-in for cyanrip in tests. It replays recorded output so the runner
//! can be tested without a drive. Never shipped.
//!
//! Environment:
//! - `FAKE_CYANRIP_FIXTURE`: text file to replay. For `-I` and `-f` it is
//!   printed as is. For rips it must be a cyanrip log: the fake prints
//!   progress for each track, writes a small file for each track's `File(s)`
//!   path, and writes the log and a CUE sheet like cyanrip does.
//! - `FAKE_CYANRIP_MODE`: `ok` (default), `offset-unset`, `skip-track:N`
//!   (track N fails to produce a file), `hang` (waits forever, for cancel
//!   tests), `no-device`.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use sloppy_rip::parse::parse_report;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = std::env::var("FAKE_CYANRIP_MODE").unwrap_or_else(|_| "ok".into());
    let mut out = std::io::stdout();

    if args.iter().any(|a| a == "-V") {
        println!("cyanrip 0.9.3 (fake)");
        return;
    }
    println!("Checking /dev/fake for cdrom...");
    if mode == "no-device" {
        println!("Unable to open device!");
        return; // cyanrip exits 0 here too
    }
    if mode == "hang" {
        println!("Opening drive...");
        // Like real cyanrip stuck on a bad read (7 Dec 2026): the output
        // folder already holds empty track, log and CUE files.
        if let Some(dir) = args
            .iter()
            .position(|a| a == "-D")
            .and_then(|i| args.get(i + 1))
        {
            let dir = Path::new(dir);
            let _ = std::fs::create_dir_all(dir);
            for f in ["01.flac", "rip.log", "rip.cue"] {
                let _ = std::fs::write(dir.join(f), b"");
            }
        }
        let _ = out.flush();
        loop {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let Some(fixture) = std::env::var_os("FAKE_CYANRIP_FIXTURE") else {
        eprintln!("fake-cyanrip: FAKE_CYANRIP_FIXTURE not set");
        std::process::exit(2);
    };
    let Ok(text) = std::fs::read_to_string(&fixture) else {
        eprintln!("fake-cyanrip: cannot read fixture");
        std::process::exit(2);
    };
    if args.iter().any(|a| a == "-I" || a == "-f") {
        print!("{text}");
        return;
    }
    if mode == "offset-unset" || !args.iter().any(|a| a == "-s") {
        println!("Opening drive...");
        println!("Offset is unset! To continue with an offset of 0, run with -s 0!");
        return;
    }

    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let dir = value("-D").unwrap_or_else(|| "disc".into());
    let log_name = value("-L").unwrap_or_else(|| "rip".into());
    let cue_name = value("-M").unwrap_or_else(|| "rip".into());
    let skip: Option<u32> = mode
        .strip_prefix("skip-track:")
        .and_then(|n| n.parse().ok());

    if std::fs::create_dir_all(&dir).is_err() {
        println!("Couldn't open path \"{dir}\" for writing: denied!");
        return;
    }
    let report = parse_report(&text);
    // Like real cyanrip 0.9.3.1 (log of 7 Dec 2026): no "track starting"
    // line in rip mode, only progress lines and then the success line.
    for t in &report.disc.tracks {
        for pct in [0.01f32, 50.0, 100.0] {
            print!(
                "\rRipping and encoding track {}, progress - {pct:.2}%, ETA - 1m",
                t.number
            );
            let _ = out.flush();
        }
        println!("\nFlushing encoders...");
        if Some(t.number) == skip {
            continue;
        }
        for f in &t.files {
            let path = Path::new(f);
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, b"fLaC fake");
        }
    }
    // The log replays the fixture. A failed track has no section at all in
    // a real log, so a skipped track's section (from its success line to the
    // next section) is dropped.
    let mut log = String::new();
    let mut dropping = false;
    for l in text.lines() {
        let starts_section = l.starts_with("Track ")
            || l.starts_with("Album Loudness Summary:")
            || l.starts_with("Tracks ripped accurately:")
            || l.starts_with("Paranoia status counts:")
            || l.starts_with("Ripping errors:");
        if starts_section {
            dropping =
                skip.is_some_and(|n| l == format!("Track {n} ripped and encoded successfully!"));
        }
        if !dropping {
            log.push_str(l);
            log.push('\n');
        }
    }
    let _ = std::fs::write(Path::new(&dir).join(format!("{log_name}.log")), &log);
    let _ = std::fs::write(
        Path::new(&dir).join(format!("{cue_name}.cue")),
        "REM fake\n",
    );
    print!("{log}");
}
