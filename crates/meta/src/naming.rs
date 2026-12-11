//! File and folder names from tags, with a user-chosen template.
//!
//! Template syntax (shown in Settings → Files, with presets):
//!
//! - `{name}`: a tag, by its Vorbis key in lower case (`{albumartist}`,
//!   `{album}`, `{title}`, `{genre}`, `{label}`...), or a helper:
//!   `{year}` (from `DATE`, or `ORIGINALDATE` when preferring the original
//!   release), `{track}` (= `tracknumber`), `{disc}` (disc number, empty on
//!   single-disc releases), `{discs}`, `{artist}`.
//! - `{name:02}`: pad a number with zeros to 2 digits.
//! - `[ ... ]`: an optional part, left out when any value inside it is empty,
//!   e.g. `{album}[ ({year})]`.
//! - `/` starts a new folder. A `/` *inside* a value (AC/DC) never does: it
//!   becomes `-`, as in the existing library (`AC-DC`).
//!
//! Multi-disc releases get a `Disc 0N` folder (or an `N-` file prefix) added
//! automatically unless the template already uses `{disc}`/`{discnumber}`.

use std::path::PathBuf;

use crate::picard::Tags;

/// Ready-made templates for the settings screen: (label, template).
pub const PRESETS: [(&str, &str); 5] = [
    (
        "Artist / Album / 01 - Title",
        "{albumartist}/{album}/{tracknumber:02} - {title}",
    ),
    (
        "Artist / Album / 01 Title",
        "{albumartist}/{album}/{tracknumber:02} {title}",
    ),
    (
        "Artist / Album (Year) / 01 - Title",
        "{albumartist}/{album}[ ({year})]/{tracknumber:02} - {title}",
    ),
    (
        "Artist / Year - Album / 01 - Title",
        "{albumartist}/[{year} - ]{album}/{tracknumber:02} - {title}",
    ),
    (
        "Artist - Album / 01 - Title",
        "{albumartist} - {album}/{tracknumber:02} - {title}",
    ),
];

/// the chosen default (7 Dec 2026): `Artist/Album/01 - Title.flac`.
pub const DEFAULT_TEMPLATE: &str = PRESETS[0].1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MultiDisc {
    /// `Album/Disc 02/01 - Title.flac`
    #[default]
    Subfolder,
    /// `Album/2-01 - Title.flac`
    Prefix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingOptions {
    pub template: String,
    pub multi_disc: MultiDisc,
    /// Use the original release year for `{year}` (settings default: on).
    pub prefer_original_year: bool,
    /// Replace characters Windows and SMB shares cannot store. On by default:
    /// the files travel to the Windows PC and to the server.
    pub windows_safe: bool,
}

impl Default for NamingOptions {
    fn default() -> Self {
        Self {
            template: DEFAULT_TEMPLATE.into(),
            multi_disc: MultiDisc::default(),
            prefer_original_year: true,
            windows_safe: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed {{ in the naming pattern")]
    UnclosedBrace,
    #[error("unclosed [ in the naming pattern")]
    UnclosedBracket,
    #[error("unexpected {0:?} in the naming pattern")]
    Unexpected(char),
    #[error("the naming pattern must contain the title or track number")]
    NotUnique,
    #[error("unknown format {0:?} (use e.g. {{tracknumber:02}})")]
    BadFormat(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    Field { name: String, width: usize },
    Optional(Vec<Part>),
}

/// A parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    parts: Vec<Part>,
    uses_disc: bool,
}

impl Template {
    pub fn parse(src: &str) -> Result<Self, TemplateError> {
        let mut chars = src.chars().peekable();
        let parts = parse_parts(&mut chars, false)?;
        let names = field_names(&parts);
        if !names
            .iter()
            .any(|n| matches!(n.as_str(), "title" | "tracknumber" | "track"))
        {
            return Err(TemplateError::NotUnique);
        }
        let uses_disc = names
            .iter()
            .any(|n| matches!(n.as_str(), "disc" | "discnumber"));
        Ok(Self { parts, uses_disc })
    }
}

fn parse_parts(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    in_optional: bool,
) -> Result<Vec<Part>, TemplateError> {
    let mut parts = Vec::new();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                let mut inner = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => inner.push(c),
                        None => return Err(TemplateError::UnclosedBrace),
                    }
                }
                let (name, fmt) = inner.split_once(':').unwrap_or((&inner, ""));
                let width = if fmt.is_empty() {
                    0
                } else {
                    fmt.trim_start_matches('0')
                        .parse()
                        .ok()
                        .filter(|_| fmt.starts_with('0'))
                        .ok_or_else(|| TemplateError::BadFormat(fmt.to_string()))?
                };
                parts.push(Part::Field {
                    name: name.trim().to_ascii_lowercase(),
                    width,
                });
            }
            '[' => {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(Part::Optional(parse_parts(chars, true)?));
            }
            ']' if in_optional => {
                if !text.is_empty() {
                    parts.push(Part::Text(text));
                }
                return Ok(parts);
            }
            '}' | ']' => return Err(TemplateError::Unexpected(c)),
            c => text.push(c),
        }
    }
    if in_optional {
        return Err(TemplateError::UnclosedBracket);
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    Ok(parts)
}

fn field_names(parts: &[Part]) -> Vec<String> {
    let mut out = Vec::new();
    for p in parts {
        match p {
            Part::Field { name, .. } => out.push(name.clone()),
            Part::Optional(inner) => out.extend(field_names(inner)),
            Part::Text(_) => {}
        }
    }
    out
}

/// Placeholder for the folder/file name of a track: relative path including
/// `.flac`.
pub fn track_path(tags: &Tags, opts: &NamingOptions) -> Result<PathBuf, TemplateError> {
    let template = Template::parse(&opts.template)?;
    Ok(render(&template, tags, opts))
}

/// Render an already parsed template (cheaper for a whole album).
pub fn render(template: &Template, tags: &Tags, opts: &NamingOptions) -> PathBuf {
    let lookup = |name: &str| value(tags, name, opts);
    // Values are made safe *before* they meet the template's own `/`s, so a
    // slash in a name never creates a folder.
    let mut out = String::new();
    expand(&template.parts, &lookup, opts, &mut out);

    let discs: u32 = tags
        .first("TOTALDISCS")
        .and_then(|d| d.parse().ok())
        .unwrap_or(1);
    let mut components: Vec<String> = out.split('/').map(str::to_string).collect();
    if discs > 1 && !template.uses_disc {
        let disc = tags.first("DISCNUMBER").unwrap_or("1").to_string();
        match opts.multi_disc {
            MultiDisc::Subfolder => {
                let at = components.len().saturating_sub(1);
                // Decided 7 Dec 2026: "Disc 01", "Disc 02".
                let mut folder = match disc.parse::<u32>() {
                    Ok(n) => format!("Disc {n:02}"),
                    Err(_) => format!("Disc {disc}"),
                };
                if let Some(sub) = tags.first("DISCSUBTITLE").filter(|s| !s.is_empty()) {
                    folder.push_str(" - ");
                    folder.push_str(&clean_value(sub, opts.windows_safe));
                }
                components.insert(at, folder);
            }
            MultiDisc::Prefix => {
                if let Some(last) = components.last_mut() {
                    *last = format!("{disc}-{last}");
                }
            }
        }
    }
    let n = components.len();
    let mut path = PathBuf::new();
    for (i, c) in components.into_iter().enumerate() {
        let last = i + 1 == n;
        let fallback = if last { "Untitled" } else { "Unknown" };
        let mut c = finish_component(&c, opts.windows_safe, fallback);
        if last {
            c.push_str(".flac");
        }
        path.push(c);
    }
    path
}

fn expand(parts: &[Part], lookup: &dyn Fn(&str) -> String, opts: &NamingOptions, out: &mut String) {
    for p in parts {
        match p {
            Part::Text(t) => out.push_str(t),
            Part::Field { name, width } => out.push_str(&field(name, *width, lookup, opts)),
            Part::Optional(inner) => {
                let all_present = field_names(inner).iter().all(|n| !lookup(n).is_empty());
                if all_present {
                    expand(inner, lookup, opts, out);
                }
            }
        }
    }
}

fn field(
    name: &str,
    width: usize,
    lookup: &dyn Fn(&str) -> String,
    opts: &NamingOptions,
) -> String {
    let v = lookup(name);
    let v = if width > 0 && !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
        format!("{v:0>width$}")
    } else {
        v
    };
    clean_value(&v, opts.windows_safe)
}

/// A field's value, with fallbacks so a folder is never nameless.
fn value(tags: &Tags, name: &str, opts: &NamingOptions) -> String {
    let get = |k: &str| tags.first(k).unwrap_or("").to_string();
    let multi = |k: &str| tags.get(k).join(", ");
    match name {
        "albumartist" => [get("ALBUMARTIST"), get("ARTIST")]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown Artist".into()),
        "artist" => [get("ARTIST"), get("ALBUMARTIST")]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown Artist".into()),
        "album" => Some(get("ALBUM"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown Album".into()),
        "year" => {
            let date = if opts.prefer_original_year {
                [get("ORIGINALDATE"), get("DATE")]
            } else {
                [get("DATE"), get("ORIGINALDATE")]
            };
            date.into_iter()
                .find(|d| d.len() >= 4)
                .map(|d| d[..4].to_string())
                .unwrap_or_default()
        }
        "track" => get("TRACKNUMBER"),
        "disc" => {
            let discs: u32 = get("TOTALDISCS").parse().unwrap_or(1);
            if discs > 1 {
                get("DISCNUMBER")
            } else {
                String::new()
            }
        }
        "discs" => get("TOTALDISCS"),
        "title" => Some(get("TITLE"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Track {}", get("TRACKNUMBER"))),
        other => multi(&other.to_ascii_uppercase()),
    }
}

/// Make one value safe inside a single path component.
fn clean_value(v: &str, windows_safe: bool) -> String {
    let mut s = String::with_capacity(v.len());
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' | '\\' => s.push('-'),
            c if c.is_control() => {}
            ':' if windows_safe => {
                // "Title: Subtitle" reads best as "Title - Subtitle".
                if chars.peek() == Some(&' ') {
                    s.push_str(" -");
                } else {
                    s.push('-');
                }
            }
            '<' | '>' | '"' | '|' | '?' | '*' if windows_safe => {
                if c == '"' {
                    s.push('\'');
                } else if c == '?' || c == '*' {
                    // Dropped: "Why?" → "Why".
                } else {
                    s.push('-');
                }
            }
            c => s.push(c),
        }
    }
    s
}

/// Bytes kept per folder or file name (filesystems allow 255; leave room for
/// `.flac`, `.lrc` and our temporary-file prefix).
const MAX_COMPONENT_BYTES: usize = 180;

/// Device names Windows (and SMB servers) will not use as a file or folder
/// name, whatever follows the first dot: `CON`, `Con. Air`, `nul.flac`.
const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3",
    "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// `Con. Air` → `Con_. Air`: the part before the first dot (trailing
/// spaces ignored, as Windows does) gets a `_` when it is a device name.
fn avoid_device_name(s: &mut String) {
    let stem = s.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_RESERVED.contains(&stem.to_ascii_uppercase().as_str()) {
        let at = stem.len();
        s.insert(at, '_');
    }
}

fn finish_component(c: &str, windows_safe: bool, fallback: &str) -> String {
    let mut s: String = c.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() > MAX_COMPONENT_BYTES {
        let mut cut = MAX_COMPONENT_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    // Windows drops trailing dots and spaces; a leading dot hides the folder
    // on Linux.
    let trimmed = s.trim_end_matches(['.', ' ']).trim_start();
    let mut s = if let Some(rest) = trimmed.strip_prefix('.') {
        format!("_{rest}")
    } else {
        trimmed.to_string()
    };
    if s.is_empty() || s == "." || s == ".." {
        s = fallback.to_string();
    }
    if windows_safe {
        avoid_device_name(&mut s);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        let mut t = Tags::default();
        for (k, v) in pairs {
            t.push(k, *v);
        }
        t
    }

    fn mcr() -> Tags {
        tags(&[
            ("ALBUMARTIST", "My Chemical Romance"),
            ("ALBUM", "Three Cheers for Sweet Revenge"),
            ("TITLE", "Give ’Em Hell, Kid"),
            ("TRACKNUMBER", "2"),
            ("DATE", "2004-06-08"),
            ("ORIGINALDATE", "2004-01-08"),
            ("TOTALDISCS", "1"),
            ("DISCNUMBER", "1"),
        ])
    }

    fn with(template: &str) -> NamingOptions {
        NamingOptions {
            template: template.into(),
            ..NamingOptions::default()
        }
    }

    fn p(s: &str) -> PathBuf {
        s.split('/').collect()
    }

    #[test]
    fn default_is_artist_album_number_title() {
        assert_eq!(
            track_path(&mcr(), &NamingOptions::default()).unwrap(),
            p("My Chemical Romance/Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac")
        );
    }

    #[test]
    fn every_preset_works() {
        let want = [
            "My Chemical Romance/Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac",
            "My Chemical Romance/Three Cheers for Sweet Revenge/02 Give ’Em Hell, Kid.flac",
            "My Chemical Romance/Three Cheers for Sweet Revenge (2004)/02 - Give ’Em Hell, Kid.flac",
            "My Chemical Romance/2004 - Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac",
            "My Chemical Romance - Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac",
        ];
        for ((_, t), w) in PRESETS.iter().zip(want) {
            assert_eq!(track_path(&mcr(), &with(t)).unwrap(), p(w), "{t}");
        }
    }

    #[test]
    fn optional_parts_vanish_when_empty() {
        let mut t = mcr();
        t.0.retain(|(k, _)| k != "DATE" && k != "ORIGINALDATE");
        assert_eq!(
            track_path(&t, &with(PRESETS[2].1)).unwrap(),
            p("My Chemical Romance/Three Cheers for Sweet Revenge/02 - Give ’Em Hell, Kid.flac")
        );
    }

    #[test]
    fn year_prefers_the_original_release() {
        let mut o = with("{album} {year}/{title}");
        o.template = "{year}/{title}".into();
        let mut t = mcr();
        t.0.retain(|(k, _)| k != "ORIGINALDATE");
        t.push("ORIGINALDATE", "1999-01-01");
        assert_eq!(
            track_path(&t, &o).unwrap(),
            p("1999/Give ’Em Hell, Kid.flac")
        );
        o.prefer_original_year = false;
        assert_eq!(
            track_path(&t, &o).unwrap(),
            p("2004/Give ’Em Hell, Kid.flac")
        );
    }

    #[test]
    fn slashes_and_windows_characters() {
        let t = tags(&[
            ("ALBUMARTIST", "AC/DC"),
            ("ALBUM", "POST HUMAN: SURVIVAL HORROR"),
            ("TITLE", "Why? <Live> \"Mix\" a|b *"),
            ("TRACKNUMBER", "7"),
        ]);
        assert_eq!(
            track_path(&t, &NamingOptions::default()).unwrap(),
            p("AC-DC/POST HUMAN - SURVIVAL HORROR/07 - Why -Live- 'Mix' a-b.flac")
        );
        let linux_only = NamingOptions {
            windows_safe: false,
            ..NamingOptions::default()
        };
        assert_eq!(
            track_path(&t, &linux_only).unwrap(),
            p("AC-DC/POST HUMAN: SURVIVAL HORROR/07 - Why? <Live> \"Mix\" a|b *.flac")
        );
    }

    #[test]
    fn awkward_names_are_made_safe() {
        let t = tags(&[
            ("ALBUMARTIST", "..."),
            ("ALBUM", "Con"),
            ("TITLE", ".hidden track. "),
            ("TRACKNUMBER", "1"),
        ]);
        assert_eq!(
            track_path(&t, &NamingOptions::default()).unwrap(),
            p("Unknown/Con_/01 - .hidden track.flac")
        );
        // A name that would start with a dot (hidden on Linux) gets a "_".
        let dot = with("{title}/{tracknumber}");
        assert_eq!(track_path(&t, &dot).unwrap(), p("_hidden track/1.flac"));
        let long = "x".repeat(400);
        let t = tags(&[("TITLE", &long), ("TRACKNUMBER", "1")]);
        let path = track_path(&t, &NamingOptions::default()).unwrap();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(file.len() <= MAX_COMPONENT_BYTES + ".flac".len());
        assert!(path.starts_with(p("Unknown Artist/Unknown Album")));
    }

    #[test]
    fn multi_disc_layouts() {
        let mut t = mcr();
        t.0.retain(|(k, _)| k != "TOTALDISCS" && k != "DISCNUMBER");
        t.push("TOTALDISCS", "2");
        t.push("DISCNUMBER", "2");
        assert_eq!(
            track_path(&t, &NamingOptions::default()).unwrap(),
            p(
                "My Chemical Romance/Three Cheers for Sweet Revenge/Disc 02/02 - Give ’Em Hell, Kid.flac"
            )
        );
        let prefix = NamingOptions {
            multi_disc: MultiDisc::Prefix,
            ..NamingOptions::default()
        };
        assert_eq!(
            track_path(&t, &prefix).unwrap(),
            p("My Chemical Romance/Three Cheers for Sweet Revenge/2-02 - Give ’Em Hell, Kid.flac")
        );
        // A template that places the disc itself gets nothing added.
        let own = with("{albumartist}/{album}/[{disc}-]{tracknumber:02} {title}");
        assert_eq!(
            track_path(&t, &own).unwrap(),
            p("My Chemical Romance/Three Cheers for Sweet Revenge/2-02 Give ’Em Hell, Kid.flac")
        );
        // ...and on a single disc that optional part disappears.
        assert_eq!(
            track_path(&mcr(), &own).unwrap(),
            p("My Chemical Romance/Three Cheers for Sweet Revenge/02 Give ’Em Hell, Kid.flac")
        );
    }

    #[test]
    fn settings_default_matches() {
        assert_eq!(sloppy_settings::DEFAULT_NAMING_TEMPLATE, DEFAULT_TEMPLATE);
        assert!(Template::parse(DEFAULT_TEMPLATE).is_ok());
    }

    #[test]
    fn template_errors() {
        assert_eq!(Template::parse("{album"), Err(TemplateError::UnclosedBrace));
        assert_eq!(
            Template::parse("[{album}/{title}"),
            Err(TemplateError::UnclosedBracket)
        );
        assert_eq!(
            Template::parse("{album}]/{title}"),
            Err(TemplateError::Unexpected(']'))
        );
        assert_eq!(
            Template::parse("{albumartist}/{album}"),
            Err(TemplateError::NotUnique)
        );
        assert!(matches!(
            Template::parse("{tracknumber:x2} {title}"),
            Err(TemplateError::BadFormat(_))
        ));
    }

    #[test]
    fn windows_device_names_are_avoided() {
        let fin = |c: &str| finish_component(c, true, "Untitled");
        assert_eq!(fin("Con"), "Con_");
        assert_eq!(fin("Con. Air"), "Con_. Air");
        assert_eq!(fin("nul.mix"), "nul_.mix");
        assert_eq!(fin("AUX .x"), "AUX_ .x");
        assert_eq!(fin("COM0"), "COM0_");
        assert_eq!(fin("LPT¹"), "LPT¹_");
        assert_eq!(fin("conout$"), "conout$_");
        // Only the whole stem counts.
        assert_eq!(fin("Console"), "Console");
        assert_eq!(fin("Aux Cord"), "Aux Cord");
        // Linux-only names keep them.
        assert_eq!(finish_component("Con. Air", false, "Untitled"), "Con. Air");
    }
}
