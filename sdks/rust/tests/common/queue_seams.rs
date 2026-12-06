//! Scripted seams for queue tests: a clock the test sets, a sleep that
//! records its duration and moves that clock instead of sleeping, ids from a
//! list, start offset 0 and random 0.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allsource::QueueOptions;

#[derive(Clone)]
pub struct Seams {
    clock: Arc<Mutex<SystemTime>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
    ids: Arc<Mutex<VecDeque<String>>>,
}

impl Seams {
    pub fn new(now: SystemTime, ids: Vec<String>) -> Self {
        Self {
            clock: Arc::new(Mutex::new(now)),
            sleeps: Arc::new(Mutex::new(Vec::new())),
            ids: Arc::new(Mutex::new(ids.into())),
        }
    }

    /// Unused by `tests/queue.rs`.
    #[allow(dead_code)]
    pub fn set(&self, now: SystemTime) {
        *self.clock.lock().unwrap() = now;
    }

    pub fn advance(&self, by: Duration) {
        *self.clock.lock().unwrap() += by;
    }

    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }

    /// Default options for `lanes` with every seam scripted.
    pub fn options(&self, lanes: &[&str]) -> QueueOptions {
        let clock = Arc::clone(&self.clock);
        let sleep_clock = Arc::clone(&self.clock);
        let sleeps = Arc::clone(&self.sleeps);
        let ids = Arc::clone(&self.ids);
        QueueOptions::new()
            .lanes(lanes.iter().copied())
            .clock(move || *clock.lock().unwrap())
            .sleep(move |wait| {
                sleeps.lock().unwrap().push(wait);
                *sleep_clock.lock().unwrap() += wait;
                Box::pin(async {})
            })
            .new_id(move || ids.lock().unwrap().pop_front().unwrap_or_default())
            .start_offset(|_| 0)
            .random(|| 0.0)
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, the only form the fixtures use.
pub fn ts(s: &str) -> SystemTime {
    let n =
        |a: usize, b: usize| -> i64 { s[a..b].parse().unwrap_or_else(|_| panic!("timestamp {s}")) };
    assert!(s.len() == 24 && s.ends_with('Z'), "timestamp {s}");
    let days = days_from_civil(n(0, 4), n(5, 7), n(8, 10));
    let secs = days * 86_400 + n(11, 13) * 3600 + n(14, 16) * 60 + n(17, 19);
    UNIX_EPOCH + Duration::from_secs(secs as u64) + Duration::from_millis(n(20, 23) as u64)
}
