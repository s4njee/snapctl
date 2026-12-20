use crate::theme::{self, Palette};
use anyhow::Context as _;
use gpui::{
    App, Bounds, Context, Div, FocusHandle, Global, KeyDownEvent, Role, SharedString, Stateful,
    Window, WindowBounds, WindowOptions, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use snapctl_capture::audio::{AudioDevices, AudioInventory, TrackLayout, measure_audio};
use std::{io::Write, path::PathBuf, time::Duration};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    device: Option<String>,
    playback: Option<String>,
    gain_db: i32,
    muted: bool,
    tracks: TrackLayout,
}

impl Global for AudioSettings {}

impl AudioSettings {
    fn path() -> anyhow::Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .context("No configuration directory")?;
        Ok(config.join("snapctl/microphone.json"))
    }

    pub fn load() -> Self {
        let result = Self::path().and_then(|path| match std::fs::read(path) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        });
        result.unwrap_or_else(|err| {
            eprintln!("Snapctl microphone settings: {err:#}");
            Self::default()
        })
    }

    fn save(&self) -> anyhow::Result<()> {
        let path = Self::path()?;
        self.save_to(&path)
    }

    fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let dir = path.parent().context("No configuration parent")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn devices(&self) -> AudioDevices {
        AudioDevices {
            microphone: self.device.clone(),
            microphone_gain_db: self.gain_db,
            microphone_muted: self.muted,
            playback: self.playback.clone(),
            tracks: self.tracks,
        }
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn toggle_mute(&mut self) -> anyhow::Result<()> {
        self.muted = !self.muted;
        self.save()
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum DeviceKind {
    #[default]
    Mic,
    Playback,
}

impl DeviceKind {
    fn selected(self, settings: &AudioSettings) -> &Option<String> {
        match self {
            Self::Mic => &settings.device,
            Self::Playback => &settings.playback,
        }
    }

    fn set(self, settings: &mut AudioSettings, device: Option<String>) {
        match self {
            Self::Mic => settings.device = device,
            Self::Playback => settings.playback = device,
        }
    }
}

struct InputWindow {
    focus: FocusHandle,
    kind: DeviceKind,
    inventory: Option<AudioInventory>,
    feedback: Option<String>,
    peak: Option<f64>,
    testing: bool,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<InputWindow>())
    {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let dimensions = theme::window_size(cx, 460., 380.);
    let bounds = Bounds::centered(None, dimensions, cx);
    if let Err(err) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Audio Devices");
            cx.new(|cx| InputWindow::new(window, cx))
        },
    ) {
        eprintln!("Open microphone settings: {err:#}");
    }
}

impl InputWindow {
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.spawn(async |view, cx| {
            loop {
                let worker = cx
                    .background_executor()
                    .spawn(async { AudioInventory::query() });
                let result = worker.await;
                let updated = view.update(cx, |panel, cx| {
                    match result {
                        Ok(inventory) => panel.inventory = Some(inventory),
                        Err(error) => {
                            panel.inventory = None;
                            panel.feedback = Some(error.to_string());
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        })
        .detach();
        Self {
            focus,
            kind: DeviceKind::Mic,
            inventory: None,
            feedback: None,
            peak: None,
            testing: false,
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut AudioSettings)) {
        let mut microphone = cx.global::<AudioSettings>().clone();
        let before = microphone.clone();
        change(&mut microphone);
        if microphone.muted != before.muted || microphone.device != before.device {
            cx.defer(crate::bar::update_microphone_mute);
        }
        self.peak = None;
        self.feedback = match microphone.save() {
            Ok(()) => None,
            Err(error) => Some(format!("Could not save settings. {error}")),
        };
        cx.set_global(microphone);
        cx.notify();
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        if self.testing {
            return;
        }
        let microphone = cx.global::<AudioSettings>().clone();
        self.peak = None;
        self.feedback = None;
        self.testing = true;
        let kind = self.kind;
        let worker = cx.background_executor().spawn(async move {
            let inventory = AudioInventory::query()?;
            match kind {
                DeviceKind::Mic => measure_audio(
                    inventory.microphone(microphone.device.as_deref())?,
                    microphone.gain_db,
                    microphone.muted,
                ),
                DeviceKind::Playback => {
                    measure_audio(inventory.monitor(microphone.playback.as_deref())?, 0, false)
                }
            }
        });
        cx.spawn(async move |view, cx| {
            let result = worker.await;
            let _ = view.update(cx, |panel, cx| {
                panel.testing = false;
                if panel.kind == kind {
                    match result {
                        Ok(peak) => panel.peak = Some(peak),
                        Err(error) => panel.feedback = Some(error.to_string()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for InputWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let microphone = cx.global::<AudioSettings>().clone();
        let kind = self.kind;
        let selected = kind.selected(&microphone);
        let mut devices = div()
            .id("audio-device-list")
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .overflow_y_scroll()
            .child(button(
                "default",
                "Follow default",
                selected.is_none(),
                cx,
                move |panel, cx| panel.change(cx, |settings| kind.set(settings, None)),
            ));
        if let Some(inventory) = &self.inventory {
            let (entries, available) = match kind {
                DeviceKind::Mic => (
                    &inventory.microphones,
                    inventory.microphone(selected.as_deref()).is_ok(),
                ),
                DeviceKind::Playback => (
                    &inventory.playback,
                    inventory.monitor(selected.as_deref()).is_ok(),
                ),
            };
            for (index, device) in entries.iter().enumerate() {
                let name = device.name.clone();
                let duplicate = entries
                    .iter()
                    .filter(|other| other.description == device.description)
                    .count()
                    > 1;
                let label = if duplicate {
                    format!("{} · {}", device.description, name)
                } else {
                    device.description.clone()
                };
                devices = devices.child(button(
                    ("device", index),
                    label,
                    selected.as_ref() == Some(&name),
                    cx,
                    move |panel, cx| {
                        panel.change(cx, |settings| kind.set(settings, Some(name.clone())))
                    },
                ));
            }
            if !available {
                devices = devices.child(
                    div()
                        .text_color(palette.warning)
                        .child("Selected device unavailable"),
                );
            }
        }
        let peak = self.peak.unwrap_or(-60.);
        let width = ((peak + 60.) / 60.).clamp(0., 1.) as f32 * 260.;
        let clipping = peak >= -0.1;
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child(
                div().flex().gap_2().children(
                    [
                        (DeviceKind::Mic, "Microphone"),
                        (DeviceKind::Playback, "Playback"),
                    ]
                    .map(|(tab, title)| {
                        button(title, title, kind == tab, cx, move |panel, cx| {
                            panel.kind = tab;
                            panel.peak = None;
                            panel.feedback = None;
                            cx.notify();
                        })
                    }),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child("When recording both")
                    .children(
                        [
                            (TrackLayout::Mix, "Mix"),
                            (TrackLayout::Separate, "Separate tracks"),
                        ]
                        .map(|(layout, label)| {
                            button(
                                label,
                                label,
                                microphone.tracks == layout,
                                cx,
                                move |panel, cx| {
                                    panel.change(cx, |settings| settings.tracks = layout);
                                },
                            )
                        }),
                    ),
            )
            .child(devices)
            .when(kind == DeviceKind::Mic, |body| {
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(button("down", "−6 dB", false, cx, |panel, cx| {
                            panel.change(cx, |mic| mic.gain_db = (mic.gain_db - 6).max(-24));
                        }))
                        .child(format!("Gain {:+} dB", microphone.gain_db))
                        .child(button("up", "+6 dB", false, cx, |panel, cx| {
                            panel.change(cx, |mic| mic.gain_db = (mic.gain_db + 6).min(18));
                        }))
                        .child(button(
                            "muted",
                            if microphone.muted { "Muted" } else { "Mute" },
                            microphone.muted,
                            cx,
                            |panel, cx| panel.change(cx, |mic| mic.muted = !mic.muted),
                        )),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(button(
                        "test",
                        if self.testing {
                            "Testing…"
                        } else {
                            "Test input"
                        },
                        false,
                        cx,
                        InputWindow::test,
                    ))
                    .child(
                        div()
                            .w(palette.px(260.))
                            .h(palette.px(8.))
                            .rounded(px(3.))
                            .bg(palette.track)
                            .child(div().w(palette.px(width)).h_full().rounded(px(3.)).bg(
                                if clipping {
                                    palette.error
                                } else {
                                    palette.success
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .min_h(palette.px(20.))
                    .text_color(if clipping {
                        palette.warning
                    } else {
                        palette.muted
                    })
                    .child(self.feedback.clone().unwrap_or_else(|| match self.peak {
                        Some(_) if clipping => "Clipping. Lower the input gain.".into(),
                        Some(db) => format!("Peak {:.1} dBFS", db.max(-100.)),
                        None => String::new(),
                    })),
            )
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &Context<InputWindow>,
    apply: impl Fn(&mut InputWindow, &mut Context<InputWindow>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let label = label.into();
    let click = apply.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_selected(selected)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .rounded(px(3.))
        .px_3()
        .py_2()
        .bg(if selected {
            palette.selected()
        } else {
            palette.elevated
        })
        .hover(|style| style.bg(palette.control_hover))
        .focus(|style| style.border_1().border_color(palette.focus))
        .on_click(cx.listener(move |panel, _, _, cx| click(panel, cx)))
        .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                apply(panel, cx);
                cx.stop_propagation();
            }
        }))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_input_identity_gain_and_mute() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("microphone.json");
        let first = AudioSettings {
            device: Some("alsa_input.usb-test".into()),
            gain_db: 6,
            muted: true,
            tracks: TrackLayout::Separate,
            playback: Some("alsa_output.test".into()),
        };
        first.save_to(&path)?;
        let loaded: AudioSettings = serde_json::from_slice(&std::fs::read(path)?)?;
        let devices = loaded.devices();
        assert_eq!(devices.microphone.as_deref(), Some("alsa_input.usb-test"));
        assert_eq!(devices.microphone_gain_db, 6);
        assert!(devices.microphone_muted);
        assert_eq!(devices.playback.as_deref(), Some("alsa_output.test"));
        Ok(())
    }
}
