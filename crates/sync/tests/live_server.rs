//! Against a real server, by hand only (`--ignored`), read-only: pin an
//! SFTP server's key and list the folder. Set `SLOPPY_LIVE_SFTP` to
//! `user@host:/path` and `SLOPPY_LIVE_KEY` to a private key file.
#![allow(clippy::unwrap_used)] // test code

use sloppy_sync::{Rclone, Remote, SftpAuth, SftpTarget, Target, Uploader};
use sloppy_tools::CancellationToken;

#[tokio::test]
#[ignore = "talks to a real server; run by hand"]
async fn pin_a_real_sftp_server() {
    let spec = std::env::var("SLOPPY_LIVE_SFTP").unwrap();
    let key = std::env::var("SLOPPY_LIVE_KEY").unwrap();
    let (user, rest) = spec.split_once('@').unwrap();
    let (host, path) = rest.split_once(':').unwrap();
    let r = Rclone::new(sloppy_tools::locate("rclone", None).unwrap().path);
    let mut t = SftpTarget {
        host: host.into(),
        port: 22,
        user: user.into(),
        path: path.into(),
        auth: SftpAuth::Key { file: key.into() },
        host_keys: Vec::new(),
    };
    let pinned = r
        .pin_host(
            &Remote::new(&Target::Sftp(t.clone()), None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    println!("pinned {} ({})", pinned.keys.join(", "), pinned.fingerprint);
    assert!(pinned.fingerprint.starts_with("SHA256:"));
    t.host_keys = pinned.keys;
    // Listing again with the key pinned works (no trust on first use now).
    let p = r
        .pin_host(
            &Remote::new(&Target::Sftp(t), None),
            CancellationToken::new(),
        )
        .await;
    println!("second connect with the pinned key: {p:?}");
}
