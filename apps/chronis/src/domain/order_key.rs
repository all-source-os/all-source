//! Writer time, nonce and the order key events are folded by (ADR-024 §1).

use std::{cmp::Ordering, fmt};

use chrono::{DateTime, SecondsFormat, Utc};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OrderKeyError {
    #[error("invalid writer time {0:?}: expected RFC 3339 UTC with milliseconds and Z")]
    InvalidAt(String),
    #[error("invalid nonce {0:?}: expected 32 lowercase hex characters")]
    InvalidNonce(String),
}

/// Writer time: UTC, millisecond precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WriterTime(DateTime<Utc>);

impl WriterTime {
    /// Accepts only `YYYY-MM-DDTHH:MM:SS.mmmZ`.
    pub fn parse(s: &str) -> Result<Self, OrderKeyError> {
        let invalid = || OrderKeyError::InvalidAt(s.to_string());
        let b = s.as_bytes();
        if b.len() != 24 || b[10] != b'T' || b[19] != b'.' || b[23] != b'Z' {
            return Err(invalid());
        }
        let dt = DateTime::parse_from_rfc3339(s).map_err(|_| invalid())?;
        Ok(Self(dt.with_timezone(&Utc)))
    }

    pub fn from_datetime(dt: DateTime<Utc>) -> Self {
        let ms = dt.timestamp_millis();
        Self(DateTime::from_timestamp_millis(ms).unwrap_or(dt))
    }

    /// Hybrid logical clock: a writer never stamps a record earlier than
    /// 1 ms after the greatest `at` already on it, whatever its wall clock says.
    pub fn next(now: WriterTime, greatest_seen: Option<WriterTime>) -> WriterTime {
        match greatest_seen {
            Some(seen) => {
                let bumped = seen
                    .0
                    .checked_add_signed(chrono::TimeDelta::milliseconds(1))
                    .unwrap_or(seen.0);
                Self(now.0.max(bumped))
            }
            None => now,
        }
    }

    pub fn epoch_secs(self) -> i64 {
        self.0.timestamp()
    }

    /// `None` when the sum leaves chrono's range.
    pub fn checked_add_secs(self, secs: u64) -> Option<WriterTime> {
        let secs = i64::try_from(secs).ok()?;
        let delta = chrono::TimeDelta::try_seconds(secs)?;
        self.0.checked_add_signed(delta).map(Self)
    }
}

impl fmt::Display for WriterTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_rfc3339_opts(SecondsFormat::Millis, true))
    }
}

/// 128-bit writer nonce, written as 32 lowercase hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nonce(u128);

impl Nonce {
    pub fn from_u128(n: u128) -> Self {
        Self(n)
    }

    pub fn parse(s: &str) -> Result<Self, OrderKeyError> {
        let ok = s.len() == 32 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
        if !ok {
            return Err(OrderKeyError::InvalidNonce(s.to_string()));
        }
        u128::from_str_radix(s, 16)
            .map(Self)
            .map_err(|_| OrderKeyError::InvalidNonce(s.to_string()))
    }
}

impl fmt::Display for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tail {
    Writer(Nonce),
    Arrival(u64),
}

/// `(at, nonce)` for an event that carries both. An event without a valid
/// pair sorts just after the greatest `at` this replica had seen when it
/// arrived, then by arrival sequence. Record time is never used: Core
/// re-stamps it on every ingest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrderKey {
    at: Option<WriterTime>,
    tail: Tail,
}

impl OrderKey {
    pub fn writer(at: WriterTime, nonce: Nonce) -> Self {
        Self {
            at: Some(at),
            tail: Tail::Writer(nonce),
        }
    }

    /// The event's own writer time; `None` for an inferred key.
    pub fn at(&self) -> Option<WriterTime> {
        match self.tail {
            Tail::Writer(_) => self.at,
            Tail::Arrival(_) => None,
        }
    }

    pub fn is_inferred(&self) -> bool {
        matches!(self.tail, Tail::Arrival(_))
    }
}

impl Ord for OrderKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.at
            .cmp(&other.at)
            .then_with(|| match (self.tail, other.tail) {
                (Tail::Writer(a), Tail::Writer(b)) => a.cmp(&b),
                (Tail::Arrival(a), Tail::Arrival(b)) => a.cmp(&b),
                (Tail::Writer(_), Tail::Arrival(_)) => Ordering::Less,
                (Tail::Arrival(_), Tail::Writer(_)) => Ordering::Greater,
            })
    }
}

impl PartialOrd for OrderKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Assigns order keys to events in the order this replica received them.
#[derive(Debug, Default)]
pub struct ArrivalOrder {
    greatest_at: Option<WriterTime>,
    seq: u64,
}

impl ArrivalOrder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(&mut self, at: Option<&str>, nonce: Option<&str>) -> OrderKey {
        let seq = self.seq;
        self.seq += 1;
        let parsed = at
            .and_then(|a| WriterTime::parse(a).ok())
            .zip(nonce.and_then(|n| Nonce::parse(n).ok()));
        match parsed {
            Some((at, nonce)) => {
                self.greatest_at = self.greatest_at.max(Some(at));
                OrderKey::writer(at, nonce)
            }
            None => OrderKey {
                at: self.greatest_at,
                tail: Tail::Arrival(seq),
            },
        }
    }

    pub fn key_for_payload(&mut self, payload: &serde_json::Value) -> OrderKey {
        self.key(
            payload.get("at").and_then(serde_json::Value::as_str),
            payload.get("nonce").and_then(serde_json::Value::as_str),
        )
    }
}

#[cfg(test)]
#[path = "order_key_tests.rs"]
mod tests;
