//! The music folder: moving finished albums in (M2), and the SQLite index,
//! scanner, cover thumbnails, folder watcher and view queries (M4).

pub mod covers;
pub mod cue;
pub mod index;
pub mod mover;
pub mod watch;

pub use index::{
    AlbumRow, AlbumSort, ArtistRow, ArtistSort, Library, LibraryError, ScanProgress, ScanReport,
    SongRow, SongSort,
};
pub use mover::{AlbumMove, MoveError, Moved, PlannedFile, move_album};
pub use watch::{FolderWatch, WatchError, watch_folder};
