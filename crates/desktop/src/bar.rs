use crate::icons;
use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, Stateful, Window as GpuiWindow, div,
    prelude::*, px, rgb,
};
use snapctl_capture::{Audio, Request, Source};
use std::{path::PathBuf, time::SystemTime};

const ACCENT: u32 = 0xe5484d;
const TEXT: u32 = 0xe8eaed;
const MUTED: u32 = 0x9aa0a7;
const BORDER: u32 = 0x26292e;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Screenshot,
    Record,
    Hide,
    Display,
    Window,
    Region,
    Silent,
    Mic,
    System,
    #[cfg(target_os = "linux")]
    Both,
    #[cfg(target_os = "linux")]
    Input,
    Start,
}

use Control::*;

const CONTROLS: &[Control] = &[
    Screenshot,
    Record,
    Hide,
    Display,
    Window,
    Region,
    Silent,
    Mic,
    System,
    #[cfg(target_os = "linux")]
    Both,
    #[cfg(target_os = "linux")]
    Input,
    Start,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Choices {
    recording: bool,
    sources: [Source; 2],
    audio: Audio,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            recording: false,
            sources: [Source::Window; 2],
            audio: Audio::Off,
        }
    }
}

impl Choices {
    fn request(self) -> Request {
        Request {
            source: self.sources[self.recording as usize],
            audio: if self.recording {
                self.audio
            } else {
                Audio::Off
            },
            seconds: self.recording.then_some(60),
            force_copy: false,
        }
    }

    fn select(&mut self, button: Control) {
        let source = &mut self.sources[self.recording as usize];
        match button {
            Screenshot => self.recording = false,
            Record => self.recording = true,
            Display => *source = Source::Display,
            Window => *source = Source::Window,
            Region => *source = Source::CenterRegion,
            Silent => self.audio = Audio::Off,
            Mic => self.audio = Audio::Microphone,
            System => self.audio = Audio::System,
            #[cfg(target_os = "linux")]
            Both => self.audio = Audio::Both,
            #[cfg(target_os = "linux")]
            Input => (),
            Hide | Start => (),
        }
    }
}

pub struct CaptureBar {
    root: FocusHandle,
    focus: Vec<FocusHandle>,
    choices: Choices,
    previous: Choices,
    busy: bool,
    message: Option<String>,
    #[cfg(target_os = "linux")]
    portal: std::sync::Arc<std::sync::Mutex<snapctl_capture::PreviousSource>>,
}

impl CaptureBar {
    pub fn new(window: &mut GpuiWindow, cx: &mut Context<Self>) -> Self {
        let root = cx.focus_handle();
        window.focus(&root, cx);
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            if view.upgrade().is_some_and(|bar| bar.read(cx).busy) {
                return false;
            }
            #[cfg(target_os = "linux")]
            if cx
                .try_global::<crate::tray::TrayState>()
                .is_some_and(|state| state.0)
            {
                _window.minimize_window();
                return false;
            }
            true
        });
        Self {
            root,
            focus: (0..CONTROLS.len())
                .map(|i| cx.focus_handle().tab_index(i as isize + 1).tab_stop(true))
                .collect(),
            choices: Choices::default(),
            previous: Choices::default(),
            busy: false,
            message: None,
            #[cfg(target_os = "linux")]
            portal: Default::default(),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn start_from_tray(
        &mut self,
        recording: bool,
        window: &mut GpuiWindow,
        cx: &mut Context<Self>,
    ) {
        if !self.busy {
            self.choices.recording = recording;
            self.activate_with_restore(Start, window, cx, true);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    #[cfg(target_os = "linux")]
    pub fn show_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message = Some(message);
        cx.notify();
    }

    fn activate(&mut self, button: Control, window: &mut GpuiWindow, cx: &mut Context<Self>) {
        self.activate_with_restore(button, window, cx, false);
    }

    fn activate_with_restore(
        &mut self,
        button: Control,
        window: &mut GpuiWindow,
        cx: &mut Context<Self>,
        _restore: bool,
    ) {
        if button == Hide {
            window.minimize_window();
            return;
        }
        if self.busy {
            return;
        }
        #[cfg(target_os = "linux")]
        if button == Input {
            cx.defer(crate::audio_settings::open);
            return;
        }
        self.message = None;
        if button == Start {
            self.previous = self.choices;
            let req = self.choices.request();
            self.busy = true;
            window.focus(&self.root, cx);
            self.message = Some(
                if req.seconds.is_some() {
                    match req.audio {
                        Audio::Off => "Record 60 seconds · audio off",
                        Audio::Microphone => "Record 60 seconds · microphone",
                        Audio::System => "Record 60 seconds · system audio",
                        #[cfg(target_os = "linux")]
                        Audio::Both => "Record 60 seconds · microphone and system audio",
                    }
                } else {
                    "Choose a source in the system picker. Esc cancels."
                }
                .into(),
            );
            #[cfg(target_os = "linux")]
            let devices = cx
                .global::<crate::audio_settings::AudioSettings>()
                .devices();
            #[cfg(target_os = "linux")]
            let portal = std::sync::Arc::clone(&self.portal);
            let worker = cx.background_executor().spawn(async move {
                #[cfg(target_os = "linux")]
                let mut previous = portal
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Source grant lock failed"))?;
                #[cfg(target_os = "linux")]
                if !_restore {
                    previous.forget();
                }
                save(
                    req,
                    #[cfg(target_os = "linux")]
                    (devices, &mut previous),
                )
            });
            cx.spawn(async move |this, cx| {
                let result = worker.await;
                let _ = this.update(cx, |bar, cx| {
                    bar.busy = false;
                    bar.message = Some(match result {
                        Ok(path) => format!("Saved to {}", path.display()),
                        Err(err) => {
                            eprintln!("{err:#}");
                            format!("{err}")
                        }
                    });
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.choices.select(button);
            window.focus(&self.focus[button as usize], cx);
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut GpuiWindow, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        match key.key.as_str() {
            "tab" if key.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "escape" if !self.busy => {
                self.choices = self.previous;
                self.message = Some("Selection cancelled".into());
                window.focus(&self.root, cx);
                cx.notify();
            }
            "enter" | "space" if !event.is_held => {
                let button = self
                    .focus
                    .iter()
                    .position(|f| f.is_focused(window))
                    .map(|index| CONTROLS[index])
                    .unwrap_or(Start);
                self.activate(button, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn button(&self, control: Control, cx: &mut Context<Self>) -> Stateful<Div> {
        let req = self.choices.request();
        let (label, glyph, selected) = match control {
            Screenshot => ("Screenshot", Some(icons::CAMERA), !self.choices.recording),
            Record => ("Record", Some(icons::VIDEO), self.choices.recording),
            Display => (
                "Display",
                Some(icons::DISPLAY),
                req.source == Source::Display,
            ),
            Window => ("Window", Some(icons::WINDOW), req.source == Source::Window),
            Region => (
                "Region",
                Some(icons::REGION),
                req.source == Source::CenterRegion,
            ),
            Silent => ("Off", None, req.audio == Audio::Off),
            Mic => ("Mic", None, req.audio == Audio::Microphone),
            System => ("System", None, req.audio == Audio::System),
            #[cfg(target_os = "linux")]
            Both => ("Both", None, req.audio == Audio::Both),
            #[cfg(target_os = "linux")]
            Input => ("Devices", None, false),
            Hide => ("Hide", None, false),
            Start if self.busy => ("In progress…", None, false),
            Start if self.choices.recording => ("Record 60 s", None, false),
            Start => ("Capture PNG", None, false),
        };
        let disabled = self.busy && control != Hide;
        let primary = control == Start && !disabled;
        let color = if primary {
            0x0b0c0d
        } else if selected {
            TEXT
        } else {
            MUTED
        };
        let fill = match (primary, selected, control) {
            (true, _, _) => ACCENT,
            (_, true, _) => 0x301c20,
            (_, _, Hide) => 0x131619,
            _ => 0x1a1e22,
        };
        div()
            .id(("choice", control as usize))
            .track_focus(&self.focus[control as usize])
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .h(px(34.))
            .px(px(12.))
            .rounded(px(4.))
            .border_1()
            .when(matches!(control, Display | Window | Region), |s| {
                s.flex_1().h(px(48.))
            })
            .when(control == Start, |s| {
                s.w(px(132.)).font_weight(FontWeight::SEMIBOLD)
            })
            .bg(rgb(fill))
            .border_color(rgb(if selected { ACCENT } else { fill }))
            .text_color(rgb(color))
            .when(disabled, |s| s.opacity(0.55))
            .when(!disabled, |s| {
                s.cursor_pointer().hover(move |s| {
                    s.bg(rgb(if primary {
                        0xf46468
                    } else if selected {
                        0x412329
                    } else {
                        0x26292e
                    }))
                })
            })
            .focus_visible(|s| s.border_color(rgb(TEXT)))
            .on_click(cx.listener(move |bar, _, window, cx| bar.activate(control, window, cx)))
            .when_some(glyph, |s, glyph| {
                s.child(icons::icon(glyph, if selected { ACCENT } else { color }))
            })
            .child(label)
    }
}

impl Render for CaptureBar {
    fn render(&mut self, _: &mut GpuiWindow, cx: &mut Context<Self>) -> impl IntoElement {
        let request = self.choices.request();
        let hint = match request.source {
            Source::CenterRegion => {
                "Captures the center half of the selected display on each axis."
            }
            Source::Window => "Choose one window in the system picker.",
            _ => "Choose a display in the system picker.",
        };
        let row = || div().flex().items_center().gap_2();
        div()
            .track_focus(&self.root)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x101214))
            .text_color(rgb(TEXT))
            .font_family("IBM Plex Sans")
            .text_size(px(14.))
            .child(
                row()
                    .justify_between()
                    .px_4()
                    .h(px(56.))
                    .bg(rgb(0x131619))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(
                        row()
                            .child(self.button(Screenshot, cx))
                            .child(self.button(Record, cx)),
                    )
                    .child(self.button(Hide, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .justify_between()
                    .p_4()
                    .child(
                        row().children([Display, Window, Region].map(|btn| self.button(btn, cx))),
                    )
                    .child(
                        row()
                            .justify_between()
                            .child(
                                row()
                                    .text_color(rgb(MUTED))
                                    .when(self.choices.recording, |s| {
                                        s.child("Audio").children(
                                            [
                                                Silent,
                                                Mic,
                                                System,
                                                #[cfg(target_os = "linux")]
                                                Both,
                                                #[cfg(target_os = "linux")]
                                                Input,
                                            ]
                                            .map(|btn| self.button(btn, cx)),
                                        )
                                    })
                                    .when(!self.choices.recording, |s| {
                                        s.child("PNG  ·  Lossless image")
                                    }),
                            )
                            .child(self.button(Start, cx)),
                    )
                    .child(
                        div()
                            .h(px(36.))
                            .text_color(rgb(MUTED))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .overflow_hidden()
                            .child(self.message.clone().unwrap_or_else(|| hint.into())),
                    ),
            )
    }
}

pub fn capture_folder() -> PathBuf {
    std::env::var_os("SNAPCTL_OUTPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("captures"))
}

fn save(
    request: Request,
    #[cfg(target_os = "linux")] options: (
        snapctl_capture::audio::AudioDevices,
        &mut snapctl_capture::PreviousSource,
    ),
) -> anyhow::Result<PathBuf> {
    let folder = capture_folder();
    std::fs::create_dir_all(&folder)?;
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();
    let path = folder.join(format!("Snapctl-{timestamp}.{}", request.extension()));
    #[cfg(target_os = "linux")]
    request.capture_linux(&path, Some(options.1), options.0)?;
    #[cfg(not(target_os = "linux"))]
    request.capture(&path)?;
    Ok(path)
}

/// Exercise real tab stops after the initial render and again once the audio row exists.
pub fn smoke_controls(recording: bool, window: &mut GpuiWindow, cx: &mut gpui::App) {
    let bar = window.root::<CaptureBar>().flatten().unwrap();
    let press = |key: &str, window: &mut GpuiWindow, cx: &mut gpui::App| {
        assert!(
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx),
            "unhandled {key}"
        );
    };
    let order: &[Control] = if recording {
        &[Hide, Display, Window, Region, Silent, Mic]
    } else {
        &[Screenshot, Record]
    };
    for &control in order {
        press("tab", window, cx);
        assert!(
            bar.read(cx).focus[control as usize].is_focused(window),
            "expected {control:?}"
        );
    }
    press("enter", window, cx);
    assert!(bar.read(cx).choices.recording);
    if recording {
        assert_eq!(bar.read(cx).choices.audio, Audio::Microphone);
        press("shift-tab", window, cx);
        assert!(bar.read(cx).focus[Silent as usize].is_focused(window));
        press("escape", window, cx);
        assert_eq!(bar.read(cx).choices, Choices::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_modes_never_record_audio_for_a_still() {
        let mut settings = Choices::default();
        settings.select(Region);
        settings.select(Record);
        assert_eq!(settings.request().audio, Audio::Off);
        settings.select(Display);
        settings.select(Mic);
        settings.select(Screenshot);
        let shot = settings.request();
        assert_eq!(
            (shot.source, shot.audio, shot.seconds),
            (Source::CenterRegion, Audio::Off, None)
        );
        settings.select(Record);
        let clip = settings.request();
        assert_eq!(
            (clip.source, clip.audio, clip.seconds),
            (Source::Display, Audio::Microphone, Some(60))
        );
    }
}
