//! Pace relay traffic at the sender. Each direction shares one clock per node session.
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use tokio::io::AsyncRead;
use tokio::sync::watch;
use tokio::time::{sleep_until, Instant};
use tokio_util::io::ReaderStream;

struct Budget {
    mbps: u32,
    next: Mutex<Instant>,
}

#[derive(Clone)]
pub struct RelayRate(watch::Sender<Budget>);

impl RelayRate {
    pub fn new(mbps: u32) -> Self {
        Self(
            watch::channel(Budget {
                mbps,
                next: Mutex::new(Instant::now()),
            })
            .0,
        )
    }

    pub fn set(&self, mbps: u32) {
        self.0.send_if_modified(|budget| {
            if budget.mbps == mbps {
                return false;
            }
            budget.mbps = mbps;
            budget.next = Mutex::new(Instant::now());
            true
        });
    }

    async fn pace(&self, bytes: usize) {
        if self.0.borrow().mbps == 0 {
            return;
        }
        let mut updates = self.0.subscribe();
        loop {
            let deadline = {
                let budget = updates.borrow_and_update();
                if budget.mbps == 0 {
                    return;
                }
                // One megabit/s is 125,000 bytes/s. Carry up to 2 ms of timer
                // overshoot forward so fast links aren't capped by timer resolution.
                let cost =
                    Duration::from_secs_f64(bytes as f64 / (125_000.0 * f64::from(budget.mbps)));
                let mut next = budget.next.lock().unwrap();
                let now = Instant::now();
                *next = (*next).max(now - Duration::from_millis(2)) + cost;
                *next
            };
            if deadline <= Instant::now() {
                return;
            }
            tokio::select! {
                _ = sleep_until(deadline) => return,
                _ = updates.changed() => continue,
            }
        }
    }
}

pub fn paced_reader<R: AsyncRead>(
    reader: R,
    rate: RelayRate,
) -> impl Stream<Item = std::io::Result<Bytes>> {
    ReaderStream::with_capacity(reader, 16 * 1024).then(move |chunk| {
        let rate = rate.clone();
        async move {
            if let Ok(bytes) = &chunk {
                rate.pace(bytes.len()).await;
            }
            chunk
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    #[tokio::test(start_paused = true)]
    async fn simultaneous_streams_share_one_budget_but_other_nodes_are_independent() {
        let rate = RelayRate::new(1);
        let data = vec![7u8; 62_500];
        let read = |limit| {
            paced_reader(data.as_slice(), limit)
                .map_ok(|b| b.to_vec())
                .try_concat()
        };
        let start = Instant::now();
        let (a, b, c) = tokio::join!(read(rate.clone()), read(rate), read(RelayRate::new(1)));
        for result in [a, b, c] {
            assert_eq!(result.unwrap(), data);
        }
        assert!((999..=1002).contains(&start.elapsed().as_millis()));
    }

    #[tokio::test(start_paused = true)]
    async fn live_changes_wake_pending_transfers_and_reset_the_clock() {
        let rate = RelayRate::new(1);
        let start = Instant::now();
        let adjust = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            rate.set(0);
        };
        tokio::join!(rate.pace(125_000), adjust);
        rate.pace(125_000).await;
        assert!(start.elapsed() < Duration::from_millis(20));
        rate.set(2);
        let start = Instant::now();
        rate.pace(125_000).await;
        assert!((500..=502).contains(&start.elapsed().as_millis()));
    }
}
