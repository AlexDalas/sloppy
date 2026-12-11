//! MusicBrainz client, release matching and Picard-compatible tag mapping.

pub mod fallback;
pub mod mb;
pub mod naming;
pub mod picard;
pub mod score;

pub use mb::{MusicBrainz, Release};
pub use naming::{MultiDisc, NamingOptions, Template};
pub use picard::{TagOptions, Tags, TrackTags, album_tags};
pub use score::{Choice, DiscFacts, Preferences, Scored, choose};
