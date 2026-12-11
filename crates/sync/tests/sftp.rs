//! The real rclone against a throwaway sshd of the test's own (a free
//! local port, temporary keys): pin the host key, check, copy, and refuse a
//! server whose key changed. Skipped where sshd or rclone is missing.
#![cfg(unix)]
#![allow(clippy::unwrap_used)] // test code

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use sloppy_sync::{
    Rclone, Remote, SftpAuth, SftpTarget, SyncError, Target, Uploader, music_filters,
};
use sloppy_tools::CancellationToken;
use tokio::sync::mpsc;

struct Sshd {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn keygen(path: &Path) {
    let ok = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

fn sshd() -> Option<Sshd> {
    let bin = ["/usr/bin/sshd", "/usr/sbin/sshd"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())?;
    if Command::new("ssh-keygen").arg("-?").output().is_err() {
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    keygen(&d.join("hostkey"));
    keygen(&d.join("clientkey"));
    std::fs::copy(d.join("clientkey.pub"), d.join("authorized_keys")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        d.join("sshd_config"),
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/hostkey\n\
             AuthorizedKeysFile {d}/authorized_keys\nPidFile {d}/sshd.pid\n\
             StrictModes no\nPasswordAuthentication no\n\
             KbdInteractiveAuthentication no\nUsePAM no\n\
             Subsystem sftp internal-sftp\n",
            d = d.display()
        ),
    )
    .unwrap();
    let child = Command::new(bin)
        .arg("-D")
        .arg("-f")
        .arg(d.join("sshd_config"))
        .arg("-E")
        .arg(d.join("sshd.log"))
        .stdin(Stdio::null())
        .spawn()
        .ok()?;
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(Sshd { child, port, dir });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("sshd did not start: skipped");
    None
}

fn user() -> String {
    let out = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[tokio::test]
async fn pin_check_copy_and_refuse_a_changed_server() {
    let Ok(tool) = sloppy_tools::locate("rclone", None) else {
        eprintln!("rclone not installed: skipped");
        return;
    };
    let Some(server) = sshd() else {
        eprintln!("sshd not installed: skipped");
        return;
    };
    let r = Rclone::new(tool.path);
    let d = server.dir.path();
    let music_on_server = d.join("Server Music");
    std::fs::create_dir(&music_on_server).unwrap();
    let mut target = SftpTarget {
        host: "127.0.0.1".into(),
        port: server.port,
        user: user(),
        path: music_on_server.display().to_string(),
        auth: SftpAuth::Key {
            file: d.join("clientkey"),
        },
        host_keys: Vec::new(),
    };

    let pinned = r
        .pin_host(
            &Remote::new(&Target::Sftp(target.clone()), None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let host_pub = std::fs::read_to_string(d.join("hostkey.pub")).unwrap();
    let expected: String = host_pub
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(pinned.keys, vec![expected]);
    assert!(pinned.fingerprint.starts_with("SHA256:"), "{pinned:?}");
    target.host_keys = pinned.keys;
    let remote = Remote::new(&Target::Sftp(target.clone()), None);

    r.check(&remote, CancellationToken::new()).await.unwrap();
    assert_eq!(std::fs::read_dir(&music_on_server).unwrap().count(), 0);

    let src = d.join("Music");
    std::fs::create_dir_all(src.join("Band/Album")).unwrap();
    std::fs::write(src.join("Band/Album/01 - Song.flac"), [1u8; 5000]).unwrap();
    let job = sloppy_sync::Job {
        source: src,
        remote: remote.clone(),
        filters: music_filters(),
        direction: Default::default(),
        bwlimit: None,
        trash: "t".into(),
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    let sent = r.send(&job, tx, CancellationToken::new()).await.unwrap();
    assert_eq!((sent.new_files, sent.bytes), (1, 5000));
    assert!(music_on_server.join("Band/Album/01 - Song.flac").is_file());

    // Another server (or a man in the middle) on the same address.
    let other = std::fs::read_to_string(d.join("clientkey.pub")).unwrap();
    target.host_keys = vec![
        other
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" "),
    ];
    let wrong = Remote::new(&Target::Sftp(target.clone()), None);
    let e = r.check(&wrong, CancellationToken::new()).await.unwrap_err();
    assert!(matches!(e, SyncError::HostKey(_)), "{e:?}");

    // A login the server refuses.
    target.auth = SftpAuth::Key {
        file: d.join("hostkey"),
    };
    target.host_keys = Vec::new();
    let e = r
        .pin_host(
            &Remote::new(&Target::Sftp(target), None),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, SyncError::Login(_)), "{e:?}");
}
