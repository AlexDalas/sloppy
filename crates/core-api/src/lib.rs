//! Shared types between the UI and the core.
//!
//! The UI never touches disk, network or audio. It sends [`Command`]s to the core
//! and renders the [`Event`]s that come back.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The app's display name. It may change, so it lives only here.
pub const APP_NAME: &str = "Sloppy CD Organiser";
/// Folder name for settings and data on Windows (`%APPDATA%\<this>`).
pub const APP_DIR_NAME_WINDOWS: &str = "SloppyCDOrganiser";
/// Folder name for settings and data on Linux (`~/.config/<this>`).
pub const APP_DIR_NAME_UNIX: &str = "sloppy-cd-organiser";
/// The Linux desktop ID: the window's Wayland app ID and X11 class, matching
/// the installed `sloppy-cd-organiser.desktop` and icon names (the binary
/// name), so the desktop shows the app's name and icon.
pub const APP_ID: &str = "sloppy-cd-organiser";
/// App version, from Cargo.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Product token in the HTTP User-Agent (`<this>/<version> ( <contact> )`).
pub const USER_AGENT_PRODUCT: &str = "SloppyCDOrganiser";
/// Project URL, the User-Agent's contact part (decided 9 Dec 2026). Never put a
/// personal email address here.
pub const PROJECT_URL: &str = "https://github.com/AlexDalas/sloppy";

/// Where users report problems (the project's GitHub issues).
pub const ISSUES_URL: &str = "https://github.com/AlexDalas/sloppy/issues";

/// The newest release's page, with its downloads.
pub const DOWNLOAD_URL: &str = "https://github.com/AlexDalas/sloppy/releases/latest";

/// GitHub's API for the newest release (its `tag_name` is the version).
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/AlexDalas/sloppy/releases/latest";
/// Value of the `ENCODEDBY` tag written to every file (decided 7 Dec 2026).
pub const ENCODED_BY: &str = "SLCDORG";

/// The User-Agent every HTTP request sends.
pub fn user_agent() -> String {
    format!("{USER_AGENT_PRODUCT}/{APP_VERSION} ( {PROJECT_URL} )")
}

/// Which colour theme the user picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the operating system's light or dark setting.
    #[default]
    System,
    Light,
    Dark,
}

/// Requests from the UI to the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Change and save the theme.
    SetTheme(ThemeMode),

    // Library (answers come back as events of the same name).
    /// Check the music folder for changes now.
    RescanLibrary,
    /// Forget the library list and read the music folder again from
    /// scratch. Music files are not touched.
    RebuildLibrary,
    ListAlbums {
        sort: AlbumSort,
        search: String,
    },
    ListSongs {
        sort: SongSort,
        search: String,
    },
    ListArtists {
        sort: ArtistSort,
        search: String,
    },
    OpenArtist(String),
    OpenAlbum(i64),
    /// Open the album the first of these songs still in the library is in,
    /// else album `album_id` (answer: `Event::AlbumOpened`). Used to follow
    /// an album whose id changed (a new release was chosen) when some of
    /// its songs may be gone.
    OpenAlbumOfSong {
        songs: Vec<i64>,
        album_id: i64,
    },

    // Playback.
    /// Play an album from track `start` (0-based in the album's order).
    PlayAlbum {
        album_id: i64,
        start: usize,
        shuffle: bool,
    },
    /// Play these songs in this order, from `start`.
    PlaySongs {
        song_ids: Vec<i64>,
        start: usize,
    },
    TogglePause,
    /// Pause (nothing happens if not playing).
    Pause,
    /// Carry on after a pause, or start the queue again after it ended.
    Resume,
    /// Stop playing; the queue stays.
    Stop,
    Next,
    Previous,
    /// Jump to a position in the current track (milliseconds).
    Seek(u64),
    /// Jump to where this line of the synced lyrics starts.
    SeekToLyricLine(usize),
    /// 0 to 100.
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    /// Play the queue entry at this position.
    JumpToQueue(usize),

    // CD screen (the answer is always an `Event::Cd`).
    /// Show the CD screen's state now (sent when the screen opens).
    RefreshCd,
    /// Use this drive (`CdView::drives[i].path`) and read its disc again.
    ReadCd {
        drive: Option<String>,
    },
    /// Tick or untick a track for ripping.
    SelectCdTrack {
        track: u32,
        selected: bool,
    },
    RipCd,
    /// Stop the rip. Nothing half-finished reaches the library.
    StopRip,
    /// The release picker's choice (a MusicBrainz release ID).
    ChooseRelease(String),
    /// "None of these" in the picker, or a CD MusicBrainz does not know:
    /// file it under these names.
    UseOwnNames {
        artist: String,
        album: String,
    },
    /// Answer to `CdView::question`.
    Answer(CdAnswer),
    /// Close the summary card.
    DismissCdResult,
    /// Open the tray of the drive shown (refused while it is being ripped).
    EjectCd,
    /// Close the tray of the drive shown (no disc in it).
    CloseTray,
    /// Covers to choose from for the CD shown (answer:
    /// `Event::CdCoverChoices`).
    FindCdCovers,
    /// The same, for words the user typed (Apple Music's search).
    SearchCdCovers(String),
    /// Use this cover for a CD's album when it is filed. `session` is the
    /// one from the `Event::CdCoverChoices` the pick was made from, so a
    /// pick never lands on another disc.
    UseCdCover {
        session: u64,
        cover: CoverPick,
    },
    /// Look up the albums waiting for their info again now.
    RetryWaiting,
    /// Show a waiting album on the CD screen to choose its release or name it.
    OpenWaiting(String),
    /// Delete a waiting album's ripped files (asked first on the screen):
    /// for a rip that cannot be filed, say one with a damaged track.
    RemoveWaiting(String),
    /// Yes to `CdView::join_offer`: retag the album already in the music
    /// folder as the other disc of this set and move it into the set's
    /// folder.
    JoinCdSet {
        album_id: i64,
        release_id: String,
    },
    /// No to `CdView::join_offer` (for this disc).
    SkipCdJoin,

    // Album view: fixing songs and albums (files are changed in place; the
    // library notices and updates).
    /// Look up lyrics for one song now.
    /// List LRCLIB's lyrics for a song (answer: `Event::LyricsChoices`).
    FindLyrics(i64),
    /// List LRCLIB's lyrics for words the user typed, for this song (answer:
    /// `Event::LyricsChoices`, also when nothing was found).
    SearchLyrics {
        song_id: i64,
        query: String,
    },
    /// Download the best-fitting lyrics for these songs (the album view's
    /// download buttons), as a rip would. The answer is an `Event::Notice`.
    DownloadLyrics(Vec<i64>),
    /// Save one of the listed lyrics (LRCLIB record id) to the song.
    UseLyrics {
        song_id: i64,
        lyrics_id: i64,
    },
    EditSong {
        song_id: i64,
        title: String,
        artist: String,
        genre: String,
    },
    EditAlbum {
        album_id: i64,
        title: String,
        artist: String,
        year: Option<i32>,
        genre: String,
    },
    /// List the MusicBrainz releases for an album's CD (answer:
    /// `Event::AlbumReleases`).
    AlbumReleases(i64),
    /// Retag the album from this MusicBrainz release.
    UseAlbumRelease {
        album_id: i64,
        release_id: String,
    },
    /// Covers to choose from for an album (answer: `Event::CoverChoices`).
    FindCovers(i64),
    /// Covers for words the user typed (Apple Music's search; answer:
    /// `Event::CoverChoices`, also when nothing was found).
    SearchCovers {
        album_id: i64,
        query: String,
    },
    /// Make this the album's cover (saved and embedded per the settings).
    UseCover {
        album_id: i64,
        cover: CoverPick,
    },

    // "Send to server" (the answer is always an `Event::Send`).
    /// Show the send screen's state now (sent when the screen opens).
    RefreshSend,
    /// Check that this server can be reached, logged in to and written to,
    /// then save it. A password (SMB, or SFTP by password) goes to the
    /// OS keychain; `None` keeps the saved one.
    SaveServer {
        server: ServerForm,
        password: Option<Password>,
    },
    /// Forget the server and its saved password.
    ForgetServer,
    /// Work out what a send would copy (nothing is copied).
    PreviewSend,
    /// Make the server the same as the music folder. What it replaces or
    /// removes there goes into the server's trash. Ignored while
    /// `SendView::newer_on_server` is set (see `SendAnyway`).
    StartSend,
    /// Send although another computer sent changes since this one last
    /// downloaded (they are replaced; the old files go into the trash).
    SendAnyway,
    /// Empty the trash on the server and in the music folder.
    EmptyTrash,
    /// Stop the copy (what was sent stays; the next send carries on).
    StopSend,
    /// Work out what the server has that the music folder lacks (answer:
    /// `SendView::fetch_offer`, to be confirmed).
    PreviewFetch,
    /// Yes to `SendView::fetch_offer`: make the music folder the same as
    /// the server. What it replaces or removes here goes into the music
    /// folder's trash.
    StartFetch,
    /// Back from bringing music to sending: drops the offer or stops the
    /// search on the server (not a copy under way), then compares again.
    DismissFetch,

    /// One change from the settings screen (answer: `Event::Settings`).
    SetSetting(Setting),

    /// Stop all work and exit the core loop.
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlbumSort {
    #[default]
    Artist,
    Title,
    Year,
    RecentlyAdded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtistSort {
    #[default]
    Name,
    MostAlbums,
    MostSongs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SongSort {
    #[default]
    Artist,
    Title,
    Album,
    Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
    /// The last track could not be played (a `Problem` says why).
    Error,
}

/// One album in a grid or list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumSummary {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    pub genre: String,
    pub track_count: u32,
    pub duration_ms: u64,
    /// Small cover image made by the core in the app's data folder.
    pub thumb: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongSummary {
    pub id: i64,
    pub album_id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub duration_ms: u64,
    pub has_lyrics: bool,
    pub genre: String,
    /// The file's size in bytes.
    pub size_bytes: u64,
    /// Hz (0 if unknown).
    pub sample_rate: u32,
    /// Bits per sample (0 if unknown).
    pub bits: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistSummary {
    pub name: String,
    pub album_count: u32,
    pub track_count: u32,
}

/// What the player is doing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NowPlaying {
    pub state: PlaybackState,
    pub song: Option<SongSummary>,
    /// Small cover of the playing album.
    pub thumb: Option<PathBuf>,
    /// Position in the queue (0-based) and its length.
    pub queue_index: Option<usize>,
    pub queue_len: usize,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// 0 to 100.
    pub volume: u8,
}

/// Notifications from the core to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The theme in effect changed.
    ThemeChanged(ThemeMode),

    /// Reading the music folder: `done` of `total` changed files read.
    LibraryScanning {
        done: usize,
        total: usize,
    },
    /// The music folder changed: everything shown from the old one goes
    /// (lists, the artist and album open, their covers). A scan follows.
    LibraryCleared,
    /// The library is up to date. Lists on screen should be asked for again.
    LibraryReady {
        albums: usize,
        tracks: usize,
    },
    Albums(Vec<AlbumSummary>),
    Songs(Vec<SongSummary>),
    Artists(Vec<ArtistSummary>),
    ArtistAlbums {
        artist: String,
        albums: Vec<AlbumSummary>,
    },
    AlbumOpened {
        album: AlbumSummary,
        songs: Vec<SongSummary>,
    },

    /// The CD screen's whole state, sent on every change (progress at most a
    /// few times a second).
    Cd(Box<CdView>),

    NowPlaying(NowPlaying),
    /// A large copy of the playing album's cover for the Now Playing
    /// screen, made after the song starts. `thumb` is the `NowPlaying`
    /// thumbnail it belongs to (it may have changed meanwhile).
    LargeCover {
        thumb: PathBuf,
        cover: PathBuf,
    },
    /// Sent about 20 times a second while a track is loaded.
    Position {
        position_ms: u64,
        duration_ms: u64,
    },
    /// Lyrics of the playing song: `synced` lines highlight one by one.
    /// Empty `lines` means there are none.
    Lyrics {
        lines: Vec<String>,
        synced: bool,
    },
    /// The synced line being sung now (`None` before the first line).
    LyricLine(Option<usize>),

    /// Releases that fit an album's CD, for "Change MusicBrainz release".
    /// LRCLIB's lyrics for a song, best fit first.
    LyricsChoices {
        song_id: i64,
        title: String,
        choices: Vec<LyricsChoice>,
    },
    AlbumReleases {
        album_id: i64,
        choices: Vec<ReleaseChoice>,
        chosen: Option<String>,
    },
    /// Covers on offer for an album, best first.
    CoverChoices {
        album_id: i64,
        title: String,
        choices: Vec<CoverChoice>,
    },
    /// Covers on offer for the CD shown, best first. A pick is sent back
    /// with `session`.
    CdCoverChoices {
        session: u64,
        title: String,
        choices: Vec<CoverChoice>,
    },
    /// What the album-view fixes are doing ("Looking up releases..."), or
    /// `None` when done. A spinner shows meanwhile.
    Working(Option<String>),
    /// The send screen's whole state, sent on every change (progress about
    /// once a second).
    Send(Box<SendView>),
    /// What the settings screen shows (sent at start and after changes).
    Settings(Box<SettingsView>),
    /// Plain words about something that finished ("Lyrics added to Helena").
    Notice(String),
    /// A newer version is on GitHub ("0.2.0").
    UpdateAvailable(String),

    /// Something went wrong. `message` is plain words for the user; `action` is
    /// the one thing they can do about it.
    Problem {
        message: String,
        action: Action,
    },
}

/// The single next step offered alongside a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    TryAgain,
    OpenSettings,
    CopyDiagnostics,
    /// Open the newest release's page in the browser.
    OpenDownloadPage,
    /// Open the folder with the app's log files.
    OpenLogFolder,
}

/// What the CD screen shows. Replaces the previous one as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CdView {
    pub drives: Vec<CdDrive>,
    /// Path of the drive shown (`None`: no drive).
    pub drive: Option<String>,
    pub stage: CdStage,
    /// One line in plain words about what is happening.
    pub status: String,
    pub album: Option<CdAlbum>,
    pub tracks: Vec<CdTrack>,
    /// Other releases that fit the CD, best first ("Change release").
    pub choices: Vec<ReleaseChoice>,
    /// The release in use (picked as the best fit, or by the user).
    pub chosen_release: Option<String>,
    /// Ask for artist and album names (no match, or "None of these").
    pub ask_names: bool,
    pub question: Option<CdQuestion>,
    /// The summary card after a rip ("12 tracks ripped, 12 verified, ...").
    pub summary: Option<String>,
    /// Something went wrong; shown with a "Try again" button.
    pub problem: Option<String>,
    /// Something is being read or looked up online (a spinner shows).
    pub looking_up: bool,
    /// Rips that are kept until their album info can be looked up.
    pub waiting: Vec<WaitingAlbum>,
    /// Another disc of this CD's set is already in the music folder as a
    /// different album: offer to move it into this one.
    pub join_offer: Option<JoinOffer>,
    /// Before and while ripping: this album, some of its songs, or this
    /// very CD is already in the music folder.
    pub already: Option<AlreadyInMusic>,
    /// A red card above the album, in plain words with what the user can
    /// do: the rip has not moved for a few minutes (a scratched or dirty
    /// disc), or the drive disconnected during a rip.
    pub warning: Option<String>,
}

/// A warning before ripping: the album is (partly) in the music folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlreadyInMusic {
    /// In plain words, with what happens if it is ripped anyway.
    pub text: String,
    /// The album in Music, to open (`None`: not in the library index).
    pub album_id: Option<i64>,
}

impl CdView {
    pub fn can_rip(&self) -> bool {
        self.stage == CdStage::Ready && self.tracks.iter().any(|t| t.selected)
    }
}

/// One change from the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    MusicFolder(PathBuf),
    /// Look for a newer version when the app starts.
    CheckForUpdates(bool),
    EjectWhenDone(bool),
    /// Fast read first, careful re-read where AccurateRip disagrees.
    FastFirst(bool),
    /// Careful reads: cyanrip paranoia 0 to 3.
    Paranoia(u8),
    /// Start ripping as soon as a CD is read.
    RipOnInsert(bool),
    /// Email for GnuDB lookups; empty switches GnuDB off.
    GnudbContact(String),
    /// Two-letter country to prefer among releases; empty: the computer's.
    PreferredCountry(String),
    /// A naming pattern (`SettingsView::naming_presets`).
    NamingPattern(String),
    /// Multi-disc albums: `Disc 2/` folders (true) or `2-01` names (false).
    DiscFolders(bool),
    WindowsSafeNames(bool),
    WriteGenres(bool),
    /// `{year}` in folder names is the album's first release year.
    OriginalYear(bool),
    CoverSource(CoverSource),
    /// Edge length in pixels.
    CoverSize(u32),
    CoverFile(bool),
    CoverEmbed(bool),
    LyricsWhenRipping(bool),
    LyricsFile(bool),
    LyricsEmbed(bool),
    /// The sidebar shows only its icons (remembered between runs).
    SidebarFolded(bool),
    /// cyanrip `-r`: how often an unreadable spot is read again
    /// (one of [`RETRY_CHOICES`]).
    MaxRetries(u32),
    /// Use synced lyrics when both kinds are found.
    PreferSynced(bool),
    /// rclone `--bwlimit` (one of [`SPEED_LIMITS`]); `None`: no limit.
    BandwidthLimit(Option<String>),
    /// Use this cyanrip instead of the included one; `None`: the included
    /// one. Takes effect when the app starts again.
    CyanripPath(Option<PathBuf>),
    /// The same for rclone.
    RclonePath(Option<PathBuf>),
    /// Write more detail to the log (from the next start).
    DetailedLog(bool),
    /// The first-run welcome was gone through (or skipped).
    WelcomeDone,
    /// Text size in percent (one of [`TEXT_SIZES`]).
    TextSize(u16),
}

/// Text sizes offered: (label, percent of the normal size).
pub const TEXT_SIZES: [(&str, u16); 4] = [
    ("Normal", 100),
    ("Large", 115),
    ("Larger", 130),
    ("Largest", 150),
];

/// "Try again" choices for unreadable spots (cyanrip `-r`).
pub const RETRY_CHOICES: [u32; 4] = [3, 10, 20, 50];

/// Speed limits offered for sending: (label, rclone `--bwlimit`).
pub const SPEED_LIMITS: [(&str, &str); 5] = [
    ("1 MB/s", "1M"),
    ("2 MB/s", "2M"),
    ("5 MB/s", "5M"),
    ("10 MB/s", "10M"),
    ("25 MB/s", "25M"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoverSource {
    #[default]
    AppleFirst,
    CoverArtArchiveFirst,
    CoverArtArchiveOnly,
}

/// Cover sizes offered (pixels).
pub const COVER_SIZES: [u32; 3] = [600, 1200, 3000];

/// What the settings screen shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsView {
    pub music_folder: String,
    pub sidebar_folded: bool,
    pub check_for_updates: bool,
    pub eject_when_done: bool,
    pub fast_first: bool,
    /// 0 to 3.
    pub paranoia: u8,
    pub rip_on_insert: bool,
    pub gnudb_contact: String,
    pub preferred_country: String,
    /// The computer's region ("AU"), used when no country is set.
    pub computer_country: String,
    pub naming_pattern: String,
    /// (label, pattern).
    pub naming_presets: Vec<(String, String)>,
    pub disc_folders: bool,
    pub windows_safe_names: bool,
    pub write_genres: bool,
    pub original_year: bool,
    pub cover_source: CoverSource,
    pub cover_size: u32,
    pub cover_file: bool,
    pub cover_embed: bool,
    pub lyrics_when_ripping: bool,
    pub lyrics_file: bool,
    pub lyrics_embed: bool,
    pub prefer_synced: bool,
    pub max_retries: u32,
    /// rclone `--bwlimit` value; empty: no limit.
    pub bandwidth_limit: String,
    /// Chosen tool paths; empty: the included copy.
    pub cyanrip_path: String,
    pub rclone_path: String,
    pub detailed_log: bool,
    /// The very first start: the welcome is shown.
    pub show_welcome: bool,
    /// Percent of the normal text size.
    pub text_size: u16,
}

/// A password typed by the user. Never shown in logs or debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(pub String);

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(…)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServerKind {
    /// A Windows or Unraid share.
    #[default]
    Smb,
    Sftp,
    /// A folder on this computer or a mapped drive.
    Folder,
}

/// The server set-up form.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerForm {
    pub kind: ServerKind,
    /// Name or address (`192.168.1.20`, `tower`).
    pub host: String,
    /// 0: the usual port (445 for SMB, 22 for SFTP).
    pub port: u16,
    pub user: String,
    /// SMB: the share name (`Media`).
    pub share: String,
    /// SMB: a folder inside the share; SFTP: the full folder path on the
    /// server; Folder: the folder.
    pub path: String,
    /// SFTP: log in with this private key file; empty: with a password.
    pub key_file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendStage {
    /// No server set up yet: the set-up form shows.
    #[default]
    NotSetUp,
    /// Checking a server before saving it.
    Testing,
    /// Set up; nothing worked out yet.
    Ready,
    /// Working out what would be sent.
    Previewing,
    /// `SendView::preview` says what a send copies.
    Previewed,
    Sending,
    /// Bringing music from the server into the music folder.
    Fetching,
    /// The last send finished (`SendView::status` says how).
    Sent,
    /// The last step failed (`SendView::status` says why, plainly).
    Failed,
}

/// What a send would copy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SendPreview {
    pub new_albums: usize,
    /// Albums with changed or new files that are already on the server.
    pub changed_albums: usize,
    pub files: usize,
    pub bytes: u64,
    /// Albums already on the server as they are here.
    pub same_albums: usize,
    /// Of `files`, those replacing a different file there.
    pub replaced_files: usize,
    /// Files only where the copy goes: moved into the trash there.
    pub removed_files: usize,
    /// Album folders those are in.
    pub removed_albums: Vec<String>,
}

/// The trash folders, where copies put what they replace or remove.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrashView {
    pub server_bytes: u64,
    /// In the music folder.
    pub local_bytes: u64,
    /// Files the copy just finished moved into a trash.
    pub moved_now: usize,
}

/// A send in progress.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SendProgress {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: u64,
    pub total_files: u64,
    /// "12.4 MB/s"; empty at first.
    pub speed: String,
    /// "About 4 minutes left"; empty when unknown.
    pub left: String,
    /// The files being copied now (paths in the music folder).
    pub current: Vec<String>,
}

/// A finished send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LastSent {
    /// Seconds since 1970 (UTC).
    pub at_unix: u64,
    pub files: u64,
    pub bytes: u64,
    /// Every file arrived (false: stopped, or some files failed).
    pub complete: bool,
}

/// Where an album in the send screen's list is up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendAlbumState {
    /// To be copied (waiting, while a copy runs).
    #[default]
    ToCopy,
    /// Some of its files are being copied now.
    Copying,
    /// Every file arrived.
    Copied,
    /// Some files could not be copied (`SendAlbum::failed_files`).
    Failed,
    /// The copy was stopped before this album was done.
    Stopped,
}

/// An album a send (or bringing music from the server) copies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SendAlbum {
    /// The album's folder in the music folder: `Artist/Album (2004)`.
    pub folder: String,
    /// Files to copy, and their size.
    pub files: usize,
    pub bytes: u64,
    /// Part of it is already at the other end: sending, the album is on the
    /// server with files changed or added here; bringing, some of its songs
    /// are already on this computer.
    pub partly_there: bool,
    pub state: SendAlbumState,
    /// Files copied so far.
    pub done_files: usize,
    /// Bytes copied so far (with files part-way through).
    pub done_bytes: u64,
    pub failed_files: usize,
}

/// What the send screen shows. Replaces the previous one as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SendView {
    pub stage: SendStage,
    /// The saved server (filled into the form when changing it).
    pub server: Option<ServerForm>,
    /// Where music goes, in words: `music@192.168.1.20 › Media/Music`.
    pub server_text: String,
    /// A password is saved in the keychain for the server.
    pub has_password: bool,
    /// The form's starting point for a new SFTP server (the usual key).
    pub default_key_file: String,
    /// What is happening, as a short headline ("20 albums to send").
    pub status: String,
    /// One line under the headline, in plain words (empty: none).
    pub detail: String,
    /// Good news to show until the next step ("Connected to ...").
    pub notice: String,
    /// The screen is about bringing music from the server to this computer
    /// (looking, the offer, copying, done), not about sending.
    pub bringing: bool,
    /// The albums the comparison found to copy, by folder, and where each
    /// is up to while copying.
    pub albums: Vec<SendAlbum>,
    pub preview: Option<SendPreview>,
    pub progress: Option<SendProgress>,
    /// The last send that copied something.
    pub last_sent: Option<LastSent>,
    /// Why the set-up form's server was not saved, in plain words.
    pub setup_problem: String,
    /// "Bring music from the server" found nothing to bring: the screen
    /// offers to look on the server again rather than to compare for a send.
    pub nothing_to_fetch: bool,
    /// Something to know before sending, in plain words (empty: none).
    pub warning: String,
    /// What the server has that the music folder lacks, waiting for a yes
    /// (`Command::StartFetch`) or no (`Command::DismissFetch`).
    pub fetch_offer: Option<SendPreview>,
    /// Files that could not be sent, in plain words.
    pub problems: Vec<String>,
    /// Another computer sent music after this one last downloaded or sent:
    /// who and when, in plain words (empty: not so). Sending now would
    /// replace those changes, so the screen offers to download first.
    pub newer_on_server: String,
    /// What the copy on offer would move into a trash, in plain words
    /// (empty: nothing).
    pub removing: String,
    /// The trash folders (`None`: both empty).
    pub trash: Option<TrashView>,
}

/// The cover the user picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverPick {
    /// `CoverChoice::id` from the last `Event::CoverChoices`.
    Listed(u32),
    /// A picture of the user's own (JPEG, PNG or WebP).
    File(PathBuf),
}

/// A cover offered in the cover picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverChoice {
    pub id: u32,
    /// "Apple Music" or "Cover Art Archive".
    pub source: String,
    /// "Out of Time (Remastered) · R.E.M. · 11 songs", "Front".
    pub label: String,
    /// Small picture, downloaded into the cache.
    pub thumb: PathBuf,
    /// What the automatic lookup would take.
    pub best: bool,
}

/// One LRCLIB record offered for a song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricsChoice {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub synced: bool,
    pub instrumental: bool,
    /// Its length is within 2 s of the song's (and lines end in time).
    pub fits: bool,
    /// The first lines, without times.
    pub preview: String,
    /// All the words, without times, verses apart (to read before using).
    pub words: String,
    /// The one the song has now.
    pub in_use: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CdDrive {
    pub path: String,
    /// "HL-DT-ST BD-RE BP60NB10", or the path.
    pub name: String,
    /// What is in it: the album's name, "Empty", "Looking up the album...", "Unknown Album".
    pub album: String,
    /// Short state: "Ripping 40%", "Ready", "Done", "Needs you".
    pub state: String,
    /// Waiting for an answer (possible errors, names, already in library).
    pub needs_you: bool,
    /// How far the rip is, 0 to 100 (`None`: not ripping).
    pub progress: Option<u8>,
    /// The drive was unplugged, but its album is still being finished
    /// (or its result not yet seen): listed until then.
    pub unplugged: bool,
    /// Reading the disc into files, or finishing them (quitting now loses
    /// the rip).
    pub busy: bool,
    /// No disc, and the tray is open (asked of the drive on Linux; on
    /// Windows known only when the app opened it).
    pub tray_open: bool,
    /// The tray just closed and the drive is still finding out whether a
    /// CD is in it ("Checking the drive").
    pub checking: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CdStage {
    #[default]
    NoDrive,
    NoDisc,
    /// Reading the disc's layout.
    Reading,
    /// Ready to rip (the album may still be being looked up).
    Ready,
    /// Measuring the drive's read offset (first use of an unknown drive).
    Measuring,
    Ripping,
    /// Ripped; waiting for an answer to `question`.
    Asking,
    /// Tagging, covers, lyrics and moving into the library.
    Finishing,
    /// The summary card is shown.
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CdAlbum {
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    /// Small cover, once found.
    pub thumb: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdTrack {
    pub number: u32,
    pub title: String,
    /// The track's artist (may differ from the album artist).
    pub artist: String,
    pub duration_ms: u64,
    pub selected: bool,
    pub state: TrackState,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TrackState {
    #[default]
    Idle,
    Queued,
    /// 0 to 100.
    Ripping(f32),
    Verified,
    /// Not confirmed by AccurateRip at this drive's offset, but by enough
    /// rips of another pressing in AccurateRip or in the CUETools database.
    VerifiedElsewhere,
    /// Ripped, but AccurateRip has nothing to compare with.
    NotInDatabase,
    PossibleErrors,
    /// AccurateRip disagrees, but a careful second read gave exactly the
    /// same audio: most likely a pressing AccurateRip does not have.
    SameTwice,
    /// Ripped; no check result (AccurateRip unreachable or off).
    Ripped,
    Failed,
}

// `Ripping(f32)` holds no NaN (progress is parsed from 0 to 100).
impl Eq for TrackState {}

/// A release in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseChoice {
    pub release_id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    pub country: Option<String>,
    pub label: Option<String>,
    pub formats: String,
    pub track_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdQuestion {
    /// AccurateRip disagrees on these tracks.
    PossibleErrors {
        tracks: Vec<u32>,
        /// Those of `tracks` that read the same twice (asked about because
        /// other tracks of the CD did match).
        same_twice: Vec<u32>,
    },
    /// The album is in the library already (`folder` relative to the music
    /// folder).
    AlreadyInLibrary { folder: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdAnswer {
    /// Possible errors: keep the tracks as they are.
    KeepAnyway,
    /// Possible errors: read those tracks again.
    RipAgain,
    /// Already in the library: put this rip in place of the old files.
    Replace,
    /// Already in the library: throw this rip away.
    Skip,
}

/// An album in the music folder that is another disc of the CD's set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOffer {
    /// The album in the library.
    pub album_id: i64,
    /// Its name now (e.g. the single-CD release it was filed as).
    pub album: String,
    /// Which disc of the set it is.
    pub disc: u32,
    /// The set's release, to retag it with.
    pub release_id: String,
}

/// A rip kept until its album info can be looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingAlbum {
    /// Folder name inside the staging area (stable ID).
    pub id: String,
    pub tracks: usize,
    /// When it was ripped, for display.
    pub ripped: String,
    pub status: String,
    /// It cannot be filed on its own: the user has to choose or name it.
    pub needs_you: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_on_the_project_page() {
        assert_eq!(ISSUES_URL, format!("{PROJECT_URL}/issues"));
        assert_eq!(DOWNLOAD_URL, format!("{PROJECT_URL}/releases/latest"));
        let repo = PROJECT_URL.trim_start_matches("https://github.com/");
        assert_eq!(
            LATEST_RELEASE_API,
            format!("https://api.github.com/repos/{repo}/releases/latest")
        );
    }
}
