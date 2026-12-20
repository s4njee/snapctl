use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Selecting,
    CheckingEncoder,
    Countdown,
    Recording,
    Paused,
    Finalizing,
}

#[derive(Clone)]
pub struct Status {
    pub phase: Phase,
    pub elapsed: Duration,
    pub remaining: Duration,
    pub recording_path: Option<Arc<str>>,
    pub transfer: Option<&'static str>,
    pub overloaded: bool,
}

#[derive(Default)]
struct State {
    phase: Phase,
    elapsed: Duration,
    since: Option<Instant>,
    countdown_end: Option<Instant>,
    pause_requested: bool,
    stop_requested: bool,
    microphone_muted: Option<bool>,
    recording_path: Option<Arc<str>>,
    transfer: Option<&'static str>,
    overloaded: bool,
}

#[derive(Debug)]
pub struct CaptureCancelled;

impl std::fmt::Display for CaptureCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Capture cancelled. Choose Capture or Record to try again.")
    }
}

impl std::error::Error for CaptureCancelled {}

/// A handle shared by the UI and one Linux recording worker.
#[derive(Clone)]
pub struct SessionControl {
    state: Arc<Mutex<State>>,
    delay: Duration,
}

impl SessionControl {
    pub fn new(delay: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            delay,
        }
    }

    pub fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    pub fn status(&self) -> Status {
        let state = self.state.lock().unwrap();
        let elapsed = state.elapsed + state.since.map_or(Duration::ZERO, |start| start.elapsed());
        let remaining = state.countdown_end.map_or(Duration::ZERO, |end| {
            end.saturating_duration_since(Instant::now())
        });
        Status {
            phase: state.phase,
            elapsed,
            remaining,
            recording_path: state.recording_path.clone(),
            transfer: state.transfer,
            overloaded: state.overloaded,
        }
    }

    pub fn toggle_pause(&self) {
        let mut state = self.state.lock().unwrap();
        state.pause_requested = match state.phase {
            Phase::Recording => true,
            Phase::Paused => false,
            _ => state.pause_requested,
        };
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().stop_requested = true;
    }

    pub fn set_microphone_muted(&self, muted: bool) {
        self.state.lock().unwrap().microphone_muted = Some(muted);
    }

    pub(crate) fn microphone_muted(&self) -> Option<bool> {
        self.state.lock().unwrap().microphone_muted
    }

    pub(crate) fn stopped(&self) -> bool {
        self.state.lock().unwrap().stop_requested
    }

    pub(crate) fn wants_pause(&self) -> bool {
        self.state.lock().unwrap().pause_requested
    }

    pub(crate) fn set_recording_path(&self, path: String) {
        self.state.lock().unwrap().recording_path = Some(path.into());
    }

    pub(crate) fn set_transfer(&self, transfer: &'static str) {
        self.state.lock().unwrap().transfer = Some(transfer);
    }

    pub(crate) fn set_overloaded(&self, overloaded: bool) {
        self.state.lock().unwrap().overloaded = overloaded;
    }

    pub(crate) fn countdown(&self) -> anyhow::Result<()> {
        let minimum = if self.state.lock().unwrap().recording_path.is_some() {
            Duration::from_secs(1)
        } else {
            Duration::ZERO
        };
        let end = Instant::now() + self.delay.max(minimum);
        {
            let mut state = self.state.lock().unwrap();
            state.phase = Phase::Countdown;
            state.countdown_end = Some(end);
        }
        loop {
            if self.stopped() {
                return Err(CaptureCancelled.into());
            }
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(25)));
        }
        self.set_phase(Phase::Selecting);
        Ok(())
    }

    pub(crate) fn set_phase(&self, phase: Phase) {
        let mut state = self.state.lock().unwrap();
        if state.phase == phase {
            return;
        }
        if let Some(start) = state.since.take() {
            state.elapsed += start.elapsed();
        }
        state.phase = phase;
        state.since = (phase == Phase::Recording).then(Instant::now);
        state.countdown_end = None;
    }
}
