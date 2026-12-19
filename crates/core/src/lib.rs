//! Media timing and deterministic capture inputs. No display server required.
pub mod fixture;
pub mod region;

use std::time::Duration;

/// Subtract pauses from timestamps on the same monotonic clock as the sources.
#[derive(Default)]
pub struct Timeline {
    paused_at: Option<Duration>,
    skipped: Duration,
}

impl Timeline {
    pub fn pause(&mut self, now: Duration) {
        self.paused_at.get_or_insert(now);
    }

    pub fn resume(&mut self, now: Duration) {
        if let Some(start) = self.paused_at.take() {
            self.skipped += now.saturating_sub(start);
        }
    }

    pub fn timestamp(&self, now: Duration) -> Option<Duration> {
        self.paused_at
            .is_none()
            .then(|| now.saturating_sub(self.skipped))
    }
}
