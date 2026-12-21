use crate::icons;
#[cfg(target_os = "linux")]
use crate::screenshot::{self, Destination, ImageClipboard, Settings as ScreenshotSettings};
use crate::theme::Palette;
use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, Role, Stateful, Window as GpuiWindow, div,
    prelude::*, px,
};
#[cfg(target_os = "linux")]
use snapctl_capture::session_control::{CaptureCancelled, Phase, SessionControl};
use snapctl_capture::{Audio, CaptureOutcome, Request, Source};
#[cfg(target_os = "linux")]
use snapctl_capture::{
    LinuxOptions, RecordingInterrupted,
    recording::{EncoderChoice, Preset},
};
use std::{path::PathBuf, time::SystemTime};

#[cfg(target_os = "linux")]
const DELAYS: [u64; 4] = [0, 3, 5, 10];

enum FinishedCapture {
    File(String),
    #[cfg(target_os = "linux")]
    Screenshot(screenshot::Delivery),
}

enum Notice {
    Info(String),
    Error(String),
    #[cfg(target_os = "linux")]
    Interrupted(RecordingInterrupted),
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub enum CaptureCommand {
    Screenshot,
    StartRecording,
    ToggleRecording,
    Pause,
    Stop,
    MuteMicrophone,
}

#[cfg(target_os = "linux")]
impl CaptureCommand {
    pub fn dispatch(self, cx: &mut gpui::App) {
        let find_bar = |cx: &gpui::App| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<CaptureBar>())
        };
        if matches!(self, Self::MuteMicrophone) {
            let error = cx
                .global_mut::<crate::audio_settings::AudioSettings>()
                .toggle_mute()
                .err();
            update_microphone_mute(cx);
            if let Some(error) = error
                && let Some(bar) = find_bar(cx)
            {
                let _ = bar.update(cx, |view, _, cx| {
                    view.show_error(format!("Could not remember microphone mute. {error}"), cx)
                });
            }
            return;
        }
        if find_bar(cx).is_none()
            && matches!(
                self,
                Self::Screenshot | Self::StartRecording | Self::ToggleRecording
            )
        {
            crate::show(cx);
        }
        if let Some(bar) = find_bar(cx) {
            let _ = bar.update(cx, |view, window, cx| match self {
                Self::Screenshot => view.start_from_command(false, window, cx),
                Self::ToggleRecording if view.busy && view.choices.recording => view.stop(),
                Self::StartRecording | Self::ToggleRecording => {
                    view.start_from_command(true, window, cx)
                }
                Self::Pause if view.choices.recording => view.toggle_pause(),
                Self::Stop => view.stop(),
                Self::Pause | Self::MuteMicrophone => {}
            });
        }
    }
}

#[cfg(target_os = "linux")]
pub fn update_microphone_mute(cx: &mut gpui::App) {
    let devices = cx
        .global::<crate::audio_settings::AudioSettings>()
        .devices();
    for bar in cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<CaptureBar>())
    {
        let _ = bar.update(cx, |bar, _, cx| {
            if let Some(control) = &bar.control {
                control.set_microphone_muted(devices.microphone_muted);
                control.set_microphone_device(devices.microphone.clone());
            }
            cx.notify();
        });
    }
    cx.refresh_windows();
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Screenshot,
    Record,
    Hide,
    #[cfg(target_os = "linux")]
    Delay,
    #[cfg(target_os = "linux")]
    Cursor,
    #[cfg(target_os = "linux")]
    Appearance,
    Display,
    Window,
    Region,
    Silent,
    Mic,
    System,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Both,
    #[cfg(target_os = "linux")]
    Input,
    #[cfg(target_os = "linux")]
    CopyShot,
    #[cfg(target_os = "linux")]
    SaveShot,
    #[cfg(target_os = "linux")]
    BothShot,
    #[cfg(target_os = "linux")]
    ShotFormat,
    #[cfg(target_os = "linux")]
    ShotOptions,
    #[cfg(target_os = "linux")]
    Mute,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Pause,
    Start,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    RecordingOptions,
    #[cfg(target_os = "linux")]
    UseSoftware,
    #[cfg(target_os = "linux")]
    TryCompatible,
    #[cfg(target_os = "linux")]
    RevealRecovery,
    #[cfg(target_os = "linux")]
    Recents,
}

use Control::*;

const CONTROLS: &[Control] = &[
    Screenshot,
    Record,
    Hide,
    #[cfg(target_os = "linux")]
    Delay,
    #[cfg(target_os = "linux")]
    Cursor,
    #[cfg(target_os = "linux")]
    Appearance,
    Display,
    Window,
    Region,
    Silent,
    Mic,
    System,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Both,
    #[cfg(target_os = "linux")]
    Input,
    #[cfg(target_os = "linux")]
    CopyShot,
    #[cfg(target_os = "linux")]
    SaveShot,
    #[cfg(target_os = "linux")]
    BothShot,
    #[cfg(target_os = "linux")]
    ShotFormat,
    #[cfg(target_os = "linux")]
    ShotOptions,
    #[cfg(target_os = "linux")]
    Mute,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Pause,
    Start,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    RecordingOptions,
    #[cfg(target_os = "linux")]
    UseSoftware,
    #[cfg(target_os = "linux")]
    TryCompatible,
    #[cfg(target_os = "linux")]
    RevealRecovery,
    #[cfg(target_os = "linux")]
    Recents,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Choices {
    recording: bool,
    sources: [Source; 2],
    audio: Audio,
    #[cfg(target_os = "linux")]
    include_cursor: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            recording: false,
            sources: [Source::Window; 2],
            audio: Audio::Off,
            #[cfg(target_os = "linux")]
            include_cursor: false,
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
            Region => *source = Source::Region,
            Silent => self.audio = Audio::Off,
            Mic => self.audio = Audio::Microphone,
            System => self.audio = Audio::System,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Both => self.audio = Audio::Both,
            #[cfg(target_os = "linux")]
            Cursor => self.include_cursor = !self.include_cursor,
            #[cfg(target_os = "linux")]
            Input | Delay | Mute | Pause | Appearance | CopyShot | SaveShot | BothShot
            | ShotFormat | ShotOptions | RecordingOptions | UseSoftware | TryCompatible
            | RevealRecovery | Recents => (),
            #[cfg(target_os = "macos")]
            Pause | RecordingOptions => (),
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
    message: Option<Notice>,
    #[cfg(target_os = "linux")]
    desktop: Option<snapctl_capture::DesktopCapabilities>,
    #[cfg(target_os = "linux")]
    portal: std::sync::Arc<std::sync::Mutex<snapctl_capture::PreviousSource>>,
    #[cfg(target_os = "linux")]
    control: Option<SessionControl>,
    #[cfg(target_os = "macos")]
    mac_control: Option<snapctl_capture::macos::Control>,
    #[cfg(target_os = "linux")]
    delay_index: usize,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    quit_after_capture: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    quit_prompt: bool,
}

impl CaptureBar {
    pub fn new(window: &mut GpuiWindow, cx: &mut Context<Self>) -> Self {
        let root = cx.focus_handle();
        window.focus(&root, cx);
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            #[cfg(target_os = "macos")]
            if cx.try_global::<crate::mac_menu::MacMenu>().is_some() {
                _window.minimize_window();
                return false;
            }
            if let Some(bar) = view.upgrade()
                && bar.read(cx).busy
            {
                #[cfg(target_os = "linux")]
                bar.update(cx, |bar, cx| bar.request_quit(_window, cx));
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
        #[cfg(target_os = "linux")]
        {
            let probe = cx
                .background_executor()
                .spawn(async { snapctl_capture::DesktopCapabilities::detect() });
            cx.spawn(async move |bar, cx| {
                let desktop = probe.await;
                let _ = bar.update(cx, |bar, cx| {
                    bar.desktop = Some(desktop);
                    cx.notify();
                });
            })
            .detach();
        }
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
            desktop: None,
            #[cfg(target_os = "linux")]
            portal: Default::default(),
            #[cfg(target_os = "linux")]
            control: None,
            #[cfg(target_os = "macos")]
            mac_control: None,
            #[cfg(target_os = "linux")]
            delay_index: 0,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            quit_after_capture: false,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            quit_prompt: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn start_from_command(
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
    pub fn toggle_pause(&self) {
        if let Some(session) = &self.control {
            session.toggle_pause();
        }
    }

    #[cfg(target_os = "linux")]
    pub fn stop(&self) {
        if let Some(session) = &self.control {
            session.stop();
        }
    }

    #[cfg(target_os = "linux")]
    fn change_screenshot_settings(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ScreenshotSettings),
    ) {
        let settings = cx.global_mut::<ScreenshotSettings>();
        change(settings);
        self.message = settings
            .save()
            .err()
            .map(|error| Notice::Error(format!("Could not remember screenshot settings. {error}")));
        cx.notify();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn request_quit(&mut self, window: &mut GpuiWindow, cx: &mut Context<Self>) {
        if !self.busy {
            cx.quit();
            return;
        }
        if self.quit_prompt || self.quit_after_capture {
            return;
        }
        self.quit_prompt = true;
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            "Stop the capture and quit?",
            Some("The current file will be saved."),
            &["Keep Capturing", "Stop and Quit"],
            cx,
        );
        cx.spawn(async move |view, cx| {
            let reply = confirmation.await;
            let _ = view.update(cx, |bar, cx| {
                bar.quit_prompt = false;
                if matches!(reply, Ok(1)) {
                    if !bar.busy {
                        cx.quit();
                    } else {
                        bar.quit_after_capture = true;
                        #[cfg(target_os = "linux")]
                        bar.stop();
                        #[cfg(target_os = "macos")]
                        bar.mac_stop(cx);
                    }
                }
            });
        })
        .detach();
    }

    #[cfg(target_os = "linux")]
    pub fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.message = Some(Notice::Error(message));
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    pub fn start_from_mac_menu(
        &mut self,
        recording: bool,
        window: &mut GpuiWindow,
        cx: &mut Context<Self>,
    ) {
        if !self.busy {
            self.choices.recording = recording;
            self.activate(Start, window, cx);
        }
    }

    #[cfg(target_os = "macos")]
    pub fn request_mac_microphone(&mut self, cx: &mut Context<Self>) {
        let worker = cx
            .background_executor()
            .spawn(async { snapctl_capture::macos::request_microphone_access() });
        cx.spawn(async move |bar, cx| {
            let result = worker.await;
            let _ = bar.update(cx, |bar, cx| {
                bar.message = Some(match result {
                    Ok(()) => Notice::Info("Microphone access granted".into()),
                    Err(error) => Notice::Error(error.to_string()),
                });
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    pub fn mac_pause(&self, cx: &mut Context<Self>) {
        if let Some(control) = &self.mac_control {
            control.toggle_pause();
            cx.notify();
        }
    }

    #[cfg(target_os = "macos")]
    pub fn mac_stop(&self, cx: &mut Context<Self>) {
        if let Some(control) = &self.mac_control {
            control.stop();
            cx.notify();
        }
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
        #[cfg(target_os = "linux")]
        if button == Mute {
            cx.defer(|cx| CaptureCommand::MuteMicrophone.dispatch(cx));
            return;
        }
        #[cfg(target_os = "linux")]
        if self.busy && button == Pause {
            self.toggle_pause();
            return;
        }
        #[cfg(target_os = "linux")]
        if self.busy && button == Start {
            self.stop();
            return;
        }
        #[cfg(target_os = "linux")]
        if button == UseSoftware {
            if let Some(control) = &self.control {
                control.accept_software();
            }
            return;
        }
        #[cfg(target_os = "linux")]
        if button == RevealRecovery {
            if let Some(Notice::Interrupted(error)) = &self.message
                && let Some(path) = &error.recovered
            {
                cx.reveal_path(path);
            }
            return;
        }
        #[cfg(target_os = "linux")]
        if button == Input {
            cx.defer(crate::audio_settings::open);
            return;
        }
        #[cfg(target_os = "macos")]
        if self.busy {
            match button {
                Start => self.mac_stop(cx),
                Pause => self.mac_pause(cx),
                _ => {}
            }
        }
        if self.busy {
            return;
        }
        #[cfg(target_os = "linux")]
        if button == Delay {
            self.delay_index = (self.delay_index + 1) % DELAYS.len();
            cx.notify();
            return;
        }
        #[cfg(target_os = "linux")]
        if button == Appearance {
            cx.defer(crate::appearance::open);
            return;
        }
        #[cfg(target_os = "linux")]
        match button {
            CopyShot | SaveShot | BothShot | ShotFormat => {
                self.change_screenshot_settings(cx, |settings| match button {
                    CopyShot => settings.destination = Destination::Copy,
                    SaveShot => settings.destination = Destination::Save,
                    BothShot => settings.destination = Destination::Both,
                    ShotFormat => settings.format = settings.format.next(),
                    _ => unreachable!(),
                });
                window.focus(&self.focus[button as usize], cx);
                return;
            }
            Recents => {
                cx.defer(crate::recents::open);
                return;
            }
            RecordingOptions => {
                cx.defer(crate::recording_options::open);
                return;
            }
            ShotOptions => {
                cx.defer(crate::screenshot_options::open);
                return;
            }
            _ => {}
        }
        #[cfg(target_os = "macos")]
        if button == RecordingOptions {
            cx.defer(crate::mac_settings::open);
            return;
        }
        self.message = None;
        #[cfg(target_os = "linux")]
        let compatible = button == TryCompatible;
        #[cfg(not(target_os = "linux"))]
        let compatible = false;
        if button == Start || compatible {
            if compatible {
                self.choices.recording = true;
            }
            self.previous = self.choices;
            let req = self.choices.request();
            self.busy = true;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if req.seconds.is_some() {
                cx.defer(|app| crate::export_queue::recording(true, app));
            }
            window.focus(&self.root, cx);
            self.message = Some(Notice::Info(
                if req.seconds.is_some() {
                    match req.audio {
                        Audio::Off => "Record 60 seconds · audio off",
                        Audio::Microphone => "Record 60 seconds · microphone",
                        Audio::System => "Record 60 seconds · system audio",
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        Audio::Both => "Record 60 seconds · microphone and system audio",
                    }
                } else {
                    "Choose a source in the system picker. Esc cancels."
                }
                .into(),
            ));
            #[cfg(target_os = "macos")]
            let mac_control = {
                let control = snapctl_capture::macos::Control::default();
                cx.defer(crate::mac_settings::close);
                self.mac_control = Some(control.clone());
                window.minimize_window();
                cx.spawn(async move |bar, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(80))
                            .await;
                        if !bar
                            .update(cx, |bar, cx| {
                                cx.notify();
                                bar.busy
                            })
                            .unwrap_or(false)
                        {
                            break;
                        }
                    }
                })
                .detach();
                control
            };
            #[cfg(target_os = "linux")]
            let control = {
                cx.defer(|cx| {
                    crate::screenshot_options::close(cx);
                    crate::recording_options::close(cx);
                    crate::screenshot_preview::close(cx);
                });
                let control =
                    SessionControl::new(std::time::Duration::from_secs(DELAYS[self.delay_index]));
                self.control = Some(control.clone());
                let monitored = control.clone();
                let minimize = req.source != Source::Window
                    && (req.seconds.is_none()
                        || cx
                            .try_global::<crate::tray::TrayState>()
                            .is_some_and(|state| state.0));
                if minimize {
                    window.minimize_window();
                }
                let view_window = window.window_handle();
                cx.spawn(async move |view, cx| {
                    let mut confirming = false;
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                        let active = view.update(cx, |bar, cx| {
                            let Some(current) = &bar.control else {
                                return false;
                            };
                            if !current.same_session(&monitored) {
                                return false;
                            }
                            cx.notify();
                            true
                        });
                        if !matches!(active, Ok(true)) {
                            break;
                        }
                        let pending = monitored.status().phase == Phase::ConfirmingSoftware;
                        if pending != confirming {
                            confirming = pending;
                            let _ = view_window.update(cx, |_, window, _| {
                                if pending {
                                    window.activate_window();
                                } else if minimize {
                                    window.minimize_window();
                                }
                            });
                        }
                    }
                })
                .detach();
                control
            };
            #[cfg(target_os = "linux")]
            let devices = cx
                .global::<crate::audio_settings::AudioSettings>()
                .devices();
            #[cfg(target_os = "linux")]
            let portal = std::sync::Arc::clone(&self.portal);
            #[cfg(target_os = "linux")]
            let include_cursor = self.choices.include_cursor;
            #[cfg(target_os = "linux")]
            let region_selector = if req.source == Source::Region
                || (req.seconds.is_some()
                    && cx
                        .global::<crate::recording_options::Settings>()
                        .0
                        .privacy_mask)
            {
                let (send, receive) = async_channel::bounded(1);
                let session = control.clone();
                cx.spawn(async move |bar, cx| {
                    while let Ok(prompt) = receive.recv().await {
                        let window =
                            match cx.update(|app| crate::region_selector::open(prompt, app)) {
                                Ok(window) => window,
                                Err(error) => {
                                    eprintln!("Open region selector. {error:#}");
                                    return;
                                }
                            };
                        loop {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(100))
                                .await;
                            let active = bar
                                .update(cx, |view, _| {
                                    view.control
                                        .as_ref()
                                        .is_some_and(|current| current.same_session(&session))
                                })
                                .unwrap_or(false);
                            let exists = window
                                .update(cx, |_, window, _| {
                                    if !active {
                                        window.remove_window();
                                    }
                                })
                                .is_ok();
                            if !active || !exists {
                                break;
                            }
                        }
                    }
                })
                .detach();
                Some(send)
            } else {
                None
            };
            #[cfg(target_os = "linux")]
            let x11_selector = {
                let (send, receive) = async_channel::bounded(1);
                let session = control.clone();
                cx.spawn(async move |bar, cx| {
                    let Ok(prompt) = receive.recv().await else {
                        return;
                    };
                    let Ok(window) = cx.update(|app| crate::x11_picker::open(prompt, app)) else {
                        return;
                    };
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                        let active = bar
                            .update(cx, |view, _| {
                                view.control
                                    .as_ref()
                                    .is_some_and(|current| current.same_session(&session))
                            })
                            .unwrap_or(false);
                        let exists = window
                            .update(cx, |_, window, _| {
                                if !active {
                                    window.remove_window();
                                }
                            })
                            .is_ok();
                        if !active || !exists {
                            break;
                        }
                    }
                })
                .detach();
                Some(send)
            };
            #[cfg(target_os = "linux")]
            let screenshot_settings = cx.global::<ScreenshotSettings>().clone();
            #[cfg(target_os = "linux")]
            let clipboard = cx.global::<ImageClipboard>().clone();
            #[cfg(target_os = "linux")]
            let recording = {
                let mut settings = cx.global::<crate::recording_options::Settings>().0.clone();
                if compatible {
                    Preset::Compatible.apply(&mut settings);
                    settings.container = snapctl_capture::recording::Container::Matroska;
                    if settings.encoder != EncoderChoice::Software {
                        settings.encoder = EncoderChoice::Auto;
                    }
                }
                settings
            };
            #[cfg(target_os = "macos")]
            let mac_settings = cx.global::<crate::mac_settings::Settings>().clone();
            let worker = cx.background_executor().spawn(async move {
                #[cfg(target_os = "linux")]
                let mut previous = portal
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Source grant lock failed"))?;
                #[cfg(target_os = "linux")]
                if !_restore {
                    previous.forget();
                }
                #[cfg(target_os = "linux")]
                let options = LinuxOptions {
                    previous: Some(&mut previous),
                    devices,
                    control: Some(control),
                    include_cursor,
                    region_selector,
                    x11_selector,
                    recording,
                };
                #[cfg(target_os = "linux")]
                if req.seconds.is_none() {
                    return screenshot::capture(req, options, &screenshot_settings, &clipboard)
                        .map(|delivery| {
                            if let Some(path) = delivery.saved_path() {
                                crate::history::remember(&path);
                            }
                            FinishedCapture::Screenshot(delivery)
                        });
                }
                let (path, outcome) = save(
                    req,
                    #[cfg(target_os = "linux")]
                    options,
                    #[cfg(target_os = "macos")]
                    snapctl_capture::macos::Options {
                        control: Some(&mac_control),
                        codec: mac_settings.codec,
                        microphone: mac_settings.microphone.as_deref(),
                    },
                )?;
                Ok::<_, anyhow::Error>(FinishedCapture::File(match outcome {
                    CaptureOutcome::SourceEnded => {
                        format!("Source closed. Saved to {}", path.display())
                    }
                    CaptureOutcome::Complete => format!("Saved to {}", path.display()),
                    #[cfg(target_os = "linux")]
                    CaptureOutcome::SafelyStopped(reason) => {
                        format!("{reason} Saved to {}", path.display())
                    }
                }))
            });
            cx.spawn(async move |this, cx| {
                let result = worker.await;
                let _ = this.update(cx, |bar, cx| {
                    bar.busy = false;
                    #[cfg(target_os = "linux")]
                    {
                        bar.control = None;
                        let quit = std::mem::take(&mut bar.quit_after_capture);
                        if quit
                            && result
                                .as_ref()
                                .map_or_else(|error| error.is::<CaptureCancelled>(), |_| true)
                        {
                            cx.quit();
                            return;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        bar.mac_control = None;
                        if std::mem::take(&mut bar.quit_after_capture)
                            && result.as_ref().map_or_else(
                                |error| error.is::<snapctl_capture::macos::Cancelled>(),
                                |_| true,
                            )
                        {
                            cx.quit();
                            return;
                        }
                        cx.defer(crate::show);
                    }
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if req.seconds.is_some() {
                        cx.defer(|app| crate::export_queue::recording(false, app));
                    }
                    bar.message = Some(match result {
                        #[cfg(target_os = "macos")]
                        Err(error) if error.is::<snapctl_capture::macos::Cancelled>() => {
                            Notice::Info("Selection cancelled".into())
                        }
                        Ok(FinishedCapture::File(message)) => Notice::Info(message),
                        #[cfg(target_os = "linux")]
                        Ok(FinishedCapture::Screenshot(delivery)) => {
                            let message = delivery.message();
                            let failed = delivery.failed();
                            cx.defer(move |cx| {
                                if let Err(error) = crate::screenshot_preview::open(delivery, cx) {
                                    eprintln!("Open screenshot preview. {error:#}");
                                }
                            });
                            if failed {
                                Notice::Error(message)
                            } else {
                                Notice::Info(message)
                            }
                        }
                        #[cfg(target_os = "linux")]
                        Err(err) if err.is::<CaptureCancelled>() => {
                            if req.seconds.is_none() && req.source != Source::Window {
                                cx.defer(crate::show);
                            }
                            Notice::Info("Selection cancelled".into())
                        }
                        #[cfg(target_os = "linux")]
                        Err(error) if error.is::<RecordingInterrupted>() => {
                            let interrupted = error
                                .downcast::<RecordingInterrupted>()
                                .expect("recording interruption");
                            eprintln!("{interrupted}");
                            cx.defer(crate::show);
                            Notice::Interrupted(interrupted)
                        }
                        Err(err) => {
                            eprintln!("{err:#}");
                            #[cfg(target_os = "linux")]
                            if req.seconds.is_none() && req.source != Source::Window {
                                cx.defer(crate::show);
                            }
                            Notice::Error(format!("{err}"))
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
            #[cfg(target_os = "linux")]
            "escape"
                if self.busy
                    && self.control.as_ref().is_some_and(|session| {
                        matches!(
                            session.status().phase,
                            Phase::Selecting
                                | Phase::CheckingEncoder
                                | Phase::ConfirmingSoftware
                                | Phase::Countdown
                        )
                    }) =>
            {
                self.stop()
            }
            "escape" if !self.busy => {
                self.choices = self.previous;
                self.message = Some(Notice::Info("Selection cancelled".into()));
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
        let palette = Palette::current(cx);
        let req = self.choices.request();
        #[cfg(target_os = "linux")]
        let screenshot = cx.global::<ScreenshotSettings>();
        let (label, glyph, selected) =
            match control {
                Screenshot => ("Screenshot", Some(icons::CAMERA), !self.choices.recording),
                Record => ("Record", Some(icons::VIDEO), self.choices.recording),
                Display => (
                    "Display",
                    Some(icons::DISPLAY),
                    req.source == Source::Display,
                ),
                Window => ("Window", Some(icons::WINDOW), req.source == Source::Window),
                Region => ("Region", Some(icons::REGION), req.source == Source::Region),
                Silent => ("Off", None, req.audio == Audio::Off),
                Mic => ("Mic", None, req.audio == Audio::Microphone),
                System => ("System", None, req.audio == Audio::System),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                Both => ("Both", None, req.audio == Audio::Both),
                #[cfg(target_os = "linux")]
                Input => ("Devices", None, false),
                #[cfg(target_os = "linux")]
                CopyShot => ("Copy", None, screenshot.destination == Destination::Copy),
                #[cfg(target_os = "linux")]
                SaveShot => ("Save", None, screenshot.destination == Destination::Save),
                #[cfg(target_os = "linux")]
                BothShot => ("Both", None, screenshot.destination == Destination::Both),
                #[cfg(target_os = "linux")]
                ShotFormat => (screenshot.format.label(), None, false),
                #[cfg(target_os = "linux")]
                ShotOptions => ("Options…", None, false),
                #[cfg(target_os = "linux")]
                UseSoftware => ("Use Software", None, false),
                #[cfg(target_os = "linux")]
                TryCompatible => ("New compatible recording", None, false),
                #[cfg(target_os = "linux")]
                RevealRecovery => ("Reveal segments", None, false),
                #[cfg(target_os = "linux")]
                Recents => ("Recents", None, false),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                RecordingOptions => ("Recording settings…", None, false),
                Hide => ("Hide", None, false),
                #[cfg(target_os = "linux")]
                Delay => (
                    ["No delay", "Delay 3 s", "Delay 5 s", "Delay 10 s"][self.delay_index],
                    None,
                    false,
                ),
                #[cfg(target_os = "linux")]
                Cursor => (
                    if self.choices.include_cursor {
                        "Cursor on"
                    } else {
                        "Cursor off"
                    },
                    None,
                    self.choices.include_cursor,
                ),
                #[cfg(target_os = "linux")]
                Appearance => ("Appearance", Some(icons::APPEARANCE), false),
                #[cfg(target_os = "linux")]
                Mute => {
                    let muted = cx.global::<crate::audio_settings::AudioSettings>().muted();
                    (if muted { "Unmute mic" } else { "Mute mic" }, None, muted)
                }
                #[cfg(target_os = "linux")]
                Pause => (
                    if self
                        .control
                        .as_ref()
                        .is_some_and(|session| session.status().phase == Phase::Paused)
                    {
                        "Resume"
                    } else {
                        "Pause"
                    },
                    None,
                    false,
                ),
                #[cfg(target_os = "linux")]
                Start if self.control.is_some() => (
                    match self.control.as_ref().unwrap().status().phase {
                        Phase::Selecting
                        | Phase::CheckingEncoder
                        | Phase::ConfirmingSoftware
                        | Phase::Countdown => "Cancel",
                        Phase::Recording if !self.choices.recording => "Cancel",
                        Phase::Recording | Phase::Paused => "Stop",
                        Phase::Finalizing => "Saving…",
                    },
                    None,
                    false,
                ),
                #[cfg(target_os = "macos")]
                Pause => (
                    if self.mac_control.as_ref().is_some_and(|control| {
                        control.phase() == snapctl_capture::macos::Phase::Paused
                    }) {
                        "Resume"
                    } else {
                        "Pause"
                    },
                    None,
                    false,
                ),
                #[cfg(target_os = "macos")]
                Start if self.mac_control.is_some() => (
                    match self.mac_control.as_ref().unwrap().phase() {
                        snapctl_capture::macos::Phase::Selecting => "Cancel",
                        snapctl_capture::macos::Phase::Recording
                        | snapctl_capture::macos::Phase::Paused => "Stop",
                        snapctl_capture::macos::Phase::Finalizing => "Saving…",
                    },
                    None,
                    false,
                ),
                Start if self.busy => ("In progress…", None, false),
                Start if self.choices.recording => ("Record", None, false),
                #[cfg(target_os = "linux")]
                Start => ("Capture", None, false),
                #[cfg(not(target_os = "linux"))]
                Start => ("Capture PNG", None, false),
            };
        let disabled = self.busy && control != Hide;
        #[cfg(target_os = "linux")]
        let disabled = self
            .control
            .as_ref()
            .map_or(disabled, |session| match control {
                Start => session.status().phase == Phase::Finalizing,
                Pause => {
                    session.status().privacy_locked
                        || !matches!(session.status().phase, Phase::Recording | Phase::Paused)
                }
                Mute | Input => false,
                UseSoftware => session.status().phase != Phase::ConfirmingSoftware,
                _ => disabled,
            });
        #[cfg(target_os = "macos")]
        let disabled = self.mac_control.as_ref().map_or(disabled, |session| {
            use snapctl_capture::macos::Phase;
            match control {
                Start => session.phase() == Phase::Finalizing,
                Pause => !matches!(session.phase(), Phase::Recording | Phase::Paused),
                _ => disabled,
            }
        });
        let primary = control == Start && !disabled;
        #[cfg(target_os = "linux")]
        let show_label = control != Appearance;
        #[cfg(not(target_os = "linux"))]
        let show_label = true;
        let color = if primary {
            palette.on_accent
        } else if selected {
            palette.text
        } else {
            palette.muted
        };
        let fill = match (primary, selected, control) {
            (true, _, _) => palette.accent,
            (_, true, _) => palette.selected(),
            (_, _, Hide) => palette.toolbar,
            _ => palette.elevated,
        };
        div()
            .id(("choice", control as usize))
            .role(Role::Button)
            .aria_label(label)
            .track_focus(&self.focus[control as usize])
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .h(palette.px(34.))
            .px(palette.px(12.))
            .rounded(px(3.))
            .border_1()
            .when(matches!(control, Display | Window | Region), |s| {
                s.flex_1().h(palette.px(48.))
            })
            .when(control == Start, |s| {
                s.w(palette.px(132.)).font_weight(FontWeight::SEMIBOLD)
            })
            .bg(fill)
            .border_color(if selected {
                palette.accent
            } else if palette.high_contrast {
                palette.border
            } else {
                fill
            })
            .text_color(color)
            .when(disabled, |s| s.opacity(0.55))
            .when(!disabled, |s| {
                s.cursor_pointer().hover(move |s| {
                    s.bg(if primary {
                        palette.accent.opacity(0.90)
                    } else if selected {
                        palette.accent.opacity(0.16)
                    } else {
                        palette.control_hover
                    })
                })
            })
            .focus(|s| s.border_color(palette.focus))
            .on_click(cx.listener(move |bar, _, window, cx| bar.activate(control, window, cx)))
            .when_some(glyph, |s, glyph| {
                s.child(icons::icon(
                    glyph,
                    if selected { palette.accent } else { color },
                    palette.px(17.),
                ))
            })
            .when(show_label, |s| s.child(label))
    }
}

impl Render for CaptureBar {
    fn render(&mut self, window: &mut GpuiWindow, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let request = self.choices.request();
        let hint = match request.source {
            #[cfg(target_os = "linux")]
            Source::Region => "Choose a window or display, then select an area in its preview.",
            #[cfg(not(target_os = "linux"))]
            Source::Region => "Center crop of the chosen display.",
            Source::Window => "Choose one window in the system picker.",
            _ => "Choose a display. Move controls to a different display or use Hide.",
        };
        #[cfg(target_os = "linux")]
        let hint = self.desktop.as_ref().map_or(hint, |desktop| {
            desktop.source_hint(request.source, self.choices.include_cursor)
        });
        #[cfg(target_os = "linux")]
        let active_status = self.control.as_ref().map(|session| {
            let status = session.status();
            let time = status.elapsed.as_secs();
            let audio = match request.audio {
                Audio::Off => "audio off",
                Audio::Microphone => "microphone",
                Audio::System => "system audio",
                Audio::Both => "microphone and system audio",
            };
            match status.phase {
                Phase::Selecting => (
                    "Choose a capture source.".into(),
                    icons::CLOCK,
                    palette.muted,
                    false,
                ),
                Phase::CheckingEncoder => (
                    "Checking encoder…".into(),
                    icons::CLOCK,
                    palette.muted,
                    false,
                ),
                Phase::ConfirmingSoftware => (
                    status
                        .software_offer
                        .as_deref()
                        .unwrap_or("Use software encoding?")
                        .to_owned(),
                    icons::ERROR,
                    palette.warning,
                    false,
                ),
                Phase::Countdown => (
                    format!(
                        "Starting in {} s{}",
                        status.remaining.as_secs_f64().ceil() as u64,
                        status
                            .recording_path
                            .as_ref()
                            .map_or_else(String::new, |path| format!(" · {path}")),
                    ),
                    icons::CLOCK,
                    palette.warning,
                    false,
                ),
                Phase::Recording if !self.choices.recording => (
                    "Capturing screenshot…".into(),
                    icons::CAMERA,
                    palette.accent,
                    false,
                ),
                Phase::Paused if status.privacy_locked => (
                    "Privacy mask needs a new source size. Stop to save the masked recording."
                        .into(),
                    icons::PAUSED,
                    palette.warning,
                    false,
                ),
                Phase::Recording | Phase::Paused if status.microphone_unavailable => (
                    format!(
                        "{} {:02}:{:02} · Microphone unavailable. Recording silence.",
                        if status.phase == Phase::Paused {
                            "Paused"
                        } else {
                            "Recording"
                        },
                        time / 60,
                        time % 60
                    ),
                    icons::ERROR,
                    palette.warning,
                    false,
                ),
                Phase::Recording if status.overloaded => (
                    format!(
                        "Recording {:02}:{:02} · Capture overloaded · video frames may be lost",
                        time / 60,
                        time % 60
                    ),
                    icons::ERROR,
                    palette.warning,
                    false,
                ),
                Phase::Recording => {
                    let ink = if palette.reduced_motion {
                        palette.error
                    } else {
                        let cycle =
                            (status.elapsed.as_secs_f32() * std::f32::consts::TAU / 1.6).cos();
                        palette.error.opacity(0.82 + 0.18 * cycle)
                    };
                    (
                        format!(
                            "Recording {:02}:{:02} · {audio}{}",
                            time / 60,
                            time % 60,
                            status
                                .transfer
                                .map_or_else(String::new, |transfer| format!(" · {transfer}"))
                        ),
                        icons::RECORDING,
                        ink,
                        true,
                    )
                }
                Phase::Paused => (
                    format!("Paused {:02}:{:02} · {audio}", time / 60, time % 60),
                    icons::PAUSED,
                    palette.warning,
                    true,
                ),
                Phase::Finalizing => (
                    status.storage_warning.map_or_else(
                        || "Finishing the capture…".into(),
                        |reason| format!("{reason} Saving the recording…"),
                    ),
                    icons::CLOCK,
                    palette.muted,
                    false,
                ),
            }
        });
        #[cfg(target_os = "macos")]
        let active_status = self.mac_control.as_ref().map(|control| {
            use snapctl_capture::macos::Phase;
            let (label, glyph) = match control.phase() {
                Phase::Selecting => ("Choose a source in the macOS picker", icons::CLOCK),
                Phase::Recording => ("Recording", icons::RECORDING),
                Phase::Paused => ("Recording paused", icons::CLOCK),
                Phase::Finalizing => ("Saving capture…", icons::CLOCK),
            };
            (label.into(), glyph, palette.accent, false)
        });
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let active_status = self.busy.then(|| {
            (
                "Capture in progress…".into(),
                if self.choices.recording {
                    icons::RECORDING
                } else {
                    icons::CLOCK
                },
                palette.accent,
                false,
            )
        });
        let (message, glyph, ink, timed) = active_status.unwrap_or_else(|| match &self.message {
            Some(Notice::Info(text)) => (text.clone(), icons::READY, palette.muted, false),
            Some(Notice::Error(text)) => {
                (format!("Error. {text}"), icons::ERROR, palette.error, false)
            }
            #[cfg(target_os = "linux")]
            Some(Notice::Interrupted(error)) => {
                let message = if error.recovered.is_some() {
                    format!(
                        "Recording interrupted. {} saved segment{}.",
                        error.fragment_count,
                        if error.fragment_count == 1 { "" } else { "s" }
                    )
                } else {
                    error.to_string()
                };
                (message, icons::ERROR, palette.error, false)
            }
            None => (
                format!("Ready · {hint}"),
                icons::READY,
                palette.muted,
                false,
            ),
        });
        #[cfg(target_os = "linux")]
        let confirming = self
            .control
            .as_ref()
            .is_some_and(|session| session.status().phase == Phase::ConfirmingSoftware);
        let row = || div().flex().items_center().gap_2();
        div()
            .track_focus(&self.root)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child(
                row()
                    .justify_between()
                    .px_4()
                    .h(palette.px(56.))
                    .bg(palette.toolbar)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        row()
                            .child(self.button(Screenshot, cx))
                            .child(self.button(Record, cx)),
                    )
                    .child(row().child(self.button(Hide, cx)).when(
                        cfg!(target_os = "linux"),
                        |row| {
                            #[cfg(target_os = "linux")]
                            {
                                row.child(self.button(Delay, cx))
                                    .child(self.button(Cursor, cx))
                                    .child(self.button(Appearance, cx))
                            }
                            #[cfg(not(target_os = "linux"))]
                            {
                                row
                            }
                        },
                    )),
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
                                    .text_color(palette.muted)
                                    .when(self.choices.recording && !self.busy, |s| {
                                        s.child("Audio").children(
                                            [
                                                Silent,
                                                Mic,
                                                System,
                                                #[cfg(any(
                                                    target_os = "linux",
                                                    target_os = "macos"
                                                ))]
                                                Both,
                                                #[cfg(target_os = "linux")]
                                                Input,
                                                #[cfg(target_os = "macos")]
                                                RecordingOptions,
                                            ]
                                            .map(|btn| self.button(btn, cx)),
                                        )
                                    })
                                    .when(!self.choices.recording && !self.busy, |s| {
                                        #[cfg(target_os = "linux")]
                                        {
                                            s.children(
                                                [
                                                    CopyShot,
                                                    SaveShot,
                                                    BothShot,
                                                    ShotFormat,
                                                    ShotOptions,
                                                ]
                                                .map(|btn| self.button(btn, cx)),
                                            )
                                        }
                                        #[cfg(not(target_os = "linux"))]
                                        {
                                            s.child("PNG  ·  Lossless image")
                                        }
                                    }),
                            )
                            .child(
                                row()
                                    .when(self.busy, |row| {
                                        #[cfg(target_os = "macos")]
                                        let row = row.when(self.choices.recording, |row| {
                                            row.child(self.button(Pause, cx))
                                        });
                                        #[cfg(target_os = "linux")]
                                        {
                                            if confirming {
                                                return row.child(self.button(UseSoftware, cx));
                                            }
                                            if self.choices.recording {
                                                return row
                                                    .when(
                                                        matches!(
                                                            request.audio,
                                                            Audio::Microphone | Audio::Both
                                                        ),
                                                        |row| {
                                                            row.child(self.button(Input, cx))
                                                                .child(self.button(Mute, cx))
                                                        },
                                                    )
                                                    .child(self.button(Pause, cx));
                                            }
                                        }
                                        row
                                    })
                                    .child(self.button(Start, cx)),
                            ),
                    )
                    .child(
                        div()
                            .id("capture-status")
                            .role(Role::Status)
                            .flex()
                            .items_start()
                            .gap_2()
                            .h(palette.px(36.))
                            .text_color(if glyph == icons::ERROR {
                                palette.error
                            } else {
                                palette.muted
                            })
                            .text_size(palette.px(13.))
                            .line_height(palette.px(18.))
                            .overflow_hidden()
                            .child(div().flex_shrink_0().child(icons::icon(
                                glyph,
                                ink,
                                palette.px(17.),
                            )))
                            .child(
                                div()
                                    .min_w_0()
                                    .when(timed, |text| text.font_family("IBM Plex Mono"))
                                    .child(message),
                            )
                            .map(|status| {
                                #[cfg(target_os = "linux")]
                                let status = match &self.message {
                                    Some(Notice::Interrupted(error))
                                        if !self.busy
                                            && (error.recovered.is_some()
                                                || error.offer_compatible) =>
                                    {
                                        status.justify_between().child(
                                            row()
                                                .flex_shrink_0()
                                                .when(error.recovered.is_some(), |row| {
                                                    row.child(self.button(RevealRecovery, cx))
                                                })
                                                .when(error.offer_compatible, |row| {
                                                    row.child(self.button(TryCompatible, cx))
                                                }),
                                        )
                                    }
                                    _ => status.when(!self.busy, |status| {
                                        status.justify_between().child(
                                            row()
                                                .flex_shrink_0()
                                                .when(self.choices.recording, |row| {
                                                    row.child(self.button(RecordingOptions, cx))
                                                })
                                                .child(self.button(Recents, cx)),
                                        )
                                    }),
                                };
                                status
                            }),
                    ),
            )
    }
}

pub fn capture_folder() -> PathBuf {
    std::env::var_os("SNAPCTL_OUTPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            #[cfg(target_os = "macos")]
            if let Some(home) = std::env::var_os("HOME") {
                return PathBuf::from(home).join("Movies/Snapctl");
            }
            PathBuf::from("captures")
        })
}

fn save(
    request: Request,
    #[cfg(target_os = "linux")] options: LinuxOptions<'_>,
    #[cfg(target_os = "macos")] options: snapctl_capture::macos::Options<'_>,
) -> anyhow::Result<(PathBuf, CaptureOutcome)> {
    let folder = capture_folder();
    std::fs::create_dir_all(&folder)?;
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();
    #[cfg(target_os = "linux")]
    let extension = options.recording.container.extension();
    #[cfg(not(target_os = "linux"))]
    let extension = request.extension();
    let path = folder.join(format!("Snapctl-{timestamp}.{extension}"));
    #[cfg(target_os = "linux")]
    let outcome = {
        let result = request.capture_linux(&path, options)?;
        crate::history::remember(&path);
        result
    };
    #[cfg(not(target_os = "linux"))]
    let outcome = {
        #[cfg(target_os = "macos")]
        request.capture_macos(&path, options)?;
        #[cfg(not(target_os = "macos"))]
        request.capture(&path)?;
        CaptureOutcome::Complete
    };
    Ok((path, outcome))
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
        &[
            Hide,
            #[cfg(target_os = "linux")]
            Delay,
            #[cfg(target_os = "linux")]
            Cursor,
            #[cfg(target_os = "linux")]
            Appearance,
            Display,
            Window,
            Region,
            Silent,
            Mic,
        ]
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
            (Source::Region, Audio::Off, None)
        );
        settings.select(Record);
        let clip = settings.request();
        assert_eq!(
            (clip.source, clip.audio, clip.seconds),
            (Source::Display, Audio::Microphone, Some(60))
        );
    }
}
