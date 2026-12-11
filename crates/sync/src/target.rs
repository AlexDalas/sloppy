//! Where the music goes, and how rclone is told about it.
//!
//! Remotes are rclone "on the fly" remotes (`:smb:<share>/<path>`) whose
//! settings come from environment variables, so there is no rclone config
//! file and no quoting of names with spaces or commas. The password reaches
//! rclone only as an obscured environment variable of the child process
//! (`docs/apis.md`, rclone).

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A server folder the music folder is copied into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// A Windows or Unraid share.
    Smb(SmbTarget),
    /// SSH file transfer (a key or a password).
    Sftp(SftpTarget),
    /// A folder on this computer or a mapped drive.
    Folder { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmbTarget {
    pub host: String,
    #[serde(default = "smb_port")]
    pub port: u16,
    pub user: String,
    /// The share name (`Media`).
    pub share: String,
    /// Folder inside the share (`Music/Library`); empty: the share.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpTarget {
    pub host: String,
    #[serde(default = "sftp_port")]
    pub port: u16,
    pub user: String,
    /// Absolute folder on the server (`/mnt/user/Media/...`).
    pub path: String,
    #[serde(default)]
    pub auth: SftpAuth,
    /// The server's public keys ("algo base64"), pinned on first connect.
    /// Any other key is refused.
    #[serde(default)]
    pub host_keys: Vec<String>,
}

/// How to log in over SFTP.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "with", rename_all = "lowercase")]
pub enum SftpAuth {
    /// The keys loaded in the SSH agent.
    #[default]
    Agent,
    /// A private key file (`~/.ssh/id_ed25519`).
    Key { file: PathBuf },
    /// A password (kept in the OS keychain).
    Password,
}

impl SftpAuth {
    /// The usual private key in `ssh_dir` (`~/.ssh`), as `ssh` would use
    /// it, else the SSH agent.
    pub fn usual(ssh_dir: &std::path::Path) -> Self {
        ["id_ed25519", "id_ecdsa", "id_rsa"]
            .iter()
            .map(|n| ssh_dir.join(n))
            .find(|p| p.is_file())
            .map_or(SftpAuth::Agent, |file| SftpAuth::Key { file })
    }
}

fn smb_port() -> u16 {
    445
}

fn sftp_port() -> u16 {
    22
}

impl Target {
    /// What the user sees, e.g. `music@192.168.1.20 › Media/Jellyfin`.
    pub fn describe(&self) -> String {
        match self {
            Target::Smb(t) => {
                let path = join(&t.share, &t.path);
                format!("{}@{} › {path}", t.user, t.host)
            }
            Target::Sftp(t) => format!("{}@{} › {}", t.user, t.host, t.path),
            Target::Folder { path } => path.display().to_string(),
        }
    }

    /// Whether a password is used to log in (the SFTP key or agent needs
    /// none).
    pub fn wants_password(&self) -> bool {
        match self {
            Target::Smb(_) => true,
            Target::Sftp(t) => t.auth == SftpAuth::Password,
            Target::Folder { .. } => false,
        }
    }

    /// The key a password is kept under in the OS keychain.
    pub fn secret_key(&self) -> Option<String> {
        match self {
            Target::Smb(t) => Some(format!("smb://{}@{}:{}", t.user, t.host, t.port)),
            Target::Sftp(t) => Some(format!("sftp://{}@{}:{}", t.user, t.host, t.port)),
            Target::Folder { .. } => None,
        }
    }
}

fn join(a: &str, b: &str) -> String {
    let (a, b) = (a.trim_matches('/'), b.trim_matches('/'));
    match (a.is_empty(), b.is_empty()) {
        (_, true) => a.to_string(),
        (true, false) => b.to_string(),
        (false, false) => format!("{a}/{b}"),
    }
}

/// A password, kept out of logs and debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// How rclone reaches a target: the remote argument and the environment
/// that configures it.
#[derive(Clone, PartialEq, Eq)]
pub struct Remote {
    /// `:smb:share/path`, `:sftp:/path` or a local folder.
    pub arg: String,
    pub env: Vec<(String, String)>,
}

impl fmt::Debug for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the obscured password either.
        let keys: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("Remote")
            .field("arg", &self.arg)
            .field("env", &keys)
            .finish()
    }
}

impl Remote {
    /// `obscured`: the password as `rclone obscure` made it, if one is used.
    pub fn new(target: &Target, obscured: Option<&str>) -> Self {
        let mut env = Vec::new();
        let mut set = |k: &str, v: String| env.push((k.to_string(), v));
        let arg = match target {
            Target::Smb(t) => {
                set("RCLONE_SMB_HOST", t.host.clone());
                set("RCLONE_SMB_PORT", t.port.to_string());
                set("RCLONE_SMB_USER", t.user.clone());
                if let Some(p) = obscured {
                    set("RCLONE_SMB_PASS", p.to_string());
                }
                format!(":smb:{}", join(&t.share, &t.path))
            }
            Target::Sftp(t) => {
                set("RCLONE_SFTP_HOST", t.host.clone());
                set("RCLONE_SFTP_PORT", t.port.to_string());
                set("RCLONE_SFTP_USER", t.user.clone());
                match &t.auth {
                    SftpAuth::Agent => set("RCLONE_SFTP_KEY_USE_AGENT", "true".into()),
                    SftpAuth::Key { file } => {
                        set("RCLONE_SFTP_KEY_FILE", file.display().to_string());
                    }
                    SftpAuth::Password => {
                        if let Some(p) = obscured {
                            set("RCLONE_SFTP_PASS", p.to_string());
                        }
                    }
                }
                if !t.host_keys.is_empty() {
                    set("RCLONE_SFTP_HOST_KEYS", t.host_keys.join(","));
                }
                format!(":sftp:{}", t.path)
            }
            Target::Folder { path } => path.display().to_string(),
        };
        Self { arg, env }
    }

    /// The remote with `sub` (a path inside it) added.
    pub fn child(&self, sub: &str) -> Self {
        let sep = if self.arg.ends_with('/') || self.arg.ends_with(':') {
            ""
        } else {
            "/"
        };
        Self {
            arg: format!("{}{sep}{}", self.arg, sub.trim_start_matches('/')),
            env: self.env.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_smb() -> Target {
        Target::Smb(SmbTarget {
            host: "192.168.1.20".into(),
            port: 445,
            user: "music".into(),
            share: "Media".into(),
            path: "/Music/Library/".into(),
        })
    }

    #[test]
    fn smb_remote_comes_from_the_environment() {
        let r = Remote::new(&home_smb(), Some("obscured"));
        assert_eq!(r.arg, ":smb:Media/Music/Library");
        assert!(
            r.env
                .contains(&("RCLONE_SMB_HOST".into(), "192.168.1.20".into()))
        );
        assert!(r.env.contains(&("RCLONE_SMB_USER".into(), "music".into())));
        assert!(
            r.env
                .contains(&("RCLONE_SMB_PASS".into(), "obscured".into()))
        );
        assert!(
            !format!("{r:?}").contains("obscured"),
            "never in debug output"
        );
        assert_eq!(
            r.child(".sloppy-test").arg,
            ":smb:Media/Music/Library/.sloppy-test"
        );
    }

    #[test]
    fn sftp_remote_with_a_key_and_a_pinned_host() {
        let t = Target::Sftp(SftpTarget {
            host: "192.168.1.20".into(),
            port: 22,
            user: "root".into(),
            path: "/mnt/user/Media/Music/Library".into(),
            auth: SftpAuth::Agent,
            host_keys: vec!["ssh-ed25519 AAAA".into()],
        });
        assert!(!t.wants_password(), "the agent logs in");
        let r = Remote::new(&t, Some("ignored"));
        assert_eq!(r.arg, ":sftp:/mnt/user/Media/Music/Library");
        assert!(
            r.env
                .contains(&("RCLONE_SFTP_KEY_USE_AGENT".into(), "true".into()))
        );
        assert!(
            r.env
                .contains(&("RCLONE_SFTP_HOST_KEYS".into(), "ssh-ed25519 AAAA".into()))
        );
        assert!(!r.env.iter().any(|(k, _)| k == "RCLONE_SFTP_PASS"));
    }

    #[test]
    fn usual_key_is_the_one_ssh_would_use() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SftpAuth::usual(dir.path()), SftpAuth::Agent);
        std::fs::write(dir.path().join("id_rsa"), "").unwrap();
        std::fs::write(dir.path().join("id_ed25519"), "").unwrap();
        assert_eq!(
            SftpAuth::usual(dir.path()),
            SftpAuth::Key {
                file: dir.path().join("id_ed25519")
            }
        );
    }

    #[test]
    fn describe_and_keychain_key() {
        let t = home_smb();
        assert_eq!(t.describe(), "music@192.168.1.20 › Media/Music/Library");
        assert_eq!(
            t.secret_key().as_deref(),
            Some("smb://music@192.168.1.20:445")
        );
        assert_eq!(format!("{:?}", Secret::new("hunter2")), "Secret(…)");
    }

    #[test]
    fn settings_round_trip() {
        let t = home_smb();
        let s = toml::to_string(&t).unwrap();
        assert!(s.contains("kind = \"smb\""), "{s}");
        assert_eq!(toml::from_str::<Target>(&s).unwrap(), t);
    }
}
