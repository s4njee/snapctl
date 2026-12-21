use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Selecting,
    CheckingEncoder,
    ConfirmingSoftware,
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
    pub microphone_unavailable: bool,
    pub storage_warning: Option<&'static str>,
    pub privacy_locked: bool,
    pub software_offer: Option<Arc<str>>,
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
    microphone_device: Option<Option<String>>,
    microphone_unavailable: bool,
    storage_warning: Option<&'static str>,
    privacy_locked: bool,
    recording_path: Option<Arc<str>>,
    transfer: Option<&'static str>,
    overloaded: bool,
    software_offer: Option<Arc<str>>,
    software_accepted: bool,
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
            microphone_unavailable: state.microphone_unavailable,
            storage_warning: state.storage_warning,
            privacy_locked: state.privacy_locked,
            software_offer: state.software_offer.clone(),
        }
    }

    pub fn toggle_pause(&self) {
        let mut state = self.state.lock().unwrap();
        if state.privacy_locked {
            return;
        }
        state.pause_requested = match state.phase {
            Phase::Recording => true,
            Phase::Paused => false,
            _ => state.pause_requested,
        };
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().stop_requested = true;
    }

    pub fn accept_software(&self) {
        let mut state = self.state.lock().unwrap();
        if state.phase == Phase::ConfirmingSoftware && !state.stop_requested {
            state.software_accepted = true;
        }
    }

    pub(crate) fn confirm_software(
        &self,
        offer: String,
        revoked: &std::sync::atomic::AtomicBool,
    ) -> anyhow::Result<()> {
        {
            let mut state = self.state.lock().unwrap();
            state.software_offer = Some(offer.into());
            state.phase = Phase::ConfirmingSoftware;
        }
        loop {
            {
                let mut state = self.state.lock().unwrap();
                if state.stop_requested {
                    return Err(CaptureCancelled.into());
                }
                anyhow::ensure!(
                    !revoked.load(std::sync::atomic::Ordering::Acquire),
                    "The selected source closed before software recording started"
                );
                if state.software_accepted {
                    state.software_offer = None;
                    state.phase = Phase::CheckingEncoder;
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn set_microphone_muted(&self, muted: bool) {
        self.state.lock().unwrap().microphone_muted = Some(muted);
    }

    pub fn set_microphone_device(&self, device: Option<String>) {
        self.state.lock().unwrap().microphone_device = Some(device);
    }

    pub(crate) fn microphone_device(&self) -> Option<Option<String>> {
        self.state.lock().unwrap().microphone_device.clone()
    }

    pub(crate) fn set_microphone_unavailable(&self, unavailable: bool) {
        self.state.lock().unwrap().microphone_unavailable = unavailable;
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

    pub(crate) fn lock_privacy(&self) {
        self.state.lock().unwrap().privacy_locked = true;
        self.set_phase(Phase::Paused);
    }

    pub(crate) fn set_storage_warning(&self, reason: &'static str) {
        self.state.lock().unwrap().storage_warning = Some(reason);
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
