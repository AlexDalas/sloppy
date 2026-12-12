//! "Send to server": the music folder copied to a server folder with rclone
//! (SMB, SFTP, or a local or mapped folder).
//!
//! - [`Target`] says where (user settings); [`Remote`] is how rclone gets
//!   there: settings in the child's environment, the password only
//!   obscured and only there (it is kept in the OS keychain).
//! - [`Uploader`] is the edge to rclone (a fake in tests): connection check,
//!   preview (`--dry-run --combined`), copy with progress (`--use-json-log`).
//!   A copy makes one side the same as the other (`rclone sync`); what it
//!   replaces or removes goes into a trash folder there, never deleted.
//!
//! The endpoints and output formats used are in `docs/apis.md` (rclone).

pub mod log;
pub mod rclone;
pub mod secrets;
pub mod target;

pub use log::{Change, InFlight, Stats};
pub use rclone::{
    CHECK_FILE, Direction, HostKey, Job, Preview, PreviewFile, Rclone, STAMP_FILE, Sent, SyncError,
    TRASH_DIR, Uploader, classify, music_filters,
};
#[cfg(feature = "keychain")]
pub use secrets::Keychain;
pub use secrets::{MemorySecrets, OrForNow, SecretError, Secrets};
pub use target::{Remote, Secret, SftpAuth, SftpTarget, SmbTarget, Target};
