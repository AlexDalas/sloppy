//! Typed settings stored as TOML in the per-user config folder.
//!
//! Every field has a default, so a missing or partial file still loads. Unknown
//! keys are ignored so that older versions can read newer files.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sloppy_core_api::{APP_DIR_NAME_UNIX, APP_DIR_NAME_WINDOWS, ThemeMode};

/// Version of the settings file layout. Bump and add a migration when a change
/// is not backwards compatible.
pub const SCHEMA_VERSION: u32 = 1;

const FILE_NAME: &str = "settings.toml";

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("could not find the user's home folder")]
    NoHome,
    #[error("could not read or write {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("settings file {path} is not valid: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("could not encode settings: {0}")]
    Encode(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub general: General,
    pub appearance: Appearance,
    pub ripping: Ripping,
    pub files: Files,
    pub metadata: Metadata,
    pub cover_art: CoverArt,
    pub lyrics: Lyrics,
    pub playback: Playback,
    pub server: Server,
    pub advanced: Advanced,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            general: General::default(),
            appearance: Appearance::default(),
            ripping: Ripping::default(),
            files: Files::default(),
            metadata: Metadata::default(),
            cover_art: CoverArt::default(),
            lyrics: Lyrics::default(),
            playback: Playback::default(),
            server: Server::default(),
            advanced: Advanced::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Where the music library lives. `None` means the OS music folder.
    pub music_folder: Option<PathBuf>,
    /// Ask GitHub for a newer release when the app starts.
    pub check_for_updates: bool,
    /// The first-run welcome was gone through. Only a first start (no
    /// settings file yet) begins with `false`, so people who used the app
    /// before the welcome existed never see it.
    pub welcome_done: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            music_folder: None,
            check_for_updates: true,
            welcome_done: true,
        }
    }
}

impl General {
    /// The configured music folder, or the OS default (`~/Music`,
    /// `%USERPROFILE%\Music`).
    pub fn music_folder(&self) -> Option<PathBuf> {
        self.music_folder.clone().or_else(|| {
            directories::UserDirs::new().and_then(|u| {
                u.audio_dir()
                    .map(Path::to_path_buf)
                    .or_else(|| Some(u.home_dir().join("Music")))
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: ThemeMode,
    /// The sidebar shows only its icons.
    pub sidebar_folded: bool,
    /// Text size in percent of the normal size (100 to 150).
    pub text_size: u16,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            sidebar_folded: false,
            text_size: 100,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ripping {
    /// cyanrip `-P`, 0 to 3 (3 = max), for careful reads.
    pub paranoia: u8,
    /// Read discs AccurateRip knows quickly (`-P 0`) and read again
    /// carefully (`paranoia`) only the tracks AccurateRip does not confirm.
    pub fast_first: bool,
    /// cyanrip `-r`.
    pub max_retries: u32,
    pub eject_when_done: bool,
    pub auto_rip_on_insert: bool,
    /// Measured or user-set read offsets, keyed by normalised drive model
    /// (e.g. "HL-DT-ST DVDRAM GP65NB60"). Missing drives use the published offset.
    pub drive_offsets: BTreeMap<String, i32>,
    /// Offsets measured per drive model, for drives AccurateRip does not
    /// list (decision 0002: 3 discs must agree).
    pub offset_measurements: BTreeMap<String, Vec<OffsetMeasurement>>,
}

/// One offset measurement and the disc it was taken on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetMeasurement {
    pub disc_id: String,
    /// The most confident match.
    pub offset: i32,
    /// Every offset the disc matched AccurateRip at (empty in settings
    /// written before 11 Dec 2026: then only `offset`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<i32>,
}

impl OffsetMeasurement {
    /// The offsets this disc matched at.
    pub fn offsets(&self) -> Vec<i32> {
        if self.matches.is_empty() {
            vec![self.offset]
        } else {
            self.matches.clone()
        }
    }
}

impl Default for Ripping {
    fn default() -> Self {
        Self {
            paranoia: 3,
            fast_first: true,
            max_retries: 10,
            eject_when_done: true,
            auto_rip_on_insert: false,
            drive_offsets: BTreeMap::new(),
            offset_measurements: BTreeMap::new(),
        }
    }
}

/// How multi-disc albums are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MultiDiscLayout {
    /// `Album/Disc 02/01 - Title.flac`
    #[default]
    Subfolder,
    /// `Album/2-01 - Title.flac`
    Prefix,
}

/// Folder and file naming (Settings → Files).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Files {
    /// Naming pattern; syntax and presets in `sloppy_meta::naming`. Must stay
    /// equal to `sloppy_meta::naming::DEFAULT_TEMPLATE` (checked in meta's tests).
    pub naming_template: String,
    pub multi_disc: MultiDiscLayout,
    /// Replace characters that Windows and SMB shares cannot store.
    pub windows_safe_names: bool,
}

/// The default naming pattern: the chosen default, `Artist/Album/01 - Title.flac`.
pub const DEFAULT_NAMING_TEMPLATE: &str = "{albumartist}/{album}/{tracknumber:02} - {title}";

impl Default for Files {
    fn default() -> Self {
        Self {
            naming_template: DEFAULT_NAMING_TEMPLATE.into(),
            multi_disc: MultiDiscLayout::Subfolder,
            windows_safe_names: true,
        }
    }
}

/// Metadata choices (Settings → Metadata).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metadata {
    /// ISO country code to prefer among releases; `None` = from the system
    /// locale.
    pub preferred_country: Option<String>,
    /// `{year}` in names uses the original release year.
    pub prefer_original_year: bool,
    pub write_genres: bool,
    /// Email GnuDB (the CD database K3b uses) requires in every request.
    /// GnuDB is only asked when this is set.
    pub gnudb_contact: Option<String>,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            preferred_country: None,
            prefer_original_year: true,
            write_genres: true,
            gnudb_contact: None,
        }
    }
}

impl Metadata {
    /// The preferred country: the setting, else the system locale's region
    /// (`en_AU.UTF-8` → `AU`).
    pub fn country(&self) -> Option<String> {
        self.preferred_country
            .clone()
            .filter(|c| c.len() == 2)
            .or_else(locale_country)
    }
}

/// Region of the POSIX locale (`LC_ALL`, `LC_MESSAGES`, `LANG`). Windows
/// has no such variables; there the setting decides (M7 adds the OS call).
pub fn locale_country() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .and_then(|v| country_from_locale(&v))
}

fn country_from_locale(locale: &str) -> Option<String> {
    let base = locale.split(['.', '@']).next()?;
    let (_, region) = base.split_once(['_', '-'])?;
    (region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| region.to_ascii_uppercase())
}

/// Where covers come from, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoverSourceOrder {
    #[default]
    AppleFirst,
    CoverArtArchiveFirst,
    CoverArtArchiveOnly,
}

/// Settings → Cover art.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoverArt {
    pub source_order: CoverSourceOrder,
    /// Edge length in pixels to ask for (also the largest embedded size).
    pub size: u32,
    /// Save `cover.jpg` in the album folder.
    pub save_file: bool,
    /// Embed the cover in every track.
    pub embed: bool,
}

impl Default for CoverArt {
    fn default() -> Self {
        Self {
            source_order: CoverSourceOrder::AppleFirst,
            size: 1200,
            save_file: true,
            embed: true,
        }
    }
}

/// Settings → Lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lyrics {
    pub fetch_when_ripping: bool,
    /// Write lyrics next to the track: `<track>.lrc` when synced,
    /// `<track>.txt` when not.
    pub save_lrc: bool,
    /// Write the `LYRICS` tag (off by default: files beside the songs are
    /// enough for Navidrome and keep the FLACs untouched by lyric fixes).
    pub embed: bool,
    /// Use synced lyrics when LRCLIB has both.
    pub prefer_synced: bool,
}

impl Default for Lyrics {
    fn default() -> Self {
        Self {
            fetch_when_ripping: true,
            save_lrc: true,
            embed: false,
            prefer_synced: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Playback {
    /// 0 to 100; kept between runs.
    pub volume: u8,
}

impl Default for Playback {
    fn default() -> Self {
        Self { volume: 80 }
    }
}

/// "Send to server". The password is in the OS keychain, never here.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// Where the music folder is copied to; `None` until set up.
    pub target: Option<sloppy_sync::Target>,
    /// rclone `--bwlimit` (`4M` = 4 MB/s); `None`: as fast as it goes.
    pub bandwidth_limit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Advanced {
    /// Use this cyanrip instead of the bundled or system copy.
    pub cyanrip_path: Option<PathBuf>,
    /// Use this rclone instead of the bundled or system copy.
    pub rclone_path: Option<PathBuf>,
    /// Log at debug level for the app's own crates (from the next start).
    pub detailed_log: bool,
}

/// Where settings, the database and logs are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl AppDirs {
    /// Windows: settings in `%APPDATA%\SloppyCDOrganiser` (Roaming), the
    /// library, thumbnails and logs in `%LOCALAPPDATA%\SloppyCDOrganiser`
    /// (decided 8 Dec 2026: caches stay on the PC). Linux:
    /// `~/.config/sloppy-cd-organiser` and `~/.local/share/sloppy-cd-organiser`.
    pub fn from_os() -> Result<Self, SettingsError> {
        let base = directories::BaseDirs::new().ok_or(SettingsError::NoHome)?;
        let name = if cfg!(windows) {
            APP_DIR_NAME_WINDOWS
        } else {
            APP_DIR_NAME_UNIX
        };
        Ok(Self {
            config: base.config_dir().join(name),
            data: base.data_local_dir().join(name),
        })
    }

    /// Before 8 Dec 2026 the data lived beside the settings on Windows
    /// (Roaming). Move it to [`Self::data`] before anything opens it; runs
    /// on every start, so what could not move (a file another copy of the
    /// app still has open) is tried again next time. Never overwrites.
    /// Returns what could not be moved. Windows only: elsewhere the data
    /// never lived there.
    pub fn move_old_data(&self) -> Vec<String> {
        if !cfg!(windows) || self.config == self.data {
            return Vec::new();
        }
        move_data(&self.config, &self.data)
    }
}

/// Added to an old entry whose name is already taken in the new place.
const OLD_COPY_SUFFIX: &str = ".from-roaming";

/// SQLite's side files: they belong to their database and must never sit
/// beside another one.
const DB_SIDE_FILES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Move every entry of `from` except the settings files into `to`. An
/// entry already in `to` is kept; the old one moves beside it as
/// `<name>.from-roaming` (with its SQLite side files), so it is not lost
/// and does not come up again on every start.
fn move_data(from: &Path, to: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(from) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // settings.toml, .tmp, .bad stay with the settings
        .filter(|n| !n.starts_with(FILE_NAME))
        .collect();
    let taken: std::collections::HashSet<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| to.join(n).exists())
        .collect();
    let mut problems = Vec::new();
    for name in &names {
        let database = DB_SIDE_FILES.iter().find_map(|s| name.strip_suffix(s));
        let clash = taken.contains(name.as_str()) || database.is_some_and(|d| taken.contains(d));
        let dest = if clash {
            to.join(format!("{name}{OLD_COPY_SUFFIX}"))
        } else {
            to.join(name)
        };
        if dest.exists() {
            problems.push(format!("{name}: {} is already there", dest.display()));
            continue;
        }
        let old = from.join(name);
        if let Err(err) = fs::create_dir_all(to).and_then(|()| fs::rename(&old, &dest)) {
            problems.push(format!("{}: {err}", old.display()));
        }
    }
    problems
}

impl AppDirs {
    pub fn settings_file(&self) -> PathBuf {
        self.config.join(FILE_NAME)
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data.join("logs")
    }

    /// The library index (a cache; safe to delete).
    pub fn library_db(&self) -> PathBuf {
        self.data.join("library.db")
    }

    /// The app's copy of AccurateRip's drive offset list.
    pub fn drive_list(&self) -> PathBuf {
        self.data.join("drive-offsets.txt")
    }

    /// Cached album cover thumbnails.
    pub fn thumbs_dir(&self) -> PathBuf {
        self.data.join("thumbs")
    }
}

impl Settings {
    /// Load settings. A missing file gives defaults, with the first-run
    /// welcome due.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut first = Self::default();
                first.general.welcome_done = false;
                return Ok(first);
            }
            Err(source) => {
                return Err(SettingsError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        // Windows editors (Windows PowerShell, older Notepad) start UTF-8
        // files with a byte-order mark, which TOML does not allow; without
        // this a hand-edited file was set aside and every setting lost.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let settings: Settings = toml::from_str(text).map_err(|source| SettingsError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(settings.migrate())
    }

    /// Load settings, falling back to defaults if the file is unreadable. A bad
    /// file is kept as `settings.toml.bad` so nothing the user wrote is lost.
    pub fn load_or_default(path: &Path) -> Self {
        match Self::load(path) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("{e}; using default settings");
                if matches!(e, SettingsError::Parse { .. }) {
                    let _ = fs::rename(path, path.with_extension("toml.bad"));
                }
                Self::default()
            }
        }
    }

    /// Save atomically: write a temp file next to the target, then rename.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        let io_err = |source| SettingsError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(io_err)?;
        }
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(io_err)?;
            f.write_all(text.as_bytes()).map_err(io_err)?;
            f.sync_all().map_err(io_err)?;
        }
        fs::rename(&tmp, path).map_err(io_err)
    }

    fn migrate(mut self) -> Self {
        // No migrations yet: version 1 is the first layout.
        self.schema_version = SCHEMA_VERSION;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_metadata_default_when_absent() {
        let s: Settings = toml::from_str("[ripping]\nparanoia = 2\n").unwrap();
        assert_eq!(s.files.naming_template, DEFAULT_NAMING_TEMPLATE);
        assert_eq!(s.files.multi_disc, MultiDiscLayout::Subfolder);
        assert!(s.files.windows_safe_names);
        assert!(s.metadata.write_genres);
        let s: Settings = toml::from_str(
            "[files]\nnaming_template = \"{album}/{title}\"\nmulti_disc = \"prefix\"\n",
        )
        .unwrap();
        assert_eq!(s.files.naming_template, "{album}/{title}");
        assert_eq!(s.files.multi_disc, MultiDiscLayout::Prefix);
    }

    #[test]
    fn welcome_only_on_a_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(!Settings::load_or_default(&path).general.welcome_done);
        // A file from before the welcome existed: not shown.
        fs::write(&path, "[ripping]\nparanoia = 2\n").unwrap();
        assert!(Settings::load_or_default(&path).general.welcome_done);
        let mut s = Settings::default();
        s.general.welcome_done = false;
        s.save(&path).unwrap();
        assert!(!Settings::load_or_default(&path).general.welcome_done);
    }

    #[test]
    fn locale_regions() {
        assert_eq!(country_from_locale("en_AU.UTF-8").as_deref(), Some("AU"));
        assert_eq!(country_from_locale("de_DE@euro").as_deref(), Some("DE"));
        assert_eq!(country_from_locale("en-gb").as_deref(), Some("GB"));
        assert_eq!(country_from_locale("C.UTF-8"), None);
        assert_eq!(country_from_locale("POSIX"), None);
        let m = Metadata {
            preferred_country: Some("NZ".into()),
            ..Metadata::default()
        };
        assert_eq!(m.country().as_deref(), Some("NZ"));
    }

    #[test]
    fn cover_and_lyrics_sections() {
        let s: Settings = toml::from_str(
            "[cover_art]\nsource_order = \"cover-art-archive-only\"\n[lyrics]\nsave_lrc = false\n",
        )
        .unwrap();
        assert_eq!(
            s.cover_art.source_order,
            CoverSourceOrder::CoverArtArchiveOnly
        );
        assert_eq!(s.cover_art.size, 1200);
        assert!(!s.lyrics.save_lrc);
        assert!(!s.lyrics.embed);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::load(&dir.path().join("nope.toml")).unwrap();
        assert!(!s.general.welcome_done, "a first start shows the welcome");
        s.general.welcome_done = true;
        assert_eq!(s, Settings::default());
        assert_eq!(s.appearance.theme, ThemeMode::System);
        assert_eq!(s.ripping.paranoia, 3);
        assert_eq!(s.ripping.max_retries, 10);
        assert!(s.ripping.eject_when_done);
        assert!(!s.ripping.auto_rip_on_insert);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join(FILE_NAME);
        let mut s = Settings::default();
        s.appearance.theme = ThemeMode::Dark;
        s.general.music_folder = Some(PathBuf::from("/music"));
        s.ripping
            .drive_offsets
            .insert("HL-DT-ST DVDRAM GP65NB60".into(), 6);
        s.advanced.cyanrip_path = Some(PathBuf::from("/usr/bin/cyanrip"));
        s.server.target = Some(sloppy_sync::Target::Sftp(sloppy_sync::SftpTarget {
            host: "tower".into(),
            port: 22,
            user: "root".into(),
            path: "/mnt/user/Media/Music".into(),
            auth: sloppy_sync::SftpAuth::Key {
                file: PathBuf::from("/home/a/.ssh/id_ed25519"),
            },
            host_keys: vec!["ssh-ed25519 AAAA".into()],
        }));
        s.server.bandwidth_limit = Some("4M".into());
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn partial_file_and_unknown_keys_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, "[appearance]\ntheme = \"light\"\n[future]\nx = 1\n").unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.appearance.theme, ThemeMode::Light);
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn broken_file_is_kept_aside_and_defaults_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, "this is = = not toml").unwrap();
        assert!(Settings::load(&path).is_err());
        let s = Settings::load_or_default(&path);
        assert_eq!(s, Settings::default());
        assert!(path.with_extension("toml.bad").exists());
    }

    #[test]
    fn old_data_moves_and_settings_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("roaming"), dir.path().join("local"));
        std::fs::create_dir_all(old.join("thumbs")).unwrap();
        std::fs::write(old.join("thumbs/a.jpg"), "jpg").unwrap();
        std::fs::write(old.join("library.db"), "old db").unwrap();
        std::fs::write(old.join("last-send.json"), "{}").unwrap();
        std::fs::write(old.join(FILE_NAME), "[ripping]\n").unwrap();
        std::fs::write(old.join("library.db-wal"), "old wal").unwrap();
        // Already in the new place: kept; the old ones go beside them.
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("last-send.json"), "new").unwrap();
        std::fs::write(new.join("library.db"), "new db").unwrap();

        let problems = move_data(&old, &new);

        assert!(problems.is_empty(), "{problems:?}");
        assert!(old.join(FILE_NAME).exists());
        let read = |p: &str| std::fs::read_to_string(new.join(p)).unwrap();
        assert!(new.join("thumbs/a.jpg").exists());
        assert_eq!(read("last-send.json"), "new");
        assert_eq!(read("last-send.json.from-roaming"), "{}");
        assert_eq!(read("library.db"), "new db");
        assert_eq!(read("library.db.from-roaming"), "old db");
        // The old database's WAL never sits beside the new database.
        assert!(!new.join("library.db-wal").exists());
        assert_eq!(read("library.db-wal.from-roaming"), "old wal");
        // Only the settings are left, and nothing comes up again.
        let left: Vec<_> = std::fs::read_dir(&old).unwrap().collect();
        assert_eq!(left.len(), 1);
        assert!(move_data(&old, &new).is_empty());
    }

    #[test]
    fn old_data_moves_on_windows_only() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = AppDirs {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        std::fs::create_dir_all(&dirs.config).unwrap();
        std::fs::write(dirs.config.join("notes.txt"), "mine").unwrap();
        assert!(dirs.move_old_data().is_empty());
        assert_eq!(dirs.config.join("notes.txt").exists(), !cfg!(windows));
    }

    /// Saved by Windows PowerShell 5 (`Set-Content -Encoding utf8`), as
    /// happened on the Windows test PC.
    #[test]
    fn file_with_byte_order_mark_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "\u{feff}[ripping]\nparanoia = 2\n").unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.ripping.paranoia, 2);
    }
}
