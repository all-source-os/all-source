//! The writer clock: the one place `cn` reads wall time for leases (ADR-024 §1, §5).

use chrono::Utc;

use super::order_key::WriterTime;

pub trait Clock: Send + Sync {
    fn now(&self) -> WriterTime;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> WriterTime {
        WriterTime::from_datetime(Utc::now())
    }
}

/// Always answers the same instant.
pub struct FixedClock(pub WriterTime);

impl Clock for FixedClock {
    fn now(&self) -> WriterTime {
        self.0
    }
}
