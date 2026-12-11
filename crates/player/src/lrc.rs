//! Synced lyrics: parsing LRC and finding the line for a moment in the track.

use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: Duration,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyrics {
    /// Sorted by time.
    Synced(Vec<Line>),
    Plain(Vec<String>),
}

impl Lyrics {
    /// Parse LRC (`[mm:ss.xx] text`, several stamps per line allowed,
    /// `[offset:+/-ms]` honoured, other `[tag:…]` lines skipped). Text
    /// without any timestamps is plain lyrics.
    pub fn parse(text: &str) -> Lyrics {
        let mut offset_ms: i64 = 0;
        let mut lines = Vec::new();
        let mut plain = Vec::new();
        for raw in text.lines() {
            let mut rest = raw.trim();
            let mut stamps = Vec::new();
            while let Some(inner) = rest.strip_prefix('[') {
                let Some(end) = inner.find(']') else { break };
                let tag = &inner[..end];
                if let Some(t) = parse_stamp(tag) {
                    stamps.push(t);
                } else if let Some(v) = tag.strip_prefix("offset:") {
                    offset_ms = v.trim().parse().unwrap_or(0);
                } else if !stamps.is_empty() || tag.contains(':') {
                    // Metadata such as [ar:…]; nothing to show.
                } else {
                    break; // "[Chorus]" is text
                }
                rest = inner[end + 1..].trim_start();
            }
            if stamps.is_empty() {
                if !raw.trim_start().starts_with('[') || !raw.contains(':') {
                    plain.push(raw.trim_end().to_string());
                }
                continue;
            }
            for ms in stamps {
                lines.push((ms, rest.to_string()));
            }
        }
        if lines.is_empty() {
            while plain.last().is_some_and(|l| l.is_empty()) {
                plain.pop();
            }
            return Lyrics::Plain(plain);
        }
        // LRC's offset: positive shows lines earlier.
        let mut synced: Vec<Line> = lines
            .into_iter()
            .map(|(ms, text)| Line {
                at: Duration::from_millis(u64::try_from((ms - offset_ms).max(0)).unwrap_or(0)),
                text,
            })
            .collect();
        synced.sort_by_key(|l| l.at);
        Lyrics::Synced(synced)
    }

    /// Index of the line being sung at `pos` (the last line that started at
    /// or before it), by binary search.
    pub fn active_line(&self, pos: Duration) -> Option<usize> {
        match self {
            Lyrics::Synced(lines) => {
                let n = lines.partition_point(|l| l.at <= pos);
                n.checked_sub(1)
            }
            Lyrics::Plain(_) => None,
        }
    }

    pub fn texts(&self) -> Vec<String> {
        match self {
            Lyrics::Synced(l) => l.iter().map(|l| l.text.clone()).collect(),
            Lyrics::Plain(p) => p.clone(),
        }
    }

    pub fn is_synced(&self) -> bool {
        matches!(self, Lyrics::Synced(_))
    }
}

/// `mm:ss`, `mm:ss.x`, `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx` → milliseconds.
fn parse_stamp(tag: &str) -> Option<i64> {
    let (m, rest) = tag.split_once(':')?;
    let minutes: i64 = m.trim().parse().ok()?;
    let (secs, frac) = match rest.split_once(['.', ':']) {
        Some((s, f)) => (s, f),
        None => (rest, ""),
    };
    let seconds: i64 = secs.trim().parse().ok()?;
    if !(0..60).contains(&seconds) || !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > 3 {
        return None;
    }
    let ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac.parse::<i64>().ok()?,
    };
    Some(minutes * 60_000 + seconds * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELENA: &str = "[ar:My Chemical Romance]\n[00:00.38] First test line\n[00:03.64] Second test line\n[00:09.41][01:30.00] Third test line\n[03:25.72] \n";

    #[test]
    fn parses_lrc_with_repeats_and_metadata() {
        let Lyrics::Synced(lines) = Lyrics::parse(HELENA) else {
            panic!("not synced")
        };
        let at: Vec<u64> = lines.iter().map(|l| l.at.as_millis() as u64).collect();
        assert_eq!(at, [380, 3640, 9410, 90_000, 205_720]);
        assert_eq!(lines[3].text, "Third test line");
        assert_eq!(lines[4].text, "");
    }

    #[test]
    fn active_line_by_time() {
        let l = Lyrics::parse(HELENA);
        assert_eq!(l.active_line(Duration::from_millis(0)), None);
        assert_eq!(l.active_line(Duration::from_millis(380)), Some(0));
        assert_eq!(l.active_line(Duration::from_millis(3639)), Some(0));
        assert_eq!(l.active_line(Duration::from_millis(3640)), Some(1));
        assert_eq!(l.active_line(Duration::from_secs(100)), Some(3));
        assert_eq!(l.active_line(Duration::from_secs(1000)), Some(4));
    }

    #[test]
    fn offset_and_plain_text() {
        let l = Lyrics::parse("[offset:+500]\n[00:01.00]a\n[00:00.20]b");
        let Lyrics::Synced(lines) = l else { panic!() };
        assert_eq!(lines[0].at, Duration::ZERO);
        assert_eq!(lines[1].at, Duration::from_millis(500));
        assert_eq!(lines[1].text, "a");

        let p = Lyrics::parse("[Chorus]\nLa la la\n\nMore words\n\n");
        assert_eq!(
            p,
            Lyrics::Plain(vec![
                "[Chorus]".into(),
                "La la la".into(),
                "".into(),
                "More words".into()
            ])
        );
        assert_eq!(p.active_line(Duration::from_secs(5)), None);
    }
}
