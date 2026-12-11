//! Deciding whether two artist or album names are the same.

/// Names count as the same above this Jaro-Winkler similarity (PLAN.md).
pub const MATCH_THRESHOLD: f64 = 0.9;

/// Words that mark an edition rather than a different album.
const EDITION_WORDS: [&str; 9] = [
    "deluxe",
    "remastered",
    "remaster",
    "expanded",
    "edition",
    "anniversary",
    "version",
    "bonus",
    "explicit",
];

/// Drop bracketed suffixes (`(Remastered)`, `[Deluxe Edition]`) and a
/// trailing ` - Single`/` - Remastered 2011` part.
pub fn strip_edition(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    let mut depth = 0u32;
    for c in name.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 => s.push(c),
            _ => {}
        }
    }
    if let Some((head, tail)) = s.rsplit_once(" - ") {
        let t = tail.to_lowercase();
        if t == "single" || t == "ep" || EDITION_WORDS.iter().any(|w| t.contains(w)) {
            s = head.to_string();
        }
    }
    s.trim().to_string()
}

/// Lower case, `&` → `and`, punctuation dropped, spaces collapsed.
pub fn normalise(name: &str) -> String {
    let stripped = strip_edition(name).to_lowercase().replace('&', " and ");
    let cleaned: String = stripped
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|w| !EDITION_WORDS.contains(w))
        .collect();
    words.join(" ")
}

/// Similarity of two names after [`normalise`], 0.0 to 1.0.
pub fn name_similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (normalise(a), normalise(b));
    // "R.E.M." normalises to "r e m"; compare without spaces too.
    let joined = jaro_winkler(&a.replace(' ', ""), &b.replace(' ', ""));
    jaro_winkler(&a, &b).max(joined)
}

pub fn jaro_winkler(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let window = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut a_match = vec![false; a.len()];
    let mut b_match = vec![false; b.len()];
    let mut matches = 0usize;
    for (i, ca) in a.iter().enumerate() {
        let lo = i.saturating_sub(window);
        let hi = (i + window + 1).min(b.len());
        for j in lo..hi {
            if !b_match[j] && b[j] == *ca {
                a_match[i] = true;
                b_match[j] = true;
                matches += 1;
                break;
            }
        }
    }
    if matches == 0 {
        return 0.0;
    }
    let mut transpositions = 0usize;
    let mut k = 0usize;
    for (i, ca) in a.iter().enumerate() {
        if a_match[i] {
            while !b_match[k] {
                k += 1;
            }
            if *ca != b[k] {
                transpositions += 1;
            }
            k += 1;
        }
    }
    let m = matches as f64;
    let jaro =
        (m / a.len() as f64 + m / b.len() as f64 + (m - transpositions as f64 / 2.0) / m) / 3.0;
    let prefix = a.iter().zip(&b).take(4).take_while(|(x, y)| x == y).count() as f64;
    jaro + prefix * 0.1 * (1.0 - jaro)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert!((jaro_winkler("martha", "marhta") - 0.961).abs() < 0.001);
        assert!((jaro_winkler("dwayne", "duane") - 0.84).abs() < 0.001);
        assert_eq!(jaro_winkler("same", "same"), 1.0);
    }

    #[test]
    fn editions_and_punctuation_do_not_matter() {
        assert_eq!(strip_edition("Out of Time (Remastered)"), "Out of Time");
        assert_eq!(
            strip_edition("Hybrid Theory - Remastered 2011"),
            "Hybrid Theory"
        );
        assert_eq!(strip_edition("Help! - Single"), "Help!");
        assert_eq!(normalise("Simon & Garfunkel"), "simon and garfunkel");
        assert!(
            name_similarity("POST HUMAN: SURVIVAL HORROR", "Post Human: Survival Horror") > 0.99
        );
        assert!(name_similarity("R.E.M.", "REM") > MATCH_THRESHOLD);
        assert!(name_similarity("*NSYNC", "NSYNC") > MATCH_THRESHOLD);
        assert!(name_similarity("Greatest Hits", "Greatest Hits [Deluxe Edition]") > 0.99);
        assert!(name_similarity("Avenged Sevenfold", "Nightmare") < MATCH_THRESHOLD);
    }
}
