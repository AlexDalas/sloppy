//! Finding and running the external command-line tools (cyanrip, rclone).
//!
//! Output is streamed line by line, where a "line" ends at `\n` or `\r`
//! (cyanrip redraws its progress with `\r`). Cancelling asks the tool to stop
//! gracefully (SIGINT on Unix) and kills it after a timeout.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
pub use tokio_util::sync::CancellationToken;

/// Name of the folder next to the app executable that holds bundled tools.
pub const BUNDLED_DIR: &str = "tools";

/// How long a tool gets to stop after a graceful stop request before it is killed.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{tool} was not found (looked in: {searched})")]
    NotFound { tool: String, searched: String },
    #[error("could not start {tool}: {source}")]
    Spawn {
        tool: String,
        source: std::io::Error,
    },
    #[error("error while running {tool}: {source}")]
    Io {
        tool: String,
        source: std::io::Error,
    },
}

/// Where a tool was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPath {
    pub path: PathBuf,
    pub source: ToolSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSource {
    /// Set by the user in Settings > Advanced.
    Configured,
    /// Shipped with the app in the `tools` folder.
    Bundled,
    /// Found on the system `PATH`.
    System,
}

/// Find a tool: a configured path first, then the bundled copy that came
/// with the app, then the system `PATH`. `name` is without extension
/// (`cyanrip`).
pub fn locate(name: &str, configured: Option<&Path>) -> Result<ToolPath, ToolError> {
    let bundled = std::env::current_exe()
        .map(|exe| bundled_dirs(&exe))
        .unwrap_or_default();
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    locate_in(name, configured, &bundled, &path_var)
}

/// Where the installers put the bundled tools, for the app at `exe`:
/// `tools` next to it (Windows, the AppImage), or
/// `../lib/<app>/tools` when it is in a `bin` folder (the .deb puts the app
/// in `/usr/bin` and the tools in `/usr/lib/sloppy-cd-organiser/tools`).
pub fn bundled_dirs(exe: &Path) -> Vec<PathBuf> {
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let mut dirs = vec![dir.join(BUNDLED_DIR)];
    if let (Some(stem), Some(prefix)) = (exe.file_stem(), dir.parent()) {
        dirs.push(prefix.join("lib").join(stem).join(BUNDLED_DIR));
    }
    dirs
}

fn locate_in(
    name: &str,
    configured: Option<&Path>,
    bundled: &[PathBuf],
    path_var: &OsString,
) -> Result<ToolPath, ToolError> {
    let file = exe_name(name);
    let mut searched = Vec::new();

    if let Some(p) = configured {
        if p.is_file() {
            return Ok(ToolPath {
                path: p.to_path_buf(),
                source: ToolSource::Configured,
            });
        }
        searched.push(p.display().to_string());
    }
    for dir in bundled {
        let p = dir.join(&file);
        if p.is_file() {
            return Ok(ToolPath {
                path: p,
                source: ToolSource::Bundled,
            });
        }
        searched.push(p.display().to_string());
    }
    for dir in std::env::split_paths(path_var) {
        let p = dir.join(&file);
        if p.is_file() {
            return Ok(ToolPath {
                path: p,
                source: ToolSource::System,
            });
        }
    }
    searched.push("PATH".into());
    Err(ToolError::NotFound {
        tool: name.into(),
        searched: searched.join(", "),
    })
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// One piece of output from a running tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Stdout(String),
    Stderr(String),
}

impl Output {
    pub fn text(&self) -> &str {
        match self {
            Output::Stdout(s) | Output::Stderr(s) => s,
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    /// Exit code, if the process exited normally.
    pub code: Option<i32>,
    /// True if the run was cancelled through the token.
    pub cancelled: bool,
}

/// What to run.
#[derive(Debug, Clone)]
pub struct Invocation {
    pub tool: String,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub current_dir: Option<PathBuf>,
    pub env: Vec<(OsString, OsString)>,
    pub grace: Duration,
    /// Written to the tool's stdin, which is then closed (else stdin is
    /// empty). For secrets: never logged, never on the command line.
    pub stdin: Option<Vec<u8>>,
}

impl Invocation {
    pub fn new(tool: impl Into<String>, program: impl Into<PathBuf>) -> Self {
        Self {
            tool: tool.into(),
            program: program.into(),
            args: Vec::new(),
            current_dir: None,
            env: Vec::new(),
            grace: DEFAULT_GRACE,
            stdin: None,
        }
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    pub fn arg(mut self, a: impl Into<OsString>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    pub fn env(mut self, k: impl Into<OsString>, v: impl Into<OsString>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }
}

/// Run a tool, sending each output line to `lines` as it arrives. Every line
/// is also logged at debug level. Returns when the process has exited and all
/// output has been read.
pub async fn run(
    inv: Invocation,
    lines: mpsc::UnboundedSender<Output>,
    cancel: CancellationToken,
) -> Result<Finished, ToolError> {
    tracing::info!(tool = %inv.tool, program = %inv.program.display(), args = ?inv.args, "starting tool");
    let mut cmd = Command::new(&inv.program);
    cmd.args(&inv.args)
        .stdin(if inv.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = &inv.current_dir {
        cmd.current_dir(dir);
    }
    for (k, v) in &inv.env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: no console window flashes up for the tool.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|source| ToolError::Spawn {
        tool: inv.tool.clone(),
        source,
    })?;

    if let (Some(bytes), Some(mut pipe)) = (inv.stdin.clone(), child.stdin.take()) {
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            // A tool that exits without reading is not an error here.
            let _ = pipe.write_all(&bytes).await;
            let _ = pipe.shutdown().await;
        });
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = stdout.map(|s| {
        let tx = lines.clone();
        let tool = inv.tool.clone();
        tokio::spawn(pump(s, tx, tool, Output::Stdout))
    });
    let err_task = stderr.map(|s| {
        let tx = lines.clone();
        let tool = inv.tool.clone();
        tokio::spawn(pump(s, tx, tool, Output::Stderr))
    });

    let io_err = |source| ToolError::Io {
        tool: inv.tool.clone(),
        source,
    };
    let mut cancelled = false;
    let status = tokio::select! {
        status = child.wait() => status.map_err(io_err)?,
        () = cancel.cancelled() => {
            cancelled = true;
            stop(&mut child, &inv.tool, inv.grace).await.map_err(io_err)?
        }
    };
    for t in [out_task, err_task].into_iter().flatten() {
        let _ = t.await;
    }
    tracing::info!(tool = %inv.tool, code = ?status.code(), cancelled, "tool finished");
    Ok(Finished {
        code: status.code(),
        cancelled,
    })
}

/// Run a tool to completion and collect all its output (for short commands
/// such as version checks and info queries).
pub async fn run_collect(
    inv: Invocation,
    cancel: CancellationToken,
) -> Result<(Finished, Vec<Output>), ToolError> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let finished = run(inv, tx, cancel).await?;
    let mut out = Vec::new();
    while let Ok(line) = rx.try_recv() {
        out.push(line);
    }
    Ok((finished, out))
}

async fn stop(
    child: &mut Child,
    tool: &str,
    grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    if !request_stop(child, tool) {
        // No polite way to ask: stop it now rather than wait out the grace.
        child.start_kill()?;
        return child.wait().await;
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            tracing::warn!(tool, "did not stop in time; killing");
            child.start_kill()?;
            child.wait().await
        }
    }
}

/// Ask the tool to stop. `false` when there is no way to ask, so the
/// caller kills it straight away.
#[cfg(unix)]
fn request_stop(child: &Child, tool: &str) -> bool {
    let Some(pid) = child.id().and_then(|p| libc::pid_t::try_from(p).ok()) else {
        return false;
    };
    tracing::info!(tool, pid, "asking tool to stop (SIGINT)");
    // SAFETY: plain kill(2) on a child we own; pid is our live child.
    unsafe {
        libc::kill(pid, libc::SIGINT);
    }
    true
}

#[cfg(not(unix))]
fn request_stop(_child: &Child, tool: &str) -> bool {
    // A console-less child on Windows can't be sent Ctrl+C reliably, so it
    // is killed straight away. Callers clean up partial files.
    tracing::info!(tool, "stopping tool");
    false
}

/// Reads raw bytes and splits on `\n` and `\r`, so progress lines redrawn
/// with `\r` arrive as separate lines. Empty lines are dropped. Invalid UTF-8
/// is replaced rather than failing.
async fn pump<R: AsyncRead + Unpin>(
    mut reader: R,
    tx: mpsc::UnboundedSender<Output>,
    tool: String,
    wrap: fn(String) -> Output,
) {
    let mut splitter = LineSplitter::default();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                for line in splitter.push(&buf[..n]) {
                    tracing::debug!(tool = %tool, "{line}");
                    let _ = tx.send(wrap(line));
                }
            }
            Err(e) => {
                tracing::warn!(tool = %tool, "reading output failed: {e}");
                break;
            }
        }
    }
    if let Some(line) = splitter.finish() {
        tracing::debug!(tool = %tool, "{line}");
        let _ = tx.send(wrap(line));
    }
}

/// Splits a byte stream into lines on `\n` or `\r`.
#[derive(Default)]
pub struct LineSplitter {
    pending: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' || b == b'\r' {
                self.flush_into(&mut out);
            } else {
                self.pending.push(b);
            }
        }
        out
    }

    pub fn finish(&mut self) -> Option<String> {
        let mut out = Vec::new();
        self.flush_into(&mut out);
        out.pop()
    }

    fn flush_into(&mut self, out: &mut Vec<String>) {
        if !self.pending.is_empty() {
            let line = String::from_utf8_lossy(&self.pending)
                .trim_end()
                .to_string();
            self.pending.clear();
            if !line.is_empty() {
                out.push(line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_cr_and_lf_across_chunks() {
        let mut s = LineSplitter::default();
        assert_eq!(
            s.push(b"Ripping track 1, progress - 1.0"),
            Vec::<String>::new()
        );
        assert_eq!(
            s.push(b"0%\rRipping track 1, progress - 2.00%   \r\nDone\n\nTr"),
            vec![
                "Ripping track 1, progress - 1.00%",
                "Ripping track 1, progress - 2.00%",
                "Done"
            ]
        );
        assert_eq!(s.finish(), Some("Tr".into()));
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        let mut s = LineSplitter::default();
        assert_eq!(s.push(b"caf\xe9\n"), vec!["caf\u{fffd}"]);
    }

    #[test]
    fn locate_prefers_configured_then_bundled_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe_dir = dir.path().join("app");
        let bundled = exe_dir.join(BUNDLED_DIR);
        let sys = dir.path().join("sys");
        std::fs::create_dir_all(&bundled).unwrap();
        std::fs::create_dir_all(&sys).unwrap();
        let file = exe_name("tool");
        std::fs::write(sys.join(&file), "").unwrap();
        let path_var = std::env::join_paths([&sys]).unwrap();

        let dirs = bundled_dirs(&exe_dir.join("app"));
        let found = locate_in("tool", None, &dirs, &path_var).unwrap();
        assert_eq!(found.source, ToolSource::System);

        std::fs::write(bundled.join(&file), "").unwrap();
        let found = locate_in("tool", None, &dirs, &path_var).unwrap();
        assert_eq!(found.source, ToolSource::Bundled);

        let configured = dir.path().join("mine");
        std::fs::write(&configured, "").unwrap();
        let found = locate_in("tool", Some(&configured), &dirs, &path_var).unwrap();
        assert_eq!(found.source, ToolSource::Configured);

        let missing = locate_in("nope", None, &dirs, &path_var);
        assert!(matches!(missing, Err(ToolError::NotFound { .. })));
    }

    /// The .deb layout: the app in `/usr/bin`, its tools in
    /// `/usr/lib/sloppy-cd-organiser/tools`.
    #[test]
    fn locate_finds_the_deb_layout() {
        let dir = tempfile::tempdir().unwrap();
        let usr = dir.path().join("usr");
        let tools = usr.join("lib/sloppy-cd-organiser").join(BUNDLED_DIR);
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join(exe_name("tool")), "").unwrap();
        let exe = usr.join("bin").join(exe_name("sloppy-cd-organiser"));
        let dirs = bundled_dirs(&exe);
        assert_eq!(dirs[0], usr.join("bin").join(BUNDLED_DIR));
        let found = locate_in("tool", None, &dirs, &OsString::new()).unwrap();
        assert_eq!(found.source, ToolSource::Bundled);
        assert_eq!(found.path, tools.join(exe_name("tool")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn streams_output_and_exit_code() {
        let inv = Invocation::new("sh", "/bin/sh")
            .args(["-c", "printf 'a\\rb\\n'; echo err >&2; exit 3"]);
        let (fin, out) = run_collect(inv, CancellationToken::new()).await.unwrap();
        assert_eq!(
            fin,
            Finished {
                code: Some(3),
                cancelled: false
            }
        );
        let stdout: Vec<_> = out
            .iter()
            .filter(|o| matches!(o, Output::Stdout(_)))
            .map(Output::text)
            .collect();
        assert_eq!(stdout, vec!["a", "b"]);
        assert!(out.contains(&Output::Stderr("err".into())));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdin_is_given_and_never_logged_as_an_argument() {
        let inv = Invocation::new("cat", "/bin/cat").stdin("secret\n");
        assert!(inv.args.is_empty());
        let (fin, out) = run_collect(inv, CancellationToken::new()).await.unwrap();
        assert_eq!(fin.code, Some(0));
        assert_eq!(out, vec![Output::Stdout("secret".into())]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_sends_sigint_then_waits() {
        // The script traps SIGINT, prints, and exits 0, like cyanrip's graceful stop.
        let script = "trap 'echo stopping; exit 0' INT; echo started; while :; do sleep 0.05; done";
        let inv = Invocation::new("sh", "/bin/sh").args(["-c", script]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        let handle = tokio::spawn(run(inv, tx, c));
        assert_eq!(rx.recv().await, Some(Output::Stdout("started".into())));
        cancel.cancel();
        let fin = handle.await.unwrap().unwrap();
        assert!(fin.cancelled);
        assert_eq!(fin.code, Some(0));
        assert_eq!(rx.recv().await, Some(Output::Stdout("stopping".into())));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancel_kills_at_once_on_windows() {
        // ping keeps running for about 30 s unless killed.
        let inv = Invocation::new("ping", "ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .grace(Duration::from_secs(20));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handle = tokio::spawn(run(inv, tx, cancel.clone()));
        assert!(rx.recv().await.is_some(), "ping printed something");
        let started = std::time::Instant::now();
        cancel.cancel();
        let fin = handle.await.unwrap().unwrap();
        assert!(fin.cancelled);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "stopped in {:?}, not after the grace period",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_after_grace_if_ignored() {
        let script = "trap '' INT; echo started; while :; do sleep 0.05; done";
        let inv = Invocation::new("sh", "/bin/sh")
            .args(["-c", script])
            .grace(Duration::from_millis(200));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let handle = tokio::spawn(run(inv, tx, cancel.clone()));
        assert_eq!(rx.recv().await, Some(Output::Stdout("started".into())));
        cancel.cancel();
        let fin = handle.await.unwrap().unwrap();
        assert!(fin.cancelled);
        assert_eq!(fin.code, None); // killed by signal
    }
}
