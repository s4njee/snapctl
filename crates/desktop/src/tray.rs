use crate::{
    bar::{CaptureBar, CaptureCommand},
    show,
};
use anyhow::{Context as _, Result, ensure};
use async_channel::Sender;
use gpui::{App, Global};
use ksni::{
    MenuItem, OfflineReason, Tray, TrayMethods,
    menu::{CheckmarkItem, StandardItem},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct TrayState(pub bool);
impl Global for TrayState {}

#[derive(Clone, Copy)]
enum Command {
    Open,
    Capture(CaptureCommand),
    Recents,
    Export,
    ExportQueue,
    EditScreenshot,
    Diagnostics,
    Recovery,
    Appearance,
    Shortcuts,
    LaunchAtLogin(bool),
    Quit,
    Offline,
    Online,
}

struct CaptureTray {
    commands: Sender<Command>,
    launches_at_login: bool,
}

impl CaptureTray {
    fn send(&self, command: Command) {
        let _ = self.commands.try_send(command);
    }
}

impl Tray for CaptureTray {
    fn id(&self) -> String {
        "snapctl".into()
    }
    fn title(&self) -> String {
        "Snapctl".into()
    }
    fn icon_name(&self) -> String {
        "camera-photo".into()
    }

    fn activate(&mut self, _: i32, _: i32) {
        self.send(Command::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, command| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |tray: &mut Self| tray.send(command)),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Open Capture Bar", Command::Open),
            item(
                "Take Screenshot",
                Command::Capture(CaptureCommand::Screenshot),
            ),
            item(
                "Start Recording",
                Command::Capture(CaptureCommand::StartRecording),
            ),
            item("Pause or Resume", Command::Capture(CaptureCommand::Pause)),
            item("Stop Capture", Command::Capture(CaptureCommand::Stop)),
            item(
                "Toggle Microphone Mute",
                Command::Capture(CaptureCommand::MuteMicrophone),
            ),
            item("Recent Captures", Command::Recents),
            item("Export Recording…", Command::Export),
            item("Export Queue", Command::ExportQueue),
            item("Edit Screenshot…", Command::EditScreenshot),
            item("Diagnostics…", Command::Diagnostics),
            item("Recover Recordings", Command::Recovery),
            item("Appearance…", Command::Appearance),
            item("Keyboard Shortcuts…", Command::Shortcuts),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Launch at Login".into(),
                checked: self.launches_at_login,
                activate: Box::new(|tray: &mut Self| {
                    tray.send(Command::LaunchAtLogin(!tray.launches_at_login))
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            item("Quit Snapctl", Command::Quit),
        ]
    }

    fn watcher_online(&self) {
        self.send(Command::Online);
    }
    fn watcher_offline(&self, _: OfflineReason) -> bool {
        self.send(Command::Offline);
        true
    }
}

pub fn install(cx: &mut App, started_at_login: bool) {
    let (commands, receiver) = async_channel::bounded(16);
    cx.set_global(TrayState::default());
    cx.spawn(async move |cx| {
        let result = CaptureTray {
            commands,
            launches_at_login: autostart_path().is_ok_and(|path| path.is_file()),
        }
        .spawn()
        .await;
        let handle = match result {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("Snapctl tray unavailable. {err}");
                return;
            }
        };
        cx.update(|app| {
            app.set_global(TrayState(true));
            if started_at_login && let Some(window) = bar(app) {
                let _ = window.update(app, |_, window, _| window.minimize_window());
            }
        });
        while let Ok(command) = receiver.recv().await {
            if let Command::LaunchAtLogin(enabled) = command {
                match set_autostart(enabled) {
                    Ok(()) => {
                        handle.update(|tray| tray.launches_at_login = enabled).await;
                    }
                    Err(error) => cx.update(|app| {
                        show(app);
                        if let Some(window) = bar(app) {
                            let _ = window.update(app, |view, _, cx| {
                                view.show_error(format!("Launch at Login failed. {error}"), cx)
                            });
                        }
                    }),
                }
            } else {
                cx.update(|app| dispatch(app, command));
            }
        }
    })
    .detach();
}

fn bar(app: &App) -> Option<gpui::WindowHandle<CaptureBar>> {
    app.windows()
        .into_iter()
        .find_map(|window| window.downcast())
}

fn dispatch(app: &mut App, command: Command) {
    match command {
        Command::Open => show(app),
        Command::Capture(command) => command.dispatch(app),
        Command::Recents => crate::recents::open(app),
        Command::Export => crate::export_window::pick_source(app),
        Command::ExportQueue => crate::export_queue::open(app),
        Command::EditScreenshot => crate::markup::pick_source(app),
        Command::Diagnostics => crate::diagnostics_window::open(app),
        Command::Recovery => crate::recovery_window::open(app),
        Command::Appearance => crate::appearance::open(app),
        Command::Shortcuts => crate::shortcuts::open(app),
        Command::Quit => {
            if let Some(window) = bar(app) {
                let _ = window.update(app, |view, window, cx| view.request_quit(window, cx));
            } else {
                app.quit();
            }
        }
        Command::Offline => {
            app.set_global(TrayState(false));
            show(app);
        }
        Command::Online => app.set_global(TrayState(true)),
        Command::LaunchAtLogin(_) => {}
    }
}

fn autostart_path() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context("No configuration directory")?;
    Ok(config.join("autostart/io.github.s4njee.snapctl.desktop"))
}

fn set_autostart(enabled: bool) -> Result<()> {
    let path = autostart_path()?;
    if enabled {
        write_autostart(&path, &std::env::current_exe()?)
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn write_autostart(path: &Path, executable: &Path) -> Result<()> {
    let entry = desktop_exec(executable)?;
    let parent = path.parent().context("No autostart directory")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    write!(
        file,
        "[Desktop Entry]\nType=Application\nName=Snapctl\nIcon=camera-photo\nExec=\"{entry}\" --autostart\nTerminal=false\n"
    )?;
    file.flush()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn desktop_exec(executable: &Path) -> Result<String> {
    let executable = executable
        .to_str()
        .context("The executable path is not UTF-8")?;
    ensure!(
        !executable.chars().any(char::is_control),
        "Invalid executable path"
    );
    let mut entry = String::new();
    for character in executable.chars() {
        match character {
            '%' => entry.push_str("%%"),
            '\\' => entry.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                entry.push_str(r"\\");
                entry.push(character);
            }
            _ => entry.push(character),
        }
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_desktop_entry_with_quoted_command() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("entry.desktop");
        write_autostart(&path, Path::new("/home/user/Local Apps/100%/snapctl"))?;
        let entry = std::fs::read_to_string(path)?;
        assert!(entry.contains("Exec=\"/home/user/Local Apps/100%%/snapctl\" --autostart"));
        Ok(())
    }
}
