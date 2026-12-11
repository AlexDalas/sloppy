//! "Copy diagnostics": a plain-text report for a problem report on GitHub.
//! App version, system, drives, tools, a few settings and the end of the
//! log. Home folders become `~`, and values of anything named like a
//! password, token, secret or user are hidden; server passwords are never
//! logged in the first place (rclone gets them through its environment).

use std::path::{Path, PathBuf};
use std::time::Duration;

use sloppy_core_api::{APP_NAME, APP_VERSION, ISSUES_URL};
use sloppy_settings::Settings;
use sloppy_sync::Target;
use sloppy_tools::{Invocation, Output, ToolPath, ToolSource, run_collect};
use tokio_util::sync::CancellationToken;

/// Lines of the log in the report (the newest).
const LOG_LINES: usize = 200;
/// Longer log lines are cut (rclone's argument lists can be long).
const LINE_CHARS: usize = 600;
/// A tool that does not answer `--version` in this time is reported so.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);

/// What the app found at start, kept for the report.
pub struct Context {
    pub cyanrip: Result<ToolPath, String>,
    pub rclone: Result<ToolPath, String>,
    pub log_dir: PathBuf,
    pub settings_file: PathBuf,
}

/// Everything in the report, gathered.
struct Facts {
    system: String,
    drives: Vec<String>,
    tools: Vec<String>,
    settings: Vec<String>,
    log: Vec<String>,
}

/// Gather the facts (asks the tools and drives, reads the log) and write
/// the report, with private details hidden.
pub async fn report(ctx: &Context) -> String {
    let drives = tokio::task::spawn_blocking(|| {
        sloppy_rip::drives::list()
            .iter()
            .map(|d| match d.model_name() {
                Some(model) => format!("{}: {model}", d.path),
                None => format!("{}: model unknown", d.path),
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    let tools = vec![
        tool_line("cyanrip", &ctx.cyanrip, &["-V"]).await,
        tool_line("rclone", &ctx.rclone, &["version"]).await,
    ];
    let settings = Settings::load_or_default(&ctx.settings_file);
    let log_dir = ctx.log_dir.clone();
    let log = tokio::task::spawn_blocking(move || last_log_lines(&log_dir, LOG_LINES))
        .await
        .unwrap_or_default();
    let facts = Facts {
        system: system().await,
        drives,
        tools,
        settings: settings_lines(&settings),
        log,
    };
    let home = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf());
    hide_private(&write(&facts), home.as_deref())
}

fn write(f: &Facts) -> String {
    let mut out = format!(
        "{APP_NAME} {APP_VERSION} diagnostics\n\
         Report problems at {ISSUES_URL}\n\n\
         System: {}\n",
        f.system
    );
    out.push_str("Drives:\n");
    if f.drives.is_empty() {
        out.push_str("  none found\n");
    }
    for d in &f.drives {
        out.push_str(&format!("  {d}\n"));
    }
    out.push_str("Tools:\n");
    for t in &f.tools {
        out.push_str(&format!("  {t}\n"));
    }
    out.push_str("Settings:\n");
    for s in &f.settings {
        out.push_str(&format!("  {s}\n"));
    }
    out.push_str(&format!("Log (last {} lines):\n", f.log.len()));
    for l in &f.log {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// "cyanrip: /usr/bin/cyanrip (system), cyanrip 0.9.3.1 (...)".
async fn tool_line(name: &str, found: &Result<ToolPath, String>, args: &[&str]) -> String {
    let found = match found {
        Ok(f) => f,
        Err(e) => return format!("{name}: not found ({e})"),
    };
    let source = match found.source {
        ToolSource::Configured => "set in settings",
        ToolSource::Bundled => "included with the app",
        ToolSource::System => "system",
    };
    let inv = Invocation::new(name, found.path.clone()).args(args.iter().copied());
    let version =
        match tokio::time::timeout(ASK_TIMEOUT, run_collect(inv, CancellationToken::new())).await {
            Ok(Ok((_, out))) => out
                .iter()
                .map(Output::text)
                .map(str::trim)
                .find(|l| l.to_lowercase().starts_with(name))
                .map(str::to_string)
                .unwrap_or_else(|| "version not shown".into()),
            Ok(Err(e)) => format!("could not be started: {e}"),
            Err(_) => "did not answer".into(),
        };
    format!("{name}: {} ({source}), {version}", found.path.display())
}

#[cfg(target_os = "linux")]
async fn system() -> String {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|n| n.trim_matches('"').to_string())
        .unwrap_or_else(|| "Linux".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    format!(
        "{name}, kernel {}, {} {session}",
        kernel.trim(),
        std::env::consts::ARCH
    )
    .trim_end()
    .to_string()
}

#[cfg(windows)]
async fn system() -> String {
    // "Microsoft Windows [Version 10.0.26100.2605]"
    let inv = Invocation::new("cmd", "cmd").args(["/C", "ver"]);
    let ver =
        match tokio::time::timeout(ASK_TIMEOUT, run_collect(inv, CancellationToken::new())).await {
            Ok(Ok((_, out))) => out
                .iter()
                .map(Output::text)
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string),
            _ => None,
        };
    format!(
        "{}, {}",
        ver.unwrap_or_else(|| "Windows".into()),
        std::env::consts::ARCH
    )
}

#[cfg(not(any(target_os = "linux", windows)))]
async fn system() -> String {
    format!("{}, {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The settings that most often explain a problem (no server details).
fn settings_lines(s: &Settings) -> Vec<String> {
    let folder = match s.general.music_folder() {
        Some(p) if p.is_dir() => format!("{} (found)", p.display()),
        Some(p) => format!("{} (missing)", p.display()),
        None => "none".into(),
    };
    let server = match &s.server.target {
        None => "not set up",
        Some(Target::Smb(_)) => "share (SMB)",
        Some(Target::Sftp(_)) => "SFTP",
        Some(Target::Folder { .. }) => "folder",
    };
    vec![
        format!("Music folder: {folder}"),
        format!(
            "Ripping: paranoia {}, fast first {}, retries {}",
            s.ripping.paranoia,
            yes_no(s.ripping.fast_first),
            s.ripping.max_retries
        ),
        format!("Drive offsets: {:?}", s.ripping.drive_offsets),
        format!("Server: {server}"),
    ]
}

fn yes_no(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The newest `count` lines over the app's log files (one per day).
fn last_log_lines(dir: &Path, count: usize) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("sloppy-cd-organiser") && n.ends_with(".log"))
        })
        .collect();
    // Dated names: newest last.
    files.sort();
    let mut lines: Vec<String> = Vec::new();
    for f in files.iter().rev() {
        let text = std::fs::read(f).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut these: Vec<String> = text.lines().map(cut).collect();
        these.append(&mut lines);
        lines = these;
        if lines.len() >= count {
            break;
        }
    }
    let skip = lines.len().saturating_sub(count);
    lines.split_off(skip)
}

fn cut(line: &str) -> String {
    match line.char_indices().nth(LINE_CHARS) {
        Some((i, _)) => format!("{}...", &line[..i]),
        None => line.to_string(),
    }
}

/// Home folders as `~`; values of password-, token-, secret- and user-like
/// keys (`password=...`, `user: ...`) and the user before `@host` hidden.
fn hide_private(text: &str, home: Option<&Path>) -> String {
    let mut text = text.to_string();
    if let Some(home) = home.map(|h| h.display().to_string())
        && home.len() > 1
    {
        text = text.replace(&home, "~");
        // Logged with the other slash too (Windows paths in debug output).
        text = text.replace(&home.replace('\\', "/"), "~");
        text = text.replace(&home.replace('\\', "\\\\"), "~");
    }
    text.lines()
        .map(hide_values)
        .map(|l| hide_users_at(&l))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

const PRIVATE_KEYS: [&str; 5] = ["pass", "token", "secret", "user", "key_file"];

/// `password=abc` → `password=<hidden>`; also `"pass": "abc"` and `user: x`.
fn hide_values(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find(['=', ':']) {
        let (before, after) = rest.split_at(i);
        let sep = &after[..1];
        let after = &after[1..];
        out.push_str(before);
        out.push_str(sep);
        let key: String = before
            .chars()
            .rev()
            .skip_while(|c| *c == '"' || *c == ' ')
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
            .to_lowercase();
        let private = !key.is_empty() && PRIVATE_KEYS.iter().any(|k| key.contains(k));
        if !private {
            rest = after;
            continue;
        }
        // The value: optional spaces, then quoted or up to a delimiter.
        let trimmed = after.trim_start();
        out.push_str(&after[..after.len() - trimmed.len()]);
        let end = if let Some(q) = trimmed.strip_prefix('"') {
            q.find('"').map_or(trimmed.len(), |j| j + 2)
        } else {
            trimmed
                .find([' ', ',', ']', ')', '}', '"', '\''])
                .unwrap_or(trimmed.len())
        };
        if end > 0 {
            out.push_str("<hidden>");
        }
        rest = &trimmed[end..];
    }
    out.push_str(rest);
    out
}

/// `music@192.168.1.20` → `<user>@192.168.1.20`.
fn hide_users_at(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find('@') {
        let (before, after) = rest.split_at(i);
        let start = before
            .rfind(|c: char| !(c.is_alphanumeric() || "._-".contains(c)))
            .map_or(0, |j| j + 1);
        let host_follows = after[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric());
        out.push_str(&before[..start]);
        if start < before.len() && host_follows {
            out.push_str("<user>");
        } else {
            out.push_str(&before[start..]);
        }
        out.push('@');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // test code
    use super::*;

    #[test]
    fn hides_passwords_users_and_home() {
        let home = if cfg!(windows) {
            PathBuf::from(r"C:\Users\Sam")
        } else {
            PathBuf::from("/home/sam")
        };
        let music = home.join("Music");
        let text = format!(
            "args=[\"--ask-password=false\", \"copy\", \"{}\"]\n\
             Connected to music@192.168.1.20 › Media\n\
             {{\"password\": \"hunter2\", \"user\": \"sam\", \"host\": \"tower\"}}\n\
             RCLONE_SMB_PASS=abc RCLONE_SMB_USER=sam token: xyz\n\
             time=12:30:01 tool=rclone",
            music.display()
        );
        let shown = hide_private(&text, Some(&home));
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            shown,
            format!(
                "args=[\"--ask-password=<hidden>\", \"copy\", \"~{sep}Music\"]\n\
                 Connected to <user>@192.168.1.20 › Media\n\
                 {{\"password\": <hidden>, \"user\": <hidden>, \"host\": \"tower\"}}\n\
                 RCLONE_SMB_PASS=<hidden> RCLONE_SMB_USER=<hidden> token: <hidden>\n\
                 time=12:30:01 tool=rclone\n"
            )
        );
        assert!(!shown.contains("hunter2") && !shown.contains("sam"));
    }

    #[test]
    fn report_has_every_part() {
        let facts = Facts {
            system: "Linux".into(),
            drives: vec!["/dev/sr0: HL-DT-ST DVDRAM GP65NB60".into()],
            tools: vec!["cyanrip: not found (no cyanrip)".into()],
            settings: settings_lines(&Settings::default()),
            log: vec!["INFO started".into()],
        };
        let r = write(&facts);
        assert!(r.starts_with(&format!("{APP_NAME} {APP_VERSION} diagnostics\n")));
        assert!(r.contains(ISSUES_URL));
        assert!(r.contains("Drives:\n  /dev/sr0: HL-DT-ST DVDRAM GP65NB60\n"));
        assert!(r.contains("  cyanrip: not found (no cyanrip)\n"));
        assert!(r.contains("  Server: not set up\n"));
        assert!(r.ends_with("Log (last 1 lines):\nINFO started\n"));
    }

    #[test]
    fn newest_log_lines_across_days() {
        let dir = tempfile::tempdir().unwrap();
        let day = |d: &str, lines: std::ops::Range<u32>| {
            let text: String = lines.map(|n| format!("{d} line {n}\n")).collect();
            std::fs::write(
                dir.path().join(format!("sloppy-cd-organiser.{d}.log")),
                text,
            )
            .unwrap();
        };
        day("2026-12-09", 0..5);
        day("2026-12-10", 0..3);
        std::fs::write(dir.path().join("other.txt"), "not a log").unwrap();
        let lines = last_log_lines(dir.path(), 4);
        assert_eq!(
            lines,
            [
                "2026-12-09 line 4",
                "2026-12-10 line 0",
                "2026-12-10 line 1",
                "2026-12-10 line 2"
            ]
        );
        let long = "x".repeat(LINE_CHARS + 10);
        assert_eq!(cut(&long).chars().count(), LINE_CHARS + 3);
    }
}
