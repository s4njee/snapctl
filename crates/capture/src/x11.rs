//! Native window and display selection for X11 sessions.
use crate::{
    Source,
    session_control::{CaptureCancelled, SessionControl},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::{Once, mpsc},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{
        randr,
        xproto::{Atom, AtomEnum, ConnectionExt, MapState, Window, WindowClass},
    },
    rust_connection::RustConnection,
};

#[link(name = "X11")]
unsafe extern "C" {
    fn XInitThreads() -> std::ffi::c_int;
}

/// Call at process startup before opening or rendering any X11 windows.
pub fn initialize() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Xlib requires this before ximagesrc runs on a background thread.
        unsafe { XInitThreads() };
    });
}

pub(crate) fn desktop_session() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
        && match std::env::var("XDG_SESSION_TYPE").as_deref() {
            Ok("x11") => true,
            Ok("wayland") => false,
            _ => std::env::var_os("WAYLAND_DISPLAY").is_none_or(|value| value.is_empty()),
        }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Window(Window, u16, u16),
    Monitor {
        root: Window,
        name: Atom,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
}

impl Target {
    pub(crate) fn pipeline(&self, include_cursor: bool, fps: u32) -> String {
        let area = match *self {
            Self::Window(id, _, _) => format!("xid={id}"),
            Self::Monitor {
                root,
                x,
                y,
                width,
                height,
                ..
            } => format!(
                "xid={root} startx={x} starty={y} endx={} endy={}",
                u32::from(x) + u32::from(width) - 1,
                u32::from(y) + u32::from(height) - 1
            ),
        };
        format!(
            "ximagesrc {area} show-pointer={include_cursor} use-damage=false name=source ! video/x-raw,framerate={fps}/1 ! identity"
        )
    }
}

pub struct Prompt {
    pub labels: Vec<String>,
    pub reply: mpsc::Sender<usize>,
}

pub(crate) struct Desktop {
    conn: RustConnection,
    root: Window,
}

impl Desktop {
    pub(crate) fn connect() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None).context("Connect to the X11 desktop")?;
        let root = conn.setup().roots[screen].root;
        Ok(Self { conn, root })
    }

    pub(crate) fn window(&self, id: Window) -> Result<Target> {
        let attributes = self.conn.get_window_attributes(id)?.reply()?;
        ensure!(
            attributes.map_state == MapState::VIEWABLE
                && attributes.class == WindowClass::INPUT_OUTPUT,
            "The selected X11 window is no longer visible"
        );
        let geometry = self.conn.get_geometry(id)?.reply()?;
        ensure!(
            geometry.root == self.root && geometry.width > 0 && geometry.height > 0,
            "The selected X11 window is outside this screen"
        );
        Ok(Target::Window(id, geometry.width, geometry.height))
    }

    fn atom(&self, name: &[u8]) -> Result<Atom> {
        Ok(self.conn.intern_atom(false, name)?.reply()?.atom)
    }

    fn windows(&self) -> Result<Vec<(Target, String)>> {
        let stack = self
            .conn
            .get_property(
                false,
                self.root,
                self.atom(b"_NET_CLIENT_LIST_STACKING")?,
                AtomEnum::WINDOW,
                0,
                8192,
            )?
            .reply()?;
        let mut ids = match stack.value32() {
            Some(values) => values.collect::<Vec<_>>(),
            None => self.conn.query_tree(self.root)?.reply()?.children,
        };
        ids.reverse();
        let pid = self.atom(b"_NET_WM_PID")?;
        let utf8 = self.atom(b"UTF8_STRING")?;
        let name = self.atom(b"_NET_WM_NAME")?;
        let mut entries = Vec::new();
        for id in ids {
            let Ok(target) = self.window(id) else {
                continue;
            };
            let owner = self
                .conn
                .get_property(false, id, pid, AtomEnum::CARDINAL, 0, 1)?
                .reply();
            if owner.ok().and_then(|item| item.value32()?.next()) == Some(std::process::id()) {
                continue;
            }
            let title = self
                .conn
                .get_property(false, id, name, utf8, 0, 256)?
                .reply()
                .ok()
                .filter(|value| !value.value.is_empty())
                .or_else(|| {
                    self.conn
                        .get_property(false, id, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                        .ok()?
                        .reply()
                        .ok()
                });
            let Some(title) = title else {
                continue;
            };
            let title = String::from_utf8_lossy(&title.value)
                .chars()
                .filter(|ch| !ch.is_control())
                .take(140)
                .collect::<String>();
            if !title.trim().is_empty() {
                entries.push((target, title));
            }
        }
        Ok(entries)
    }

    fn monitors(&self) -> Result<Vec<(Target, String)>> {
        let root = self.conn.get_geometry(self.root)?.reply()?;
        let monitors = randr::get_monitors(&self.conn, self.root, true)
            .ok()
            .and_then(|request| request.reply().ok());
        let mut entries = Vec::new();
        if let Some(monitors) = monitors {
            for monitor in monitors.monitors {
                let (Ok(x), Ok(y)) = (u16::try_from(monitor.x), u16::try_from(monitor.y)) else {
                    continue;
                };
                let width = monitor.width;
                let height = monitor.height;
                if width == 0
                    || height == 0
                    || x.saturating_add(width) > root.width
                    || y.saturating_add(height) > root.height
                {
                    continue;
                }
                let name = self.conn.get_atom_name(monitor.name)?.reply()?;
                let label = format!(
                    "{} · {width} × {height}",
                    String::from_utf8_lossy(&name.name)
                );
                entries.push((
                    Target::Monitor {
                        root: self.root,
                        name: monitor.name,
                        x,
                        y,
                        width,
                        height,
                    },
                    label,
                ));
            }
        }
        if entries.is_empty() {
            entries.push((
                Target::Monitor {
                    root: self.root,
                    name: x11rb::NONE,
                    x: 0,
                    y: 0,
                    width: root.width,
                    height: root.height,
                },
                format!("Entire X11 desktop · {} × {}", root.width, root.height),
            ));
        }
        Ok(entries)
    }

    pub(crate) fn available(&self, target: &Target) -> bool {
        match target {
            Target::Window(id, ..) => self.window(*id).is_ok_and(|current| current == *target),
            Target::Monitor { .. } => self
                .monitors()
                .is_ok_and(|monitors| monitors.iter().any(|(current, _)| current == target)),
        }
    }

    pub(crate) fn choose(
        &self,
        source: Source,
        prompt: async_channel::Sender<Prompt>,
        control: Option<&SessionControl>,
    ) -> Result<Target> {
        let mut entries = Vec::new();
        if matches!(source, Source::Display | Source::Region) {
            entries.extend(self.monitors()?);
        }
        if matches!(source, Source::Window | Source::Region) {
            entries.extend(self.windows()?);
        }
        ensure!(
            !entries.is_empty(),
            "No visible windows are available on the X11 desktop"
        );
        let (targets, labels) = entries.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let (reply, selected) = mpsc::channel();
        prompt
            .send_blocking(Prompt { labels, reply })
            .map_err(|_| CaptureCancelled)?;
        let index = loop {
            if control.is_some_and(SessionControl::stopped) {
                return Err(CaptureCancelled.into());
            }
            match selected.recv_timeout(Duration::from_millis(50)) {
                Ok(index) => break index,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CaptureCancelled.into()),
            }
        };
        let target = targets
            .into_iter()
            .nth(index)
            .context("Unknown X11 source")?;
        ensure!(
            self.available(&target),
            "The selected X11 source changed. Open the picker again."
        );
        Ok(target)
    }
}
