// SPDX-License-Identifier: Apache-2.0
//! When to do what. Pure functions of the time in Unix seconds, because the clock of a
//! small computer can jump in both directions.

use super::store::{Certificate, RenewalInfo};
use sha2::{Digest, Sha256};

pub(super) const MINUTE: u64 = 60;
pub(super) const HOUR: u64 = 60 * MINUTE;
pub(super) const DAY: u64 = 24 * HOUR;
/// 1 January 2026. A clock before this was never set.
pub(super) const EARLIEST_CLOCK: u64 = 1_767_225_600;
/// No limit of Let's Encrypt lasts longer. A server that asks for more is not obeyed,
/// and neither is a time that was stored while the clock was wrong.
pub(super) const LONGEST_WAIT: u64 = 8 * DAY;

/// The advice of Let's Encrypt: 1, 10 and 100 minutes, then once a day. Up to a quarter
/// more, so that many engines that failed together do not come back together. For a
/// certificate that lives only days, at most a twentieth of its life.
pub(super) fn pause(failures: u32, random: u8, life: Option<u64>) -> u64 {
    let base = match failures {
        0 | 1 => MINUTE,
        2 => 10 * MINUTE,
        3 => 100 * MINUTE,
        _ => DAY,
    };
    let base = life.map_or(base, |life| base.min((life / 20).max(MINUTE)));
    base + base * u64::from(random) / (4 * 256)
}

/// Whether a stored time has come. One that is too far away was stored while the clock
/// was wrong, and does not count.
pub(super) fn is_reached(at: u64, now: u64) -> bool {
    at <= now || at - now > LONGEST_WAIT
}

/// Always the same place for one certificate, and another one for each.
fn place(certificate: &Certificate) -> u64 {
    let leaf = certificate.chain.first().map(Vec::as_slice);
    let digest = Sha256::digest(leaf.unwrap_or_default());
    u64::from(u16::from_be_bytes([digest[0], digest[1]]))
}

/// When to replace this certificate.
pub(super) fn renewal(certificate: &Certificate) -> u64 {
    let Certificate { from, until, .. } = *certificate;
    let life = until.saturating_sub(from);
    // With a third of its life left, or up to a thirtieth of it earlier.
    let own = until - life / 3 - life / 30 * place(certificate) / 65536;
    let at = match certificate.renewal {
        // The server may ask for it later, but not until it is too late.
        Some(RenewalInfo { start, end, .. }) if start < end => {
            let wished =
                start + ((end - start) as u128 * u128::from(place(certificate)) / 65536) as u64;
            wished.min(until - life / 6)
        }
        _ => own,
    };
    // Whatever a server says, it gets no new order right after the last one.
    at.max(certificate.issued.saturating_add(DAY.min(life / 3)))
}

/// Whether the clock was set back since the certificate was made. Nothing is wrong with
/// the certificate then.
pub(super) fn is_due(certificate: &Certificate, now: u64) -> bool {
    now >= renewal(certificate)
}

/// Days since 1970 of a date in the Gregorian calendar.
fn days(year: u64, month: u64, day: u64) -> Option<u64> {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let lengths = [
        31,
        28 + u64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let index = usize::try_from(month.checked_sub(1)?).ok()?;
    if !(1970..=9999).contains(&year) || day == 0 || day > *lengths.get(index)? {
        return None;
    }
    let before = year - 1;
    let leaps = before / 4 - before / 100 + before / 400 - (1969 / 4 - 1969 / 100 + 1969 / 400);
    Some((year - 1970) * 365 + leaps + lengths[..index].iter().sum::<u64>() + day - 1)
}

fn number(text: &str) -> Option<u64> {
    let plain = !text.is_empty() && text.len() <= 9 && text.bytes().all(|b| b.is_ascii_digit());
    plain.then(|| text.parse().ok()).flatten()
}

fn clock(text: &str) -> Option<u64> {
    let mut parts = text.split(':').map(number);
    let (hour, minute, second) = (parts.next()??, parts.next()??, parts.next()??);
    let valid = parts.next().is_none() && hour < 24 && minute < 60 && second <= 60;
    valid.then_some(hour * HOUR + minute * MINUTE + second)
}

/// RFC 3339, for example `2026-01-02T04:00:00Z`. Parts of a second are left out.
pub(super) fn rfc3339(text: &str) -> Option<u64> {
    if !text.is_ascii() {
        return None;
    }
    let (date, rest) = text.split_once(['T', 't'])?;
    let mut parts = date.split('-').map(number);
    let date = days(parts.next()??, parts.next()??, parts.next()??)?;
    if parts.next().is_some() || rest.len() < 9 {
        return None;
    }
    let (time, rest) = rest.split_at(8);
    let zone = match rest.strip_prefix('.') {
        Some(rest) => {
            let zone = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if zone.len() == rest.len() {
                return None;
            }
            zone
        }
        None => rest,
    };
    let at = date * DAY + clock(time)?;
    if matches!(zone, "Z" | "z") {
        return Some(at);
    }
    let offset = clock(&format!("{}:00", zone.get(1..)?))?;
    match zone.as_bytes()[0] {
        b'+' => at.checked_sub(offset),
        b'-' => at.checked_add(offset),
        _ => None,
    }
}

/// `Retry-After`: seconds, or a date such as `Sun, 06 Nov 1994 08:49:37 GMT`.
/// Returns seconds from now.
pub(super) fn retry_after(text: &str, now: u64) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let text = text.trim();
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(text.parse().unwrap_or(LONGEST_WAIT).min(LONGEST_WAIT));
    }
    let mut parts = text.split_once(", ")?.1.split(' ');
    let day = number(parts.next()?)?;
    let month = parts.next()?;
    let month = MONTHS.iter().position(|name| *name == month)? as u64 + 1;
    let date = days(number(parts.next()?)?, month, day)?;
    let at = date * DAY + clock(parts.next()?)?;
    if parts.next() != Some("GMT") || parts.next().is_some() {
        return None;
    }
    Some(at.saturating_sub(now).min(LONGEST_WAIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn certificate(life: u64) -> Certificate {
        Certificate {
            from: NOW,
            until: NOW + life,
            issued: NOW,
            chain: vec![b"synthetic".to_vec()],
            ..Certificate::default()
        }
    }

    #[test]
    fn renews_with_a_third_left_and_not_all_at_once() {
        for life in [6 * DAY, 45 * DAY, 90 * DAY] {
            let mut seen = std::collections::HashSet::new();
            for leaf in 0..50_u8 {
                let mut one = certificate(life);
                one.chain = vec![vec![leaf]];
                let left = one.until - renewal(&one);
                assert!((life / 3..=life / 3 + life / 30).contains(&left));
                assert_eq!(renewal(&one), renewal(&one));
                seen.insert(left);
            }
            assert!(seen.len() > 40);
        }
    }

    #[test]
    fn follows_the_server_within_reason() {
        let mut one = certificate(90 * DAY);
        let mut ask = |start, end| {
            one.renewal = Some(RenewalInfo {
                start,
                end,
                check: 0,
            });
            renewal(&one)
        };
        let window = (NOW + 40 * DAY, NOW + 42 * DAY);
        assert!((window.0..window.1).contains(&ask(window.0, window.1)));
        // At once, for example because the certificate will be revoked: but not in a
        // circle, if it always says so.
        assert_eq!(ask(1, 2), NOW + DAY);
        // Too late.
        assert_eq!(ask(NOW + 900 * DAY, NOW + 901 * DAY), NOW + 75 * DAY);
        assert_eq!(ask(u64::MAX - 1, u64::MAX), NOW + 75 * DAY);
        // No window at all.
        let own = ask(5, 5);
        assert!((NOW + 57 * DAY..=NOW + 60 * DAY).contains(&own));
    }

    #[test]
    fn a_clock_that_jumps_orders_nothing_twice() {
        let one = certificate(90 * DAY);
        for now in [0, EARLIEST_CLOCK, NOW - DAY, NOW, NOW + 50 * DAY] {
            assert!(!is_due(&one, now));
        }
        assert!(is_due(&one, NOW + 61 * DAY) && is_due(&one, NOW + 4000 * DAY));
        // A time that was stored while the clock was years ahead.
        assert!(is_reached(NOW + 4000 * DAY, NOW) && is_reached(NOW, NOW));
        assert!(!is_reached(NOW + 1, NOW) && !is_reached(NOW + LONGEST_WAIT, NOW));
    }

    #[test]
    fn waits_longer_after_each_failure() {
        for (failures, base) in [(1, 60), (2, 600), (3, 6000), (4, DAY), (900, DAY)] {
            assert_eq!(pause(failures, 0, None), base);
            assert_eq!(pause(failures, 0, Some(90 * DAY)), base);
            assert!((base..=base + base / 4).contains(&pause(failures, 255, None)));
        }
        assert_eq!(pause(4, 0, Some(DAY)), DAY / 20);
        assert_eq!(pause(4, 0, Some(0)), MINUTE);
    }

    #[test]
    fn reads_times() {
        for (text, at) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2027-01-15T08:00:00Z", Some(NOW)),
            ("2027-01-15T08:00:00.123456Z", Some(NOW)),
            ("2027-01-15T09:30:00+01:30", Some(NOW)),
            ("2027-01-15T07:00:00-01:00", Some(NOW)),
            ("2028-02-29T00:00:00Z", Some(1_835_395_200)),
            ("2027-02-29T00:00:00Z", None),
            ("2100-02-29T00:00:00Z", None),
            ("2027-13-01T00:00:00Z", None),
            ("2027-01-15T24:00:00Z", None),
            ("2027-01-15T08:00:00", None),
            ("2027-01-15T08:00:00.Z", None),
            ("2027-01-15T08:00:00\u{e9}", None),
            ("2027-01-15", None),
            ("99999999999-01-01T00:00:00Z", None),
            ("", None),
        ] {
            assert_eq!(rfc3339(text), at, "{text}");
        }
        for (text, wait) in [
            ("120", Some(120)),
            ("0", Some(0)),
            ("99999999999999999999999", Some(LONGEST_WAIT)),
            ("Fri, 15 Jan 2027 08:01:00 GMT", Some(60)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(0)),
            ("Fri, 15 Jan 9999 08:01:00 GMT", Some(LONGEST_WAIT)),
            ("-5", None),
            ("soon", None),
            ("", None),
        ] {
            assert_eq!(retry_after(text, NOW), wait, "{text}");
        }
    }
}
