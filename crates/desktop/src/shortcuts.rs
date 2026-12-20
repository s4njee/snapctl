use crate::{
    bar::CaptureCommand,
    theme::{self, Palette},
};
use anyhow::{Context as _, Result};
use ashpd::{
    desktop::{
        Session,
        global_shortcuts::{
            Activated, Deactivated, GlobalShortcuts, NewShortcut, Shortcut, ShortcutsChanged,
        },
    },
    zbus::Connection,
};
use async_channel::{Receiver, Sender};
use futures_lite::{StreamExt, future};
use gpui::{
    App, AsyncApp, Bounds, Context, Div, FocusHandle, Global, KeyDownEvent, Render, Role, Stateful,
    Window, WindowBounds, WindowOptions, div, prelude::*, px,
};
use std::{
    collections::HashSet,
    io::{ErrorKind, Write},
    path::PathBuf,
};

const APP_ID: &str = "io.github.s4njee.snapctl";

struct Action {
    id: &'static str,
    description: &'static str,
    suggestion: &'static str,
    command: CaptureCommand,
}

const ACTIONS: [Action; 4] = [
    Action {
        id: "screenshot",
        description: "Take screenshot",
        suggestion: "CTRL+SHIFT+F8",
        command: CaptureCommand::Screenshot,
    },
    Action {
        id: "record",
        description: "Start or stop recording",
        suggestion: "CTRL+SHIFT+F9",
        command: CaptureCommand::ToggleRecording,
    },
    Action {
        id: "pause",
        description: "Pause or resume recording",
        suggestion: "CTRL+SHIFT+F10",
        command: CaptureCommand::Pause,
    },
    Action {
        id: "mute",
        description: "Toggle microphone mute",
        suggestion: "CTRL+SHIFT+F11",
        command: CaptureCommand::MuteMicrophone,
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Binding {
    Unassigned,
    Assigned(String),
    Conflict(String),
}

fn bindings(shortcuts: &[Shortcut]) -> [Binding; 4] {
    describe(
        shortcuts
            .iter()
            .map(|shortcut| (shortcut.id(), shortcut.trigger_description())),
    )
}

fn describe<'a>(triggers: impl IntoIterator<Item = (&'a str, &'a str)>) -> [Binding; 4] {
    let mut by_action = [""; 4];
    for (id, trigger) in triggers {
        if let Some(index) = ACTIONS.iter().position(|action| action.id == id) {
            by_action[index] = trigger.trim();
        }
    }
    by_action.map(|trigger| {
        if trigger.is_empty() {
            Binding::Unassigned
        } else if by_action
            .iter()
            .filter(|other| other.eq_ignore_ascii_case(trigger))
            .count()
            > 1
        {
            Binding::Conflict(trigger.into())
        } else {
            Binding::Assigned(trigger.into())
        }
    })
}

enum State {
    Off(Option<String>),
    Waiting,
    Active {
        version: u32,
        bindings: [Binding; 4],
        notice: Option<String>,
    },
}

#[derive(Clone, Copy)]
enum Command {
    Enable,
    Configure,
    Disable,
}

struct Shortcuts {
    state: State,
    send: Sender<Command>,
}

impl Global for Shortcuts {}

pub fn install(cx: &mut App) {
    let (send, receive) = async_channel::bounded(4);
    cx.set_global(Shortcuts {
        state: State::Off(None),
        send,
    });
    cx.spawn(async move |cx| {
        let restore = preference_path().is_ok_and(|path| path.is_file());
        run(receive, restore, cx).await;
    })
    .detach();
}

fn publish(cx: &mut AsyncApp, state: State) {
    cx.update(|cx| {
        cx.global_mut::<Shortcuts>().state = state;
        cx.refresh_windows();
    });
}

async fn run(receive: Receiver<Command>, mut reconnect: bool, cx: &mut AsyncApp) {
    loop {
        if !reconnect && !matches!(receive.recv().await, Ok(Command::Enable)) {
            if receive.is_closed() {
                return;
            }
            continue;
        }
        publish(cx, State::Waiting);
        reconnect = match open_session(&receive, cx).await {
            Ok(End::Rebind) => true,
            Ok(End::Disabled) => {
                publish(
                    cx,
                    State::Off(store_enabled(false).err().map(|error| {
                        format!("Could not remember that shortcuts are off. {error}")
                    })),
                );
                false
            }
            Ok(End::Closed) => {
                publish(
                    cx,
                    State::Off(Some(
                        "The desktop ended the shortcut session. Enable shortcuts to reconnect."
                            .into(),
                    )),
                );
                false
            }
            Ok(End::Exit) => return,
            Err(error) => {
                let message = match error.downcast_ref::<ashpd::Error>() {
                    Some(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        "The shortcut request was canceled or declined.".into()
                    }
                    Some(ashpd::Error::PortalNotFound(_)) => {
                        "This desktop does not offer the Global Shortcuts portal.".into()
                    }
                    _ => format!("Could not enable global shortcuts. {error:#}"),
                };
                publish(cx, State::Off(Some(message)));
                false
            }
        };
    }
}

enum End {
    Disabled,
    Closed,
    Rebind,
    Exit,
}

async fn open_session(receive: &Receiver<Command>, cx: &mut AsyncApp) -> Result<End> {
    // A dedicated connection lets the host register its identity before any
    // other portal calls identify this peer as an anonymous application.
    let connection = Connection::session().await?;
    if !ashpd::is_sandboxed() {
        ensure_desktop_entry().context("Prepare Snapctl’s desktop entry")?;
        ashpd::register_host_app_with_connection(connection.clone(), APP_ID.try_into()?)
            .await
            .context("Register Snapctl with the desktop portal")?;
    }
    let portal = GlobalShortcuts::with_connection(connection).await?;
    let session = portal.create_session(Default::default()).await?;
    let result = listen(&portal, &session, receive, cx).await;
    if !matches!(result, Ok(End::Closed)) {
        let _ = session.close().await;
    }
    result
}

enum Event {
    Command(Result<Command, async_channel::RecvError>),
    Activated(Option<Activated>),
    Released(Option<Deactivated>),
    Changed(Option<ShortcutsChanged>),
    Closed,
}

async fn listen(
    portal: &GlobalShortcuts,
    session: &Session<GlobalShortcuts>,
    receive: &Receiver<Command>,
    cx: &mut AsyncApp,
) -> Result<End> {
    let session_path = serde_json::to_value(session)?;
    let session_path = session_path
        .as_str()
        .context("Invalid shortcut session path")?;
    let version = portal.version();
    let activated = portal.receive_activated().await?;
    let released = portal.receive_deactivated().await?;
    let changed = portal.receive_shortcuts_changed().await?;
    let closed = session.receive_closed().await?;
    let owner = portal.receive_owner_changed().await?;
    futures_lite::pin!(activated, released, changed, closed, owner);
    let requested = ACTIONS.each_ref().map(|action| {
        NewShortcut::new(action.id, action.description).preferred_trigger(action.suggestion)
    });
    let request = portal
        .bind_shortcuts(session, &requested, None, Default::default())
        .await?;
    let mut current = bindings(request.response()?.shortcuts());
    let notice = store_enabled(true)
        .err()
        .map(|error| format!("Could not remember shortcut settings. {error}"));
    publish(
        cx,
        State::Active {
            version,
            bindings: current.clone(),
            notice,
        },
    );
    let mut pressed = HashSet::new();
    loop {
        let event = future::race(
            future::race(async { Event::Command(receive.recv().await) }, async {
                future::race(
                    async {
                        closed.next().await;
                    },
                    async {
                        owner.next().await;
                    },
                )
                .await;
                Event::Closed
            }),
            future::race(
                async { Event::Changed(changed.next().await) },
                future::race(async { Event::Activated(activated.next().await) }, async {
                    Event::Released(released.next().await)
                }),
            ),
        )
        .await;
        match event {
            Event::Command(Ok(Command::Disable)) => return Ok(End::Disabled),
            Event::Command(Err(_)) => return Ok(End::Exit),
            Event::Command(Ok(Command::Configure)) if version < 2 => return Ok(End::Rebind),
            Event::Command(Ok(Command::Configure)) => {
                if let Err(error) = portal
                    .configure_shortcuts(session, None, Default::default())
                    .await
                {
                    publish(
                        cx,
                        State::Active {
                            version,
                            bindings: current.clone(),
                            notice: Some(format!(
                                "Could not open desktop shortcut settings. {error}"
                            )),
                        },
                    );
                }
            }
            Event::Changed(Some(change)) if change.session_handle().as_str() == session_path => {
                current = bindings(change.shortcuts());
                pressed.clear();
                publish(
                    cx,
                    State::Active {
                        version,
                        bindings: current.clone(),
                        notice: None,
                    },
                );
            }
            Event::Activated(Some(event)) if event.session_handle().as_str() == session_path => {
                if let Some((index, action)) = ACTIONS
                    .iter()
                    .enumerate()
                    .find(|(_, action)| action.id == event.shortcut_id())
                    && matches!(current[index], Binding::Assigned(_))
                    && pressed.insert(action.id)
                {
                    cx.update(|cx| action.command.dispatch(cx));
                }
            }
            Event::Released(Some(event)) if event.session_handle().as_str() == session_path => {
                pressed.remove(event.shortcut_id());
            }
            Event::Closed
            | Event::Activated(None)
            | Event::Released(None)
            | Event::Changed(None) => return Ok(End::Closed),
            _ => {}
        }
    }
}

fn xdg_home(variable: &str, fallback: &str) -> Result<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(fallback)))
        .context("No user directory")
}

fn preference_path() -> Result<PathBuf> {
    Ok(xdg_home("XDG_CONFIG_HOME", ".config")?.join("snapctl/global-shortcuts"))
}

fn store_enabled(enabled: bool) -> Result<()> {
    let path = preference_path()?;
    if enabled {
        std::fs::create_dir_all(path.parent().context("No settings directory")?)?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
    } else if let Err(error) = std::fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

fn ensure_desktop_entry() -> Result<()> {
    let name = format!("{APP_ID}.desktop");
    let user = xdg_home("XDG_DATA_HOME", ".local/share")?.join("applications");
    let system = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let destination = user.join(&name);
    if destination.is_file()
        || std::env::split_paths(&system)
            .any(|path| path.join("applications").join(&name).is_file())
    {
        return Ok(());
    }
    let executable = crate::tray::desktop_exec(&std::env::current_exe()?)?;
    std::fs::create_dir_all(&user)?;
    let mut staged = tempfile::NamedTempFile::new_in(user)?;
    writeln!(
        staged,
        "[Desktop Entry]\nType=Application\nName=Snapctl\nIcon=camera-photo\nExec=\"{executable}\"\nTerminal=false\nNoDisplay=true"
    )?;
    staged.flush()?;
    match staged.persist_noclobber(destination) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

struct Panel {
    focus: FocusHandle,
}

pub fn open(cx: &mut App) {
    if cx.try_global::<Shortcuts>().is_none() {
        return;
    }
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Panel>())
    {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let bounds = Bounds::centered(None, theme::window_size(cx, 500., 330.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some(APP_ID.into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Keyboard Shortcuts");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Panel { focus }
            })
        },
    ) {
        eprintln!("Open keyboard shortcuts. {error:#}");
    }
}

fn send(command: Command, cx: &mut App) {
    let shortcuts = cx.global_mut::<Shortcuts>();
    if shortcuts.send.try_send(command).is_ok()
        && matches!(command, Command::Enable | Command::Disable)
    {
        shortcuts.state = State::Waiting;
        cx.refresh_windows();
    }
}

fn button(label: &'static str, command: Command, palette: Palette) -> Stateful<Div> {
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .border_1()
        .border_color(palette.border)
        .rounded(px(3.))
        .bg(palette.elevated)
        .hover(|style| style.bg(palette.control_hover))
        .focus(|style| style.border_color(palette.focus))
        .px_3()
        .py_2()
        .on_click(move |_, _, cx| send(command, cx))
        .on_key_down(move |event, _, cx| {
            if !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                send(command, cx);
                cx.stop_propagation();
            }
        })
        .child(label)
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let state = &cx.global::<Shortcuts>().state;
        let mut panel = div()
            .id("global-shortcuts")
            .track_focus(&self.focus)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap_3()
            .p_4()
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .bg(palette.app)
            .text_color(palette.text);
        for (index, action) in ACTIONS.iter().enumerate() {
            let (trigger, color) = match state {
                State::Active { bindings, .. } => match &bindings[index] {
                    Binding::Assigned(text) => (text.clone(), palette.text),
                    Binding::Conflict(text) => (format!("Conflict · {text}"), palette.error),
                    Binding::Unassigned => ("Unassigned".into(), palette.warning),
                },
                _ => ("Off".into(), palette.muted),
            };
            panel = panel.child(
                div()
                    .flex()
                    .justify_between()
                    .gap_2()
                    .rounded(px(3.))
                    .p_2()
                    .bg(palette.panel)
                    .child(action.description)
                    .child(div().text_color(color).child(trigger)),
            );
        }
        let mut actions = div().flex().flex_wrap().gap_2();
        let notice = match state {
            State::Off(notice) => {
                actions = actions.child(button("Enable shortcuts", Command::Enable, palette));
                notice.clone().unwrap_or_else(|| {
                    "The capture bar and tray are available while shortcuts are off.".into()
                })
            }
            State::Waiting => "Waiting for the desktop portal…".into(),
            State::Active {
                version,
                bindings,
                notice,
            } => {
                actions = actions
                    .child(button(
                        if *version >= 2 {
                            "Configure shortcuts…"
                        } else {
                            "Request bindings again…"
                        },
                        Command::Configure,
                        palette,
                    ))
                    .child(button("Disable shortcuts", Command::Disable, palette));
                notice.clone().unwrap_or_else(|| {
                    if bindings.iter().all(|binding| matches!(binding, Binding::Assigned(_))) && *version >= 2 {
                        "Use Configure shortcuts to change key combinations in your desktop settings.".into()
                    } else if bindings.iter().all(|binding| matches!(binding, Binding::Assigned(_))) {
                        "Use Request bindings again to ask the desktop to configure different keys.".into()
                    } else {
                        "Choose unused keys for any unassigned or conflicting actions. The capture bar and tray are still available.".into()
                    }
                })
            }
        };
        panel.child(actions).child(
            div()
                .id("shortcut-status")
                .role(Role::Status)
                .text_color(palette.muted)
                .child(notice),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_results_distinguish_missing_conflicting_and_effective_bindings() {
        assert_eq!(
            describe([
                ("screenshot", "Ctrl+Shift+F8"),
                ("record", "ctrl+shift+f8"),
                ("pause", "  "),
                ("unknown", "F12")
            ]),
            [
                Binding::Conflict("Ctrl+Shift+F8".into()),
                Binding::Conflict("ctrl+shift+f8".into()),
                Binding::Unassigned,
                Binding::Unassigned
            ],
        );
        assert_eq!(
            describe([("screenshot", "Ctrl+Shift+F7")])[0],
            Binding::Assigned("Ctrl+Shift+F7".into()),
        );
    }
}
