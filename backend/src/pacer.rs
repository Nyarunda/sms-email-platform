//! Keeping under a provider's rate limit.
//!
//! Every provider caps how fast you may call it (Amazon SES starts new
//! accounts at about 14 emails a second; SMS gateways have their own limits).
//! Going over just earns "429 Too Many Requests" replies, which waste time and
//! retries. So before each send, a worker asks the pacer for a time slot.
//!
//! HOW IT WORKS: the pacer remembers the next free slot. Each caller takes
//! the next slot (at least "now") and moves it forward by 1/rate seconds,
//! then sleeps until its slot. 100 concurrent sends at a rate of 20/s are
//! therefore spread evenly over 5 seconds, instead of all firing at once.
//!
//! When the provider still says "slow down", `back_off` pushes the next free
//! slot further into the future, so ALL workers on this server pause briefly.
//!
//! The limit is PER SERVER: with 3 app servers and a provider limit of 30/s,
//! set the rate to 10 on each. Rate 0 means "no limit".

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Pacer {
    /// Seconds between two sends; `None` = unlimited.
    interval: Option<Duration>,
    next_slot: Mutex<Instant>,
}

impl Pacer {
    pub fn new(rate_per_second: f64) -> Self {
        let interval = (rate_per_second > 0.0 && rate_per_second.is_finite())
            .then(|| Duration::from_secs_f64(1.0 / rate_per_second));
        Pacer {
            interval,
            next_slot: Mutex::new(Instant::now()),
        }
    }

    /// Reserves the next slot and returns how long to wait for it.
    /// (Split from `wait_turn` so it can be tested without sleeping.)
    pub fn reserve(&self) -> Duration {
        let Some(interval) = self.interval else {
            return Duration::ZERO;
        };
        let now = Instant::now();
        // The lock is held for a few nanoseconds: no `.await` inside it.
        let mut next = self
            .next_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = (*next).max(now);
        *next = slot + interval;
        slot - now
    }

    /// Waits until this caller may send.
    pub async fn wait_turn(&self) {
        let wait = self.reserve();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// The provider said "slow down": nobody on this server sends for `pause`.
    pub fn back_off(&self, pause: Duration) {
        let mut next = self
            .next_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let resume = Instant::now() + pause;
        if *next < resume {
            *next = resume;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_spread_at_the_rate() {
        let pacer = Pacer::new(10.0); // one every 100 ms
        let waits: Vec<u128> = (0..5).map(|_| pacer.reserve().as_millis()).collect();
        // ~0, 100, 200, 300, 400 ms (allowing a little for time passing)
        for (i, wait) in waits.iter().enumerate() {
            let expected = i as u128 * 100;
            assert!(
                wait + 5 >= expected && *wait <= expected,
                "slot {i}: {wait} ms"
            );
        }
    }

    #[test]
    fn unlimited_never_waits() {
        let pacer = Pacer::new(0.0);
        assert!((0..1000).all(|_| pacer.reserve().is_zero()));
    }

    #[test]
    fn back_off_pauses_everyone() {
        let pacer = Pacer::new(1000.0);
        pacer.back_off(Duration::from_secs(2));
        assert!(pacer.reserve() > Duration::from_millis(1900));
        // A shorter back-off never shortens a longer one.
        pacer.back_off(Duration::from_millis(10));
        assert!(pacer.reserve() > Duration::from_millis(1900));
    }
}
