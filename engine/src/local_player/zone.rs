// SPDX-License-Identifier: Apache-2.0
//! Local time from the zone file of the system (RFC 9636), read once.
//!
//! The C library's `localtime` reads the environment behind the back of other
//! threads, and calling it needs unsafe code. This only parses.

use std::{fs::File, io::Read, path::Path};

const DAY: i64 = 24 * 60 * 60;
/// Zone files have a few KiB.
const MAX_FILE: u64 = 64 * 1024;
/// The last second of the year 9999.
const LATEST: u64 = 253_402_300_799;

pub(super) enum Zone {
    Local(Table),
    /// Also if the zone is unknown, so the reader must be told that it is UTC.
    Utc,
}

impl Zone {
    /// The zone in `TZ`, or else the one set for the system.
    pub(super) fn of_system() -> Self {
        let zone = match std::env::var_os("TZ") {
            None => read(Path::new("/etc/localtime")),
            Some(name) => name.to_str().and_then(named),
        };
        zone.map_or(Self::Utc, Self::Local)
    }

    pub(super) fn is_utc(&self) -> bool {
        matches!(self, Self::Utc)
    }

    /// Such as `2026-12-22 20:14`. `None` after the year 9999.
    pub(super) fn show(&self, unix_seconds: u64) -> Option<String> {
        let time = i64::try_from(unix_seconds.min(LATEST + 1)).ok()?;
        let offset = match self {
            Self::Local(table) => table.offset(time)?,
            Self::Utc => 0,
        };
        let local = time + offset;
        let (year, month, day) = date(local.div_euclid(DAY));
        let minutes = local.rem_euclid(DAY) / 60;
        let (hour, minute) = (minutes / 60, minutes % 60);
        (unix_seconds <= LATEST && year <= 9999)
            .then(|| format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"))
    }
}

fn named(name: &str) -> Option<Table> {
    let name = name.strip_prefix(':').unwrap_or(name);
    if name.is_empty() || name.split('/').any(|part| part == "..") {
        return None;
    }
    // An absolute name replaces the folder, as in the C library.
    read(&Path::new("/usr/share/zoneinfo").join(name)).or_else(|| {
        Some(Table {
            changes: Vec::new(),
            first: 0,
            rule: Some(Rule::parse(name)?),
        })
    })
}

fn read(path: &Path) -> Option<Table> {
    // Opening something else, such as a pipe, could wait for ever.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(MAX_FILE).read_to_end(&mut bytes).ok()?;
    Table::parse(&bytes)
}

/// Seconds to add to UTC.
pub(super) struct Table {
    /// From each of these times on, in order.
    changes: Vec<(i64, i64)>,
    /// Before the first change.
    first: i64,
    /// After the last change.
    rule: Option<Rule>,
}

impl Table {
    fn offset(&self, time: i64) -> Option<i64> {
        let past = self.changes.partition_point(|(from, _)| *from <= time);
        if past == self.changes.len() {
            if let Some(rule) = &self.rule {
                return Some(rule.offset(time));
            }
        }
        match past.checked_sub(1) {
            Some(last) => self.changes.get(last).map(|(_, offset)| *offset),
            None => Some(self.first),
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        // The first block has 32-bit times. A second one with 64 bits follows.
        let counts = Counts::parse(bytes)?;
        let block = bytes.get(Counts::HEADER + counts.length(4)..)?;
        let counts = Counts::parse(block)?;
        // Leap seconds: such a system does not count in Unix time.
        if counts.leaps != 0 {
            return None;
        }
        let body = block.get(Counts::HEADER..)?;
        let (times, rest) = body.split_at_checked(counts.times * 8)?;
        let (kinds, rest) = rest.split_at_checked(counts.times)?;
        let types = rest.get(..counts.types * 6)?;
        let offset = |kind: usize| -> Option<i64> {
            let offset = types.get(kind * 6..)?.first_chunk::<4>()?;
            let offset = i64::from(i32::from_be_bytes(*offset));
            (offset.abs() < 2 * DAY).then_some(offset)
        };
        let changes: Vec<_> = times
            .as_chunks::<8>()
            .0
            .iter()
            .zip(kinds)
            .map(|(time, kind)| {
                let time = i64::from_be_bytes(*time);
                Some((time, offset(usize::from(*kind))?))
            })
            .collect::<Option<_>>()?;
        if !changes.is_sorted_by_key(|(time, _)| *time) {
            return None;
        }
        let footer = body.get(counts.length(8)..)?.strip_prefix(b"\n")?;
        let end = footer.iter().position(|byte| *byte == b'\n')?;
        let rule = match std::str::from_utf8(&footer[..end]).ok()? {
            "" => None,
            rule => Some(Rule::parse(rule)?),
        };
        Some(Self {
            changes,
            first: offset(0)?,
            rule,
        })
    }
}

struct Counts {
    utc_marks: usize,
    standard_marks: usize,
    leaps: usize,
    times: usize,
    types: usize,
    letters: usize,
}

impl Counts {
    const HEADER: usize = 44;

    fn parse(bytes: &[u8]) -> Option<Self> {
        let header = bytes.get(..Self::HEADER)?;
        // Version 1 has no second block.
        if !header.starts_with(b"TZif") || header[4] < b'2' {
            return None;
        }
        let count = |index: usize| -> Option<usize> {
            let bytes = header.get(20 + index * 4..)?.first_chunk::<4>()?;
            // Far above any real file, and too small to overflow a sum.
            usize::try_from(u32::from_be_bytes(*bytes))
                .ok()
                .filter(|count| *count <= 65_536)
        };
        Some(Self {
            utc_marks: count(0)?,
            standard_marks: count(1)?,
            leaps: count(2)?,
            times: count(3)?,
            types: count(4)?,
            letters: count(5)?,
        })
    }

    fn length(&self, time: usize) -> usize {
        self.times * (time + 1)
            + self.types * 6
            + self.letters
            + self.leaps * (time + 4)
            + self.standard_marks
            + self.utc_marks
    }
}

/// A rule such as `CET-1CEST,M3.5.0,M10.5.0/3`.
struct Rule {
    standard: i64,
    summer: Option<Summer>,
}

struct Summer {
    offset: i64,
    start: Change,
    end: Change,
}

struct Change {
    day: Day,
    /// Seconds after midnight. Can be negative or longer than a day.
    time: i64,
}

enum Day {
    /// From 1. Never counts 29 February.
    OfCommonYear(i64),
    /// From 0.
    OfYear(i64),
    /// The fifth week means the last one. Weekday 0 is Sunday.
    OfMonth { month: i64, week: i64, weekday: i64 },
}

impl Rule {
    fn parse(text: &str) -> Option<Self> {
        let mut rest = text;
        name(&mut rest)?;
        let standard = -clock(&mut rest)?;
        if rest.is_empty() {
            return Some(Self {
                standard,
                summer: None,
            });
        }
        name(&mut rest)?;
        let offset = if rest.starts_with(',') {
            standard + 60 * 60
        } else {
            -clock(&mut rest)?
        };
        let start = change(&mut rest)?;
        let end = change(&mut rest)?;
        rest.is_empty().then_some(Self {
            standard,
            summer: Some(Summer { offset, start, end }),
        })
    }

    fn offset(&self, time: i64) -> i64 {
        let Some(summer) = &self.summer else {
            return self.standard;
        };
        let (year, _, _) = date((time + self.standard).div_euclid(DAY));
        let start = summer.start.at(year) - self.standard;
        let end = summer.end.at(year) - summer.offset;
        let is_summer = if start < end {
            (start..end).contains(&time)
        } else {
            !(end..start).contains(&time)
        };
        if is_summer {
            summer.offset
        } else {
            self.standard
        }
    }
}

impl Change {
    fn at(&self, year: i64) -> i64 {
        let new_year = days(year, 1, 1);
        let day = match self.day {
            Day::OfYear(day) => new_year + day,
            Day::OfCommonYear(day) => {
                let leap = days(year, 3, 1) - days(year, 2, 1) == 29;
                new_year + day - 1 + i64::from(leap && day >= 60)
            }
            Day::OfMonth {
                month,
                week,
                weekday,
            } => {
                let first = days(year, month, 1);
                let next = days(year + month / 12, month % 12 + 1, 1);
                // 1 January 1970 was a Thursday.
                let day = first + (weekday - first - 4).rem_euclid(7) + (week - 1) * 7;
                if day < next {
                    day
                } else {
                    day - 7
                }
            }
        };
        day * DAY + self.time
    }
}

fn name(rest: &mut &str) -> Option<()> {
    let length = if rest.starts_with('<') {
        rest.find('>')? + 1
    } else {
        let end = |letter: char| !letter.is_ascii_alphabetic();
        rest.find(end).unwrap_or(rest.len())
    };
    *rest = rest.get(length..)?;
    (length >= 3).then_some(())
}

fn number(rest: &mut &str, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
    let end = |letter: char| !letter.is_ascii_digit();
    let (digits, after) = rest.split_at(rest.find(end).unwrap_or(rest.len()));
    *rest = after;
    digits.parse().ok().filter(|number| range.contains(number))
}

fn skip(rest: &mut &str, letter: char) -> bool {
    let after = rest.strip_prefix(letter);
    *rest = after.unwrap_or(*rest);
    after.is_some()
}

/// `[+-]hours[:minutes[:seconds]]`, in seconds.
fn clock(rest: &mut &str) -> Option<i64> {
    let negative = skip(rest, '-');
    if !negative {
        skip(rest, '+');
    }
    let mut seconds = number(rest, 0..=167)? * 3600;
    for unit in [60, 1] {
        if !skip(rest, ':') {
            break;
        }
        seconds += number(rest, 0..=59)? * unit;
    }
    Some(if negative { -seconds } else { seconds })
}

fn change(rest: &mut &str) -> Option<Change> {
    if !skip(rest, ',') {
        return None;
    }
    let day = if skip(rest, 'M') {
        let month = number(rest, 1..=12)?;
        let week = skip(rest, '.').then(|| number(rest, 1..=5))??;
        let weekday = skip(rest, '.').then(|| number(rest, 0..=6))??;
        Day::OfMonth {
            month,
            week,
            weekday,
        }
    } else if skip(rest, 'J') {
        Day::OfCommonYear(number(rest, 1..=365)?)
    } else {
        Day::OfYear(number(rest, 0..=365)?)
    };
    let time = if skip(rest, '/') {
        clock(rest)?
    } else {
        2 * 3600
    };
    Some(Change { day, time })
}

/// Days from 1 January 1970 to this date.
fn days(year: i64, month: i64, day: i64) -> i64 {
    // Years from March, so that a leap day comes last. An era has 400 years.
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + day_of_year
        - 719_468
}

/// The year, month and day this many days after 1 January 1970.
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EUROPE: &str = "CET-1CEST,M3.5.0,M10.5.0/3";

    fn ruled(rule: &str) -> Zone {
        Zone::Local(Table {
            changes: Vec::new(),
            first: 0,
            rule: Some(Rule::parse(rule).unwrap()),
        })
    }

    fn block(version: u8, width: usize, changes: &[(i64, u8)], offsets: &[i32]) -> Vec<u8> {
        let mut bytes = b"TZif".to_vec();
        bytes.push(version);
        bytes.extend([0; 15]);
        for count in [0, 0, 0, changes.len(), offsets.len(), 4] {
            bytes.extend(u32::try_from(count).unwrap().to_be_bytes());
        }
        for (time, _) in changes {
            bytes.extend(&time.to_be_bytes()[8 - width..]);
        }
        bytes.extend(changes.iter().map(|(_, kind)| kind));
        for offset in offsets {
            bytes.extend(offset.to_be_bytes());
            bytes.extend([0, 0]);
        }
        bytes.extend(b"ABC\0");
        bytes
    }

    fn file(changes: &[(i64, u8)], offsets: &[i32], rule: &str) -> Vec<u8> {
        let mut bytes = block(b'2', 4, &[(5, 0)], &[0]);
        bytes.extend(block(b'2', 8, changes, offsets));
        bytes.extend(format!("\n{rule}\n").bytes());
        bytes
    }

    #[test]
    fn shows_dates_in_utc() {
        for (time, shown) in [
            (0, "1970-01-01 00:00"),
            (951_782_400, "2000-02-29 00:00"),
            (1_798_761_599, "2026-12-31 23:59"),
            (1_798_761_600, "2027-01-01 00:00"),
            (4_107_542_400, "2100-03-01 00:00"),
            (LATEST, "9999-12-31 23:59"),
        ] {
            assert_eq!(Zone::Utc.show(time).as_deref(), Some(shown));
        }
        assert_eq!(Zone::Utc.show(LATEST + 1), None);
        assert_eq!(Zone::Utc.show(u64::MAX), None);
        assert_eq!(ruled(EUROPE).show(LATEST), None);
    }

    #[test]
    fn every_day_has_one_date() {
        let mut last = (1969, 12, 31);
        for day in 0..200_000 {
            let now = date(day);
            assert_eq!(days(now.0, now.1, now.2), day);
            assert!(now > last);
            last = now;
        }
    }

    #[test]
    fn follows_rules_for_summer_time() {
        // Last Sunday in March and October 2026, one second before and after.
        for (rule, time, shown) in [
            (EUROPE, 1_774_745_999, "2026-03-29 01:59"),
            (EUROPE, 1_774_746_000, "2026-03-29 03:00"),
            (EUROPE, 1_792_889_999, "2026-10-25 02:59"),
            (EUROPE, 1_792_890_000, "2026-10-25 02:00"),
            // The summer of the south includes the new year.
            (
                "AEST-10AEDT,M10.1.0,M4.1.0/3",
                1_798_761_600,
                "2027-01-01 11:00",
            ),
            (
                "AEST-10AEDT,M10.1.0,M4.1.0/3",
                1_782_864_000,
                "2026-07-01 10:00",
            ),
            ("EST5EDT,M3.2.0,M11.1.0", 1_798_761_600, "2026-12-31 19:00"),
            ("<+0545>-5:45", 1_798_761_600, "2027-01-01 05:45"),
            // Day 60 without leap days is 1 March, and day 59 from 0 in 2028
            // is 29 February.
            ("AAA0BBB,J60/0,J300", 1_835_481_599, "2028-02-29 23:59"),
            ("AAA0BBB,J60/0,J300", 1_835_481_600, "2028-03-01 01:00"),
            ("AAA0BBB,59/0,300", 1_835_395_200, "2028-02-29 01:00"),
        ] {
            assert_eq!(ruled(rule).show(time).as_deref(), Some(shown), "{rule}");
        }
    }

    #[test]
    fn reads_a_zone_file_and_then_its_rule() {
        let bytes = file(&[(100, 1), (1_000_000, 0)], &[3600, 7200], EUROPE);
        let table = Table::parse(&bytes).unwrap();
        for (time, offset) in [
            (99, 3600),
            (100, 7200),
            (999_999, 7200),
            (1_000_000, 3600),
            (1_774_746_000, 7200),
        ] {
            assert_eq!(table.offset(time), Some(offset), "{time}");
        }
        let table = Table::parse(&file(&[(100, 1)], &[3600, 7200], "")).unwrap();
        assert_eq!(table.offset(1_774_746_000), Some(7200));
    }

    #[test]
    fn refuses_damaged_files_and_rules() {
        let whole = file(&[(100, 1)], &[3600, 7200], EUROPE);
        for length in 0..whole.len() {
            assert!(Table::parse(&whole[..length]).is_none(), "{length}");
        }
        for index in 0..whole.len() {
            let mut damaged = whole.clone();
            damaged[index] = 0xff;
            // It may still be readable, but must not panic.
            if let Some(table) = Table::parse(&damaged) {
                let _ = Zone::Local(table).show(1_798_761_600);
            }
        }
        assert!(Table::parse(&file(&[(100, 2)], &[3600, 7200], "")).is_none());
        assert!(Table::parse(&file(&[(100, 1), (99, 0)], &[0, 60], "")).is_none());
        for rule in [
            "",
            "A1",
            "ABC",
            "ABC168",
            "ABC1DEF",
            "ABC1DEF,M3.5.0",
            "ABC1DEF,M13.5.0,M10.5.0",
            "ABC1DEF,M3.5.0,M10.5.0,",
            "ABC1DEF,M3.5,M10.5.0",
            "<+01",
            "é-1",
        ] {
            assert!(Rule::parse(rule).is_none(), "{rule}");
        }
        assert!(named("../../etc/passwd").is_none());
        assert!(named("").is_none());
        assert!(named("No/Such_Zone").is_none());
    }
}
