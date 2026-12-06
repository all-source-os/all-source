//! Wire encodings the queue needs and the crate has no dependency for:
//! RFC 3339 timestamps with milliseconds, the HTTP date of `Retry-After`, and
//! monotonic ULIDs.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RANDOM_BITS: u32 = 80;
const RANDOM_MASK: u128 = (1 << RANDOM_BITS) - 1;

fn unix_millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn from_parts(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32, millis: u64) -> Option<SystemTime> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s);
    let secs = u64::try_from(secs).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs) + Duration::from_millis(millis))
}

/// `2026-12-05T10:00:00.000Z`.
pub(crate) fn format_timestamp(t: SystemTime) -> String {
    let ms = unix_millis(t);
    let secs = (ms / 1000) as i64;
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60,
        ms % 1000
    )
}

fn digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// RFC 3339 with an optional fraction (kept to milliseconds) and `Z` or a
/// numeric offset. `None` for anything else.
#[allow(clippy::many_single_char_names)]
pub(crate) fn parse_timestamp(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() < 20 || !s.is_ascii() {
        return None;
    }
    let (head, tail) = s.split_at(19);
    let b = head.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let y = i64::from(digits(&head[0..4])?);
    let mo = digits(&head[5..7])?;
    let d = digits(&head[8..10])?;
    let h = digits(&head[11..13])?;
    let mi = digits(&head[14..16])?;
    let sec = digits(&head[17..19])?;

    let (fraction, zone) = match tail.strip_prefix('.') {
        Some(rest) => {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            (&rest[..end], &rest[end..])
        }
        None => ("", tail),
    };
    let mut millis = 0u64;
    for (i, c) in fraction.bytes().take(3).enumerate() {
        millis += u64::from(c - b'0') * 10u64.pow(2 - i as u32);
    }
    let base = from_parts(y, mo, d, h, mi, sec, millis)?;
    match zone {
        "Z" | "z" => Some(base),
        _ if zone.len() == 6 && zone.as_bytes()[3] == b':' => {
            let sign = &zone[..1];
            let offset = Duration::from_secs(
                u64::from(digits(&zone[1..3])?) * 3600 + u64::from(digits(&zone[4..6])?) * 60,
            );
            match sign {
                "+" => base.checked_sub(offset),
                "-" => base.checked_add(offset),
                _ => None,
            }
        }
        _ => None,
    }
}

/// IMF-fixdate, the form `Retry-After` uses: `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn parse_http_date(s: &str) -> Option<SystemTime> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mo = MONTHS.iter().position(|m| m == month)? as u32 + 1;
    let hms: Vec<&str> = time.split(':').collect();
    let [h, mi, sec] = hms.as_slice() else {
        return None;
    };
    from_parts(
        i64::from(digits(year)?),
        mo,
        digits(day)?,
        digits(h)?,
        digits(mi)?,
        digits(sec)?,
        0,
    )
}

/// 26 Crockford base32 characters, the first at most `7` (128 bits).
pub(crate) fn is_ulid(s: &str) -> bool {
    s.len() == 26 && s.bytes().all(|b| CROCKFORD.contains(&b)) && s.as_bytes()[0] <= b'7'
}

fn encode_ulid(value: u128) -> String {
    let mut out = [0u8; 26];
    let mut v = value;
    for slot in out.iter_mut().rev() {
        *slot = CROCKFORD[(v & 31) as usize];
        v >>= 5;
    }
    out.iter().map(|&b| b as char).collect()
}

/// Monotonic ULIDs: within one millisecond (or when the clock steps back) the
/// random part of the previous id plus one, so ids from one process sort in
/// creation order.
#[derive(Debug, Default)]
pub(crate) struct UlidGenerator {
    last: Option<(u64, u128)>,
}

impl UlidGenerator {
    pub(crate) fn next(
        &mut self,
        now: SystemTime,
        fresh_random: impl FnOnce() -> Option<u128>,
    ) -> Option<String> {
        let ms = unix_millis(now) & ((1 << 48) - 1);
        let (ms, random) = match self.last {
            Some((last_ms, last_random)) if ms <= last_ms => {
                if last_random == RANDOM_MASK {
                    (last_ms + 1, fresh_random()? & RANDOM_MASK)
                } else {
                    (last_ms, last_random + 1)
                }
            }
            _ => (ms, fresh_random()? & RANDOM_MASK),
        };
        self.last = Some((ms, random));
        Some(encode_ulid((u128::from(ms) << RANDOM_BITS) | random))
    }
}

/// 80 bits from the operating system's generator.
pub(crate) fn os_random_80() -> Option<u128> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes[..10]).ok()?;
    Some(u128::from_le_bytes(bytes))
}

/// A float in `[0, 1)` from the operating system's generator; `0.0` if it
/// cannot answer.
pub(crate) fn os_random_unit() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.0;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}
