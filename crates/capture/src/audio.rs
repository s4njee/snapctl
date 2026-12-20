//! Linux inputs advertised by the desktop's PulseAudio-compatible audio server.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AudioDevice {
    /// Server device name, stable across numeric node ID changes.
    pub name: String,
    pub description: String,
    monitor_source: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AudioInventory {
    pub microphones: Vec<AudioDevice>,
    pub playback: Vec<AudioDevice>,
    pub default_microphone: Option<String>,
    pub default_playback: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackLayout {
    #[default]
    Mix,
    Separate,
}

#[derive(Clone, Debug, Default)]
pub struct AudioDevices {
    pub microphone: Option<String>,
    pub playback: Option<String>,
    pub microphone_gain_db: i32,
    pub microphone_muted: bool,
    pub tracks: TrackLayout,
}

impl AudioInventory {
    pub fn query() -> Result<Self> {
        let microphones = list("sources")?
            .into_iter()
            .filter(|device| {
                device.monitor_source.as_deref().is_none_or(str::is_empty)
                    && !device.name.ends_with(".monitor")
            })
            .collect::<Vec<_>>();
        let playback = list("sinks")?;
        let default_microphone = default_name("get-default-source")
            .filter(|name| microphones.iter().any(|device| device.name == *name));
        let default_playback = default_name("get-default-sink")
            .filter(|name| playback.iter().any(|device| device.name == *name));
        Ok(Self {
            microphones,
            playback,
            default_microphone,
            default_playback,
        })
    }

    pub fn microphone(&self, name: Option<&str>) -> Result<&str> {
        let target = name
            .or(self.default_microphone.as_deref())
            .context("No default microphone. Connect an input or turn Mic off.")?;
        self.microphones
            .iter()
            .find(|device| device.name == target)
            .map(|dev| dev.name.as_str())
            .context("The selected microphone is unavailable")
    }

    pub fn monitor(&self, name: Option<&str>) -> Result<&str> {
        let target = name
            .or(self.default_playback.as_deref())
            .context("No default playback device")?;
        self.playback
            .iter()
            .find(|device| device.name == target)
            .and_then(|device| device.monitor_source.as_deref())
            .context("The selected playback device has no available monitor")
    }
}

fn list(kind: &str) -> Result<Vec<AudioDevice>> {
    let output = Command::new("pactl")
        .args(["--format=json", "list", kind])
        .output()
        .context("Run pactl to list audio devices")?;
    ensure!(
        output.status.success(),
        "Could not read audio devices from the desktop audio server"
    );
    serde_json::from_slice(&output.stdout).context("Read audio devices")
}

fn default_name(command: &str) -> Option<String> {
    let output = Command::new("pactl").arg(command).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8(output.stdout).ok()?;
    Some(name.trim().to_owned()).filter(|name| !name.is_empty())
}

/// Measure one live stream for 400 ms. This opens only the explicitly selected source.
pub fn measure_audio(device: &str, gain_db: i32, muted: bool) -> Result<f64> {
    use gst::prelude::*;
    gst::init()?;
    let pipe = gst::parse::launch(
        "pulsesrc name=input ! audioconvert ! volume name=gain ! level interval=100000000 ! fakesink",
    )?.downcast::<gst::Pipeline>().map_err(|_| anyhow::anyhow!("Invalid meter pipeline"))?;
    pipe.by_name("input")
        .unwrap()
        .set_property("device", device);
    let gain = pipe.by_name("gain").unwrap();
    gain.set_property("volume", gain_multiplier(gain_db));
    gain.set_property("mute", muted);
    let result = (|| {
        pipe.set_state(gst::State::Playing)?;
        let bus = pipe.bus().unwrap();
        let start = std::time::Instant::now();
        let mut messages = 0;
        let mut peak = -100.0_f64;
        while start.elapsed() < std::time::Duration::from_secs(3) {
            let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(100)) else {
                continue;
            };
            if let gst::MessageView::Error(err) = msg.view() {
                return Err(err.error().into());
            }
            if let Some(level) = msg.structure().filter(|s| s.name() == "level") {
                let peaks = level.get::<gst::glib::ValueArray>("peak")?;
                for value in peaks.iter() {
                    peak = peak.max(value.get::<f64>()?);
                }
                messages += 1;
                if messages >= 4 {
                    return Ok(peak);
                }
            }
        }
        anyhow::bail!("The selected device did not produce audio samples")
    })();
    let _ = pipe.set_state(gst::State::Null);
    result
}

pub(crate) fn gain_multiplier(gain_db: i32) -> f64 {
    10.0_f64.powf(f64::from(gain_db.clamp(-24, 18)) / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires SNAPCTL_TEST_MIC to name a live input with a test tone"]
    fn meters_a_live_named_microphone() -> Result<()> {
        let name = std::env::var("SNAPCTL_TEST_MIC")?;
        let devices = AudioInventory::query()?;
        let source = devices.microphone(Some(&name))?;
        let peak = measure_audio(source, 0, false)?;
        println!("Input peak: {peak:.1} dBFS");
        ensure!(
            (-40.0..-3.0).contains(&peak),
            "expected a tone at a safe level"
        );
        let adjusted = measure_audio(source, 6, false)?;
        ensure!((adjusted - peak - 6.0).abs() < 0.5, "gain was not applied");
        let muted = measure_audio(source, 6, true)?;
        ensure!(muted <= -60., "mute did not silence the input");
        Ok(())
    }
}
