use crate::{bar::CaptureBar, show};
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
    Screenshot,
    Record,
    Recents,
    Appearance,
    Pause,
    Stop,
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
            item("Take Screenshot", Command::Screenshot),
            item("Start Recording", Command::Record),
            item("Pause or Resume", Command::Pause),
            item("Stop Capture", Command::Stop),
            item("Recent Captures", Command::Recents),
            item("Appearance…", Command::Appearance),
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
                                view.show_message(format!("Launch at Login failed. {error}"), cx)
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
        Command::Screenshot | Command::Record => {
            if bar(app).is_none() {
                show(app);
            }
            if let Some(window) = bar(app) {
                let recording = matches!(command, Command::Record);
                let _ = window.update(app, |view, window, cx| {
                    view.start_from_tray(recording, window, cx)
                });
            }
        }
        Command::Recents => crate::recents::open(app),
        Command::Appearance => crate::appearance::open(app),
        Command::Pause | Command::Stop => {
            if let Some(window) = bar(app) {
                let _ = window.update(app, |view, _, _| {
                    if matches!(command, Command::Pause) {
                        view.toggle_pause();
                    } else {
                        view.stop();
                    }
                });
            }
        }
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
