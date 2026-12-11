//! Pipeline options from the user's settings (shared by the app and the CLI).

use sloppy_art::{ArtOptions, SourceOrder};
use sloppy_meta::naming::{MultiDisc, NamingOptions};
use sloppy_meta::picard::TagOptions;
use sloppy_meta::score::Preferences;
use sloppy_settings::{CoverSourceOrder, MultiDiscLayout, Settings};

use std::path::{Path, PathBuf};

use sloppy_core_api::{
    COVER_SIZES, CoverSource, RETRY_CHOICES, SPEED_LIMITS, Setting, SettingsView, TEXT_SIZES,
};

use crate::pipeline::{ExtrasOptions, FinishOptions};

pub fn preferences(settings: &Settings) -> Preferences {
    Preferences {
        country: settings.metadata.country(),
        prefer_releases: Vec::new(),
    }
}

pub fn tags(settings: &Settings) -> TagOptions {
    TagOptions {
        genres: settings.metadata.write_genres,
        ..TagOptions::default()
    }
}

pub fn naming(settings: &Settings) -> NamingOptions {
    NamingOptions {
        template: settings.files.naming_template.clone(),
        multi_disc: match settings.files.multi_disc {
            MultiDiscLayout::Subfolder => MultiDisc::Subfolder,
            MultiDiscLayout::Prefix => MultiDisc::Prefix,
        },
        prefer_original_year: settings.metadata.prefer_original_year,
        // On Windows itself the setting cannot be off: a `:` or `?` in a
        // title would make the file impossible to write.
        windows_safe: settings.files.windows_safe_names || cfg!(windows),
    }
}

pub fn extras(settings: &Settings) -> ExtrasOptions {
    ExtrasOptions {
        cover: true,
        art: ArtOptions {
            order: match settings.cover_art.source_order {
                CoverSourceOrder::AppleFirst => SourceOrder::AppleFirst,
                CoverSourceOrder::CoverArtArchiveFirst => SourceOrder::CoverArtArchiveFirst,
                CoverSourceOrder::CoverArtArchiveOnly => SourceOrder::CoverArtArchiveOnly,
            },
            size: settings.cover_art.size,
            country: settings.metadata.country().unwrap_or_else(|| "US".into()),
            ..ArtOptions::default()
        },
        lyrics: settings.lyrics.fetch_when_ripping,
    }
}

pub fn finish(settings: &Settings) -> FinishOptions {
    FinishOptions {
        encoded_by: sloppy_core_api::ENCODED_BY.into(),
        embed_cover: settings.cover_art.embed,
        save_cover_file: settings.cover_art.save_file,
        embed_lyrics: settings.lyrics.embed,
        save_lrc: settings.lyrics.save_lrc,
        prefer_synced: settings.lyrics.prefer_synced,
    }
}

/// Apply one change from the settings screen. Invalid values are refused
/// with a plain-words reason and change nothing.
pub fn apply(settings: &mut Settings, change: &Setting) -> Result<(), String> {
    match change {
        Setting::MusicFolder(p) => {
            if !p.is_dir() {
                return Err(format!(
                    "{} is not a folder that can be opened.",
                    p.display()
                ));
            }
            settings.general.music_folder = Some(p.clone());
        }
        Setting::CheckForUpdates(on) => settings.general.check_for_updates = *on,
        Setting::EjectWhenDone(on) => settings.ripping.eject_when_done = *on,
        Setting::SidebarFolded(on) => settings.appearance.sidebar_folded = *on,
        Setting::FastFirst(on) => settings.ripping.fast_first = *on,
        Setting::Paranoia(level) => {
            if *level > sloppy_rip::MAX_PARANOIA {
                return Err("Paranoia goes from 0 to 3.".into());
            }
            settings.ripping.paranoia = *level;
        }
        Setting::RipOnInsert(on) => settings.ripping.auto_rip_on_insert = *on,
        Setting::GnudbContact(c) => {
            let c = c.trim();
            if !c.is_empty() && !(c.contains('@') && c.contains('.')) {
                return Err("GnuDB needs a whole email address, like name@example.com.".into());
            }
            settings.metadata.gnudb_contact = (!c.is_empty()).then(|| c.to_string());
        }
        Setting::PreferredCountry(c) => {
            let c = c.trim().to_ascii_uppercase();
            if !c.is_empty() && !(c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic())) {
                return Err("Type the country as two letters, like AU, GR or US.".into());
            }
            settings.metadata.preferred_country = (!c.is_empty()).then_some(c);
        }
        Setting::NamingPattern(p) => {
            sloppy_meta::naming::Template::parse(p)
                .map_err(|e| format!("That naming pattern does not work: {e}."))?;
            settings.files.naming_template = p.clone();
        }
        Setting::DiscFolders(on) => {
            settings.files.multi_disc = if *on {
                MultiDiscLayout::Subfolder
            } else {
                MultiDiscLayout::Prefix
            };
        }
        Setting::WindowsSafeNames(on) => settings.files.windows_safe_names = *on,
        Setting::WriteGenres(on) => settings.metadata.write_genres = *on,
        Setting::OriginalYear(on) => settings.metadata.prefer_original_year = *on,
        Setting::CoverSource(c) => {
            settings.cover_art.source_order = match c {
                CoverSource::AppleFirst => CoverSourceOrder::AppleFirst,
                CoverSource::CoverArtArchiveFirst => CoverSourceOrder::CoverArtArchiveFirst,
                CoverSource::CoverArtArchiveOnly => CoverSourceOrder::CoverArtArchiveOnly,
            };
        }
        Setting::CoverSize(px) => {
            if !COVER_SIZES.contains(px) {
                return Err("That cover size is not offered.".into());
            }
            settings.cover_art.size = *px;
        }
        Setting::CoverFile(on) => settings.cover_art.save_file = *on,
        Setting::CoverEmbed(on) => settings.cover_art.embed = *on,
        Setting::LyricsWhenRipping(on) => settings.lyrics.fetch_when_ripping = *on,
        Setting::LyricsFile(on) => settings.lyrics.save_lrc = *on,
        Setting::LyricsEmbed(on) => settings.lyrics.embed = *on,
        Setting::MaxRetries(n) => {
            if !RETRY_CHOICES.contains(n) {
                return Err("That number of tries is not offered.".into());
            }
            settings.ripping.max_retries = *n;
        }
        Setting::PreferSynced(on) => settings.lyrics.prefer_synced = *on,
        Setting::BandwidthLimit(limit) => {
            if let Some(l) = limit
                && !SPEED_LIMITS.iter().any(|(_, v)| v == l)
                && !is_speed(l)
            {
                return Err("Type the speed limit as a number of MB/s, like 3 or 0.5.".into());
            }
            settings.server.bandwidth_limit = limit.clone();
        }
        Setting::CyanripPath(p) => {
            settings.advanced.cyanrip_path = tool_path(p.as_deref(), "cyanrip")?;
        }
        Setting::RclonePath(p) => {
            settings.advanced.rclone_path = tool_path(p.as_deref(), "rclone")?;
        }
        Setting::DetailedLog(on) => settings.advanced.detailed_log = *on,
        Setting::WelcomeDone => settings.general.welcome_done = true,
        Setting::TextSize(pct) => {
            if !TEXT_SIZES.iter().any(|(_, p)| p == pct) {
                return Err("That text size is not offered.".into());
            }
            settings.appearance.text_size = *pct;
        }
    }
    Ok(())
}

/// rclone `--bwlimit` for one speed: a positive number and K, M or G.
fn is_speed(limit: &str) -> bool {
    let Some(number) = limit.strip_suffix(['K', 'M', 'G']) else {
        return false;
    };
    number
        .parse::<f64>()
        .is_ok_and(|n| n.is_finite() && n > 0.0)
}

/// A program chosen in place of an included tool must be a file.
fn tool_path(path: Option<&Path>, name: &str) -> Result<Option<PathBuf>, String> {
    match path {
        Some(p) if !p.is_file() => Err(format!(
            "{} is not a program that can be used as {name}.",
            p.display()
        )),
        p => Ok(p.map(Path::to_path_buf)),
    }
}

/// What the settings screen shows.
pub fn view(settings: &Settings) -> SettingsView {
    SettingsView {
        music_folder: settings
            .general
            .music_folder()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        sidebar_folded: settings.appearance.sidebar_folded,
        check_for_updates: settings.general.check_for_updates,
        eject_when_done: settings.ripping.eject_when_done,
        fast_first: settings.ripping.fast_first,
        paranoia: settings.ripping.paranoia,
        rip_on_insert: settings.ripping.auto_rip_on_insert,
        gnudb_contact: settings.metadata.gnudb_contact.clone().unwrap_or_default(),
        preferred_country: settings
            .metadata
            .preferred_country
            .clone()
            .unwrap_or_default(),
        computer_country: sloppy_settings::locale_country().unwrap_or_default(),
        naming_pattern: settings.files.naming_template.clone(),
        naming_presets: sloppy_meta::naming::PRESETS
            .iter()
            .map(|(l, p)| ((*l).to_string(), (*p).to_string()))
            .collect(),
        disc_folders: settings.files.multi_disc == MultiDiscLayout::Subfolder,
        windows_safe_names: settings.files.windows_safe_names,
        write_genres: settings.metadata.write_genres,
        original_year: settings.metadata.prefer_original_year,
        cover_source: match settings.cover_art.source_order {
            CoverSourceOrder::AppleFirst => CoverSource::AppleFirst,
            CoverSourceOrder::CoverArtArchiveFirst => CoverSource::CoverArtArchiveFirst,
            CoverSourceOrder::CoverArtArchiveOnly => CoverSource::CoverArtArchiveOnly,
        },
        cover_size: settings.cover_art.size,
        cover_file: settings.cover_art.save_file,
        cover_embed: settings.cover_art.embed,
        lyrics_when_ripping: settings.lyrics.fetch_when_ripping,
        lyrics_file: settings.lyrics.save_lrc,
        lyrics_embed: settings.lyrics.embed,
        prefer_synced: settings.lyrics.prefer_synced,
        max_retries: settings.ripping.max_retries,
        bandwidth_limit: settings.server.bandwidth_limit.clone().unwrap_or_default(),
        cyanrip_path: path_text(settings.advanced.cyanrip_path.as_deref()),
        rclone_path: path_text(settings.advanced.rclone_path.as_deref()),
        detailed_log: settings.advanced.detailed_log,
        show_welcome: !settings.general.welcome_done,
        text_size: settings.appearance.text_size,
    }
}

fn path_text(p: Option<&Path>) -> String {
    p.map(|p| p.display().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_settings_are_checked_and_shown() {
        let mut s = Settings::default();
        s.general.welcome_done = false;
        assert!(view(&s).show_welcome);
        apply(&mut s, &Setting::WelcomeDone).unwrap();
        assert!(!view(&s).show_welcome);

        apply(&mut s, &Setting::MaxRetries(20)).unwrap();
        assert!(apply(&mut s, &Setting::MaxRetries(1000)).is_err());
        assert_eq!(view(&s).max_retries, 20);

        apply(&mut s, &Setting::BandwidthLimit(Some("5M".into()))).unwrap();
        assert!(apply(&mut s, &Setting::BandwidthLimit(Some("lots".into()))).is_err());
        assert!(apply(&mut s, &Setting::BandwidthLimit(Some("0M".into()))).is_err());
        assert!(apply(&mut s, &Setting::BandwidthLimit(Some("3.5".into()))).is_err());
        apply(&mut s, &Setting::BandwidthLimit(Some("750K".into()))).unwrap();
        apply(&mut s, &Setting::BandwidthLimit(Some("3.5M".into()))).unwrap();
        assert_eq!(view(&s).bandwidth_limit, "3.5M");
        apply(&mut s, &Setting::BandwidthLimit(None)).unwrap();
        assert_eq!(s.server.bandwidth_limit, None);

        // A chosen program must be a file; None goes back to the included one.
        let dir = tempfile::tempdir().unwrap();
        assert!(apply(&mut s, &Setting::RclonePath(Some(dir.path().into()))).is_err());
        let exe = dir.path().join("rclone");
        std::fs::write(&exe, "").unwrap();
        apply(&mut s, &Setting::RclonePath(Some(exe.clone()))).unwrap();
        assert_eq!(view(&s).rclone_path, exe.display().to_string());
        apply(&mut s, &Setting::RclonePath(None)).unwrap();
        assert_eq!(view(&s).rclone_path, "");

        apply(&mut s, &Setting::PreferSynced(false)).unwrap();
        apply(&mut s, &Setting::DetailedLog(true)).unwrap();
        let v = view(&s);
        assert!(!v.prefer_synced && v.detailed_log);

        assert_eq!(view(&s).text_size, 100);
        apply(&mut s, &Setting::TextSize(130)).unwrap();
        assert!(apply(&mut s, &Setting::TextSize(400)).is_err());
        assert_eq!(view(&s).text_size, 130);
    }
}
