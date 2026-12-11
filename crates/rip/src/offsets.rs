//! Drive read offsets: AccurateRip's published list, and measurements.
//!
//! The list is AccurateRip's drive offset page ([`DRIVE_LIST_URL`], the one
//! EAC and dBpoweramp use). The app fetches it the first time it meets a
//! drive it has no offset for and keeps a copy ([`DriveList::to_text`]);
//! nothing is shipped with the app.
//!
//! A drive that is not on the list (or is listed as purged) is measured on
//! a few discs ([`crate::offset_search`]). One measurement is drive offset
//! **plus** the pressing offset of that particular disc (often a whole
//! sector, 588 samples), so one disc alone is not trusted; see [`decide`]
//! and decision 0002.

/// AccurateRip's drive offset list (plain HTTP: the site has no HTTPS).
pub const DRIVE_LIST_URL: &str = "http://www.accuraterip.com/driveoffsets.htm";

/// What the list says about a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    Offset(i32),
    /// Listed, but AccurateRip found its offset is not constant (different
    /// batches or firmware): it must be measured.
    Purged,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedDrive {
    /// As AccurateRip writes it ("LG Electronics" for HL-DT-ST drives).
    pub vendor: String,
    pub model: String,
    pub offset: Listed,
    /// How many people submitted it.
    pub submissions: u32,
}

/// AccurateRip's published drive offsets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveList {
    pub drives: Vec<ListedDrive>,
}

/// Names drives report that AccurateRip lists under another name (the
/// list's own note), as [`vendor_key`]s.
const VENDOR_ALIASES: &[(&str, &str)] = &[
    ("HLDTST", "LGELECTRONICS"),
    ("JLMS", "LITEON"),
    ("MATSHITA", "PANASONIC"),
];

/// A vendor name for comparing: letters and digits only, upper case.
fn vendor_key(v: &str) -> String {
    let k: String = v
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    VENDOR_ALIASES
        .iter()
        .find(|(from, _)| *from == k)
        .map_or(k, |(_, to)| (*to).to_string())
}

/// Text of an HTML table cell: tags removed, entities for spaces and `&`
/// decoded, whitespace collapsed.
fn cell_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    normalise(&out.replace("&nbsp;", " ").replace("&amp;", "&")).to_string()
}

impl DriveList {
    /// Read the list from AccurateRip's page: table rows of four cells
    /// (drive, offset, submissions, agreement). The drive cell is
    /// `Vendor - Model`; rows without both, and rows whose offset is
    /// neither a number nor `[Purged]` (the header), are skipped.
    pub fn parse_html(html: &str) -> Self {
        let mut drives = Vec::new();
        for row in html.split("<tr").skip(1) {
            let row = row.split("</tr>").next().unwrap_or_default();
            let cells: Vec<String> = row
                .split("<td")
                .skip(1)
                .map(|c| {
                    let inner = c.split_once('>').map_or("", |(_, rest)| rest);
                    cell_text(inner.split("</td>").next().unwrap_or_default())
                })
                .collect();
            let [name, offset, submissions, _] = cells.as_slice() else {
                continue;
            };
            let Some((vendor, model)) = name.split_once(" - ") else {
                continue;
            };
            let (vendor, model) = (vendor.trim(), model.trim());
            if vendor.is_empty() || model.is_empty() {
                continue;
            }
            let offset = if offset.eq_ignore_ascii_case("[purged]") {
                Listed::Purged
            } else if let Ok(o) = offset.trim_start_matches('+').parse::<i32>() {
                Listed::Offset(o)
            } else {
                continue;
            };
            drives.push(ListedDrive {
                vendor: vendor.to_string(),
                model: model.to_string(),
                offset,
                submissions: submissions.parse().unwrap_or(0),
            });
        }
        Self { drives }
    }

    /// The copy kept on disk: one drive per line, tab-separated offset (or
    /// `purged`), submissions, vendor, model.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for d in &self.drives {
            let offset = match d.offset {
                Listed::Offset(o) => o.to_string(),
                Listed::Purged => "purged".into(),
            };
            out.push_str(&format!(
                "{offset}\t{}\t{}\t{}\n",
                d.submissions, d.vendor, d.model
            ));
        }
        out
    }

    /// Read a copy written by [`Self::to_text`]; bad lines are skipped.
    pub fn from_text(text: &str) -> Self {
        let drives = text
            .lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                let offset = match f.next()? {
                    "purged" => Listed::Purged,
                    o => Listed::Offset(o.parse().ok()?),
                };
                let submissions = f.next()?.parse().ok()?;
                let vendor = f.next()?.to_string();
                let model = f.next()?.to_string();
                Some(ListedDrive {
                    vendor,
                    model,
                    offset,
                    submissions,
                })
            })
            .collect();
        Self { drives }
    }

    pub fn is_empty(&self) -> bool {
        self.drives.is_empty()
    }

    /// The list's entry for a drive, from the name the drive reports:
    /// cyanrip's `HL-DT-ST DVDRAM GP65NB60  PF00 SCSI CD-ROM`, the app's
    /// `HL-DT-ST DVDRAM GP65NB60`, or a bare sysfs model `DVDRAM_GP65NB60`.
    ///
    /// The listed model must follow the vendor (or start the name, when
    /// the name has no vendor) word for word; the longest such model wins,
    /// then the one most people submitted.
    pub fn lookup(&self, device: &str) -> Option<Listed> {
        let words: Vec<String> = normalise(&device.replace('_', " "))
            .split(' ')
            .map(str::to_string)
            .collect();
        let first = vendor_key(words.first()?);
        let has_vendor = self.drives.iter().any(|d| vendor_key(&d.vendor) == first);
        let rest = if has_vendor { &words[1..] } else { &words[..] };
        self.drives
            .iter()
            .filter(|d| !has_vendor || vendor_key(&d.vendor) == first)
            .filter_map(|d| {
                let model: Vec<String> =
                    normalise(&d.model).split(' ').map(str::to_string).collect();
                rest.starts_with(&model).then_some((model.len(), d))
            })
            .max_by_key(|(n, d)| (*n, d.submissions))
            .map(|(_, d)| d.offset)
    }

    /// The listed offset for a drive; `None` when it is not listed or is
    /// purged (it must be measured).
    pub fn offset(&self, device: &str) -> Option<i32> {
        match self.lookup(device)? {
            Listed::Offset(o) => Some(o),
            Listed::Purged => None,
        }
    }
}

/// Normalise a drive description for matching: upper case, single spaces.
pub fn normalise(model: &str) -> String {
    model
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

/// Samples in one CD sector. Pressings of the same disc often differ by a
/// whole number of sectors.
pub const SECTOR_SAMPLES: i32 = 588;

/// Distinct discs that must agree before a measurement overrides the
/// published offset (the rule EAC uses for its key discs).
pub const DISCS_TO_AGREE: usize = 3;

/// One disc's measurement: every offset at which it matched AccurateRip
/// (one per pressing that shares its table of contents; the drive's offset
/// is among them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    pub disc_id: String,
    pub offsets: Vec<i32>,
}

/// Which offset to rip with, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetChoice {
    /// A measurement agrees with the published offset.
    Confirmed(i32),
    /// Enough different discs agree on a value that differs from the
    /// published one (or there is no published one).
    Measured { offset: i32, discs: usize },
    /// The published offset; measurements so far do not overrule it.
    Published(i32),
    /// Not published, and fewer than [`DISCS_TO_AGREE`] discs measured: the
    /// best guess so far. Rips work; verification may fail until confirmed.
    Provisional { offset: i32, discs: usize },
    /// Nothing known. The caller must measure first or ask the user.
    Unknown,
}

impl OffsetChoice {
    pub fn offset(self) -> Option<i32> {
        match self {
            Self::Confirmed(o) | Self::Published(o) => Some(o),
            Self::Measured { offset, .. } | Self::Provisional { offset, .. } => Some(offset),
            Self::Unknown => None,
        }
    }
}

/// Choose the offset for a drive from its published value and the
/// measurements taken so far. An offset counts once per disc that matched
/// at it (repeat measurements of the same disc count once). A measured
/// offset is only trusted when [`DISCS_TO_AGREE`] discs share it and no
/// other offset is shared as widely.
pub fn decide(published: Option<i32>, measurements: &[Measurement]) -> OffsetChoice {
    // offset -> distinct discs that matched at it
    let mut votes: std::collections::BTreeMap<i32, std::collections::BTreeSet<&str>> =
        Default::default();
    for m in measurements {
        for o in &m.offsets {
            votes.entry(*o).or_default().insert(m.disc_id.as_str());
        }
    }
    if let Some(p) = published
        && votes.contains_key(&p)
    {
        return OffsetChoice::Confirmed(p);
    }
    let top = votes.values().map(std::collections::BTreeSet::len).max();
    // The most-shared offsets, closest to zero first.
    let mut leaders: Vec<i32> = votes
        .iter()
        .filter(|(_, discs)| Some(discs.len()) == top)
        .map(|(o, _)| *o)
        .collect();
    leaders.sort_by_key(|o| (o.unsigned_abs(), *o));
    match (published, top, leaders.as_slice()) {
        (_, Some(discs), [offset]) if discs >= DISCS_TO_AGREE => OffsetChoice::Measured {
            offset: *offset,
            discs,
        },
        (Some(p), _, _) => OffsetChoice::Published(p),
        (None, Some(discs), [offset, ..]) => OffsetChoice::Provisional {
            offset: *offset,
            discs,
        },
        _ => OffsetChoice::Unknown,
    }
}

/// True when a measurement differs from `expected` by a whole number of
/// sectors: the usual sign of a different pressing rather than a wrong offset.
pub fn differs_by_whole_sectors(measured: i32, expected: i32) -> bool {
    measured != expected && (measured - expected) % SECTOR_SAMPLES == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(disc: &str, offset: i32) -> Measurement {
        ms(disc, &[offset])
    }

    fn ms(disc: &str, offsets: &[i32]) -> Measurement {
        Measurement {
            disc_id: disc.into(),
            offsets: offsets.to_vec(),
        }
    }

    #[test]
    fn one_pressing_shifted_measurement_does_not_override_published() {
        // Real case, 7 Dec 2026: GP65NB60 measured +594 on one disc.
        let got = decide(Some(6), &[m("c7aq", 594)]);
        assert_eq!(got, OffsetChoice::Published(6));
        assert!(differs_by_whole_sectors(594, 6));
        assert!(!differs_by_whole_sectors(7, 6));
        assert!(!differs_by_whole_sectors(6, 6));
    }

    #[test]
    fn a_matching_measurement_confirms() {
        assert_eq!(
            decide(Some(6), &[m("a", 594), m("b", 6)]),
            OffsetChoice::Confirmed(6)
        );
    }

    #[test]
    fn three_different_discs_override_published() {
        let ms = [m("a", 667), m("b", 667), m("c", 667)];
        assert_eq!(
            decide(Some(6), &ms),
            OffsetChoice::Measured {
                offset: 667,
                discs: 3
            }
        );
    }

    #[test]
    fn the_same_disc_measured_three_times_counts_once() {
        let ms = [m("a", 667), m("a", 667), m("a", 667)];
        assert_eq!(decide(Some(6), &ms), OffsetChoice::Published(6));
        assert_eq!(
            decide(None, &ms),
            OffsetChoice::Provisional {
                offset: 667,
                discs: 1
            }
        );
    }

    #[test]
    fn unknown_drive_uses_best_measurement_or_nothing() {
        assert_eq!(decide(None, &[]), OffsetChoice::Unknown);
        assert_eq!(decide(None, &[]).offset(), None);
        let ms = [m("a", 102), m("b", 690), m("c", 102)];
        assert_eq!(
            decide(None, &ms),
            OffsetChoice::Provisional {
                offset: 102,
                discs: 2
            }
        );
    }

    #[test]
    fn offsets_every_disc_shares_win_once_unique() {
        // Real matches (11 Dec 2026) of four discs read at offset 0 on the
        // LG drives (+6): each pressing sharing the TOC matches somewhere.
        let a7x = ms(
            "a7x",
            &[42, 48, 36, 6, 12, -56, -44, -32, 0, -6, -18, -50, -652],
        );
        let mcr = ms(
            "mcr",
            &[
                18, 12, 6, -18, -178, -682, 24, -1338, -646, -628, -35, -80, -306, -640, -24, -62,
            ],
        );
        let nsync = ms("nsync", &[-62, -628, 6, -616]);
        let rem = ms("rem", &[6, 692, 1361, 1210, -477, 698, 0, 46]);
        // Two discs share several offsets: not settled.
        let two = decide(None, &[a7x.clone(), mcr.clone()]);
        assert!(matches!(two, OffsetChoice::Provisional { discs: 2, .. }));
        // Three share 6 only.
        assert_eq!(
            decide(None, &[a7x.clone(), mcr.clone(), nsync.clone()]),
            OffsetChoice::Measured {
                offset: 6,
                discs: 3
            }
        );
        assert_eq!(
            decide(None, &[a7x, mcr, nsync, rem]),
            OffsetChoice::Measured {
                offset: 6,
                discs: 4
            }
        );
    }

    #[test]
    fn a_tie_between_shared_offsets_waits_for_another_disc() {
        let discs = [
            ms("a", &[0, 6, 12]),
            ms("b", &[6, 0]),
            ms("c", &[0, 6, -50]),
        ];
        assert_eq!(
            decide(None, &discs),
            OffsetChoice::Provisional {
                offset: 0,
                discs: 3
            }
        );
        let mut more = discs.to_vec();
        more.push(ms("d", &[6, 30]));
        assert_eq!(
            decide(None, &more),
            OffsetChoice::Measured {
                offset: 6,
                discs: 4
            }
        );
    }

    /// Rows in the layout of AccurateRip's page (made up apart from the
    /// LG drives, whose rows are as listed on 11 Dec 2026).
    const PAGE: &str = r##"<table><tr>
<td><font>CD Drive</font></td><td>Correction Offset</td><td>Submitted By</td><td>Percentage Agree</td>
</tr>
<tr>
<td bgcolor="#F4F4F4"><font face="Arial" size="2">- 16X12 DVD DUAL</font></td>
<td align="center"><font face="Arial" size="2">+91</font></td>
<td><font>10</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font face="Arial" size="2">LG Electronics - BD-RE BP60NB10</font></td>
<td><font>+6</font></td><td><font>277</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font face="Arial" size="2">LG Electronics - DVDRAM GP60NB50</font></td>
<td><font>+6</font></td><td><font>637</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font face="Arial" size="2">LG Electronics - DVDRAM GP65NB60</font></td>
<td><font>+6</font></td><td><font>1146</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font face="Arial" size="2">LG Electronics - DVDRAM GP65NB6</font></td>
<td><font>+102</font></td><td><font>1</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font>PLEXTOR&nbsp; - DVDR&nbsp;&nbsp; PX-716A</font></td>
<td><font>+30</font></td><td><font>500</font></td><td><font>100%</font></td>
</tr>
<tr>
<td><font>Panasonic - DVD-RAM UJ-85J</font></td>
<td><font>-1164</font></td><td><font>3</font></td><td><font>50%</font></td>
</tr>
<tr>
<td><font>SONY - DVD RW AW-G170A</font></td>
<td><font>[Purged]</font></td><td><font>0</font></td><td><font>0%</font></td>
</tr>
</table>"##;

    #[test]
    fn reads_the_published_list() {
        let list = DriveList::parse_html(PAGE);
        // The header and the row without a vendor are skipped.
        assert_eq!(list.drives.len(), 7);
        assert_eq!(list.drives[0].model, "BD-RE BP60NB10");
        assert_eq!(list.drives[0].submissions, 277);
        assert_eq!(list.drives[4].vendor, "PLEXTOR");
        assert_eq!(list.drives[4].model, "DVDR PX-716A");
        assert_eq!(list.drives[6].offset, Listed::Purged);
        assert_eq!(DriveList::from_text(&list.to_text()), list);
        assert_eq!(DriveList::from_text("junk\n"), DriveList::default());
    }

    #[test]
    fn finds_drives_by_the_names_they_report() {
        let list = DriveList::parse_html(PAGE);
        for name in [
            "HL-DT-ST BD-RE BP60NB10   1.00 SCSI CD-ROM",
            "HL-DT-ST DVDRAM GP65NB60  PF00 SCSI CD-ROM",
            "HL-DT-ST DVDRAM GP65NB60  PF00",
            "HL-DT-ST DVDRAM GP60NB50",
            "DVDRAM_GP60NB50",
        ] {
            assert_eq!(list.offset(name), Some(6), "{name}");
        }
        assert_eq!(list.offset("PLEXTOR DVDR   PX-716A 1.11"), Some(30));
        assert_eq!(list.offset("MATSHITA DVD-RAM UJ-85J 1.00"), Some(-1164));
        // Purged and unknown drives must be measured.
        assert_eq!(list.lookup("SONY DVD RW AW-G170A"), Some(Listed::Purged));
        assert_eq!(list.offset("SONY DVD RW AW-G170A"), None);
        assert_eq!(list.offset("HL-DT-ST DVDRAM GP99"), None);
        assert_eq!(list.offset("ACME BURNER 9000"), None);
        assert_eq!(list.offset(""), None);
    }
}

#[cfg(test)]
mod real_page {
    /// `SLOPPY_DRIVE_PAGE=<saved driveoffsets.htm> cargo test -p sloppy-rip -- --ignored real_page`
    #[test]
    #[ignore = "needs a saved copy of AccurateRip's page"]
    fn the_lg_drives_are_on_the_real_page() {
        let html = std::fs::read(std::env::var("SLOPPY_DRIVE_PAGE").unwrap()).unwrap();
        let list = super::DriveList::parse_html(&String::from_utf8_lossy(&html));
        println!("{} drives", list.drives.len());
        assert!(list.drives.len() > 4000);
        for name in [
            "HL-DT-ST BD-RE BP60NB10   1.00 SCSI CD-ROM",
            "HL-DT-ST DVDRAM GP60NB50  RF02 SCSI CD-ROM",
            "HL-DT-ST DVDRAM GP65NB60  PF00 SCSI CD-ROM",
            "HL-DT-ST DVDRAM GP65NB60  PF00",
            "DVDRAM_GP60NB50",
        ] {
            assert_eq!(list.offset(name), Some(6), "{name}");
        }
    }
}
