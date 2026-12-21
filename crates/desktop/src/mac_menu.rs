//! AppKit menu-bar item. Capture commands use the same GPUI bar as mouse and key input.
use gpui::{App, Global};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSView, NSWindow};
use objc2_foundation::{NSObject, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Open,
    Screenshot,
    Record,
    Pause,
    Stop,
    MicrophoneAccess,
    Settings,
    Export,
    ExportQueue,
    EditScreenshot,
    Diagnostics,
    Quit,
}

const ITEMS: &[(&str, Command)] = &[
    ("Open Capture Bar", Command::Open),
    ("Take Screenshot", Command::Screenshot),
    ("Start Recording", Command::Record),
    ("Pause or Resume", Command::Pause),
    ("Stop Recording", Command::Stop),
    ("Microphone Access…", Command::MicrophoneAccess),
    ("Recording Settings…", Command::Settings),
    ("Export Recording…", Command::Export),
    ("Export Queue", Command::ExportQueue),
    ("Edit Screenshot…", Command::EditScreenshot),
    ("Diagnostics…", Command::Diagnostics),
    ("Quit Snapctl", Command::Quit),
];

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = async_channel::Sender<Command>]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(snapctlMenuAction:))]
        fn action(&self, item: &NSMenuItem) {
            if let Ok(index) = usize::try_from(item.tag())
                && let Some((_, command)) = ITEMS.get(index)
            {
                let _ = self.ivars().try_send(*command);
            }
        }
    }
);

pub struct MacMenu {
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    _target: Retained<MenuTarget>,
}

impl Global for MacMenu {}

impl Drop for MacMenu {
    fn drop(&mut self) {
        self.item.setMenu(None);
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

pub fn install(cx: &mut App) {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let (send, receive) = async_channel::bounded(16);
    let target = MenuTarget::alloc(main).set_ivars(send);
    // The main-thread target owns the sender. NSMenuItem keeps a weak target.
    let target: Retained<MenuTarget> = unsafe { msg_send![super(target), init] };
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.);
    let menu = NSMenu::new(main);
    for (index, &(label, _)) in ITEMS.iter().enumerate() {
        if index == ITEMS.len() - 1 {
            menu.addItem(&NSMenuItem::separatorItem(main));
        }
        let row = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(main),
                &NSString::from_str(label),
                Some(sel!(snapctlMenuAction:)),
                &NSString::from_str(""),
            )
        };
        row.setTag(index as isize);
        unsafe { row.setTarget(Some(&target)) };
        menu.addItem(&row);
    }
    if let Some(button) = item.button(main) {
        let title = NSString::from_str("Snapctl");
        if let Some(icon) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("camera.viewfinder"),
            Some(&title),
        ) {
            icon.setTemplate(true);
            button.setImage(Some(&icon));
        } else {
            button.setTitle(&title);
        }
        button.setToolTip(Some(&title));
    }
    item.setMenu(Some(&menu));
    cx.set_global(MacMenu {
        item,
        menu,
        _target: target,
    });
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    cx.spawn(async move |app| {
        while let Ok(command) = receive.recv().await {
            app.update(|cx| dispatch(command, cx));
        }
    })
    .detach();
}

fn dispatch(command: Command, cx: &mut App) {
    use crate::bar::CaptureBar;
    let get_bar = |cx: &App| {
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast::<CaptureBar>())
    };
    match command {
        Command::Open => crate::show(cx),
        Command::Settings => crate::mac_settings::open(cx),
        Command::Export => crate::export_window::pick_source(cx),
        Command::ExportQueue => crate::export_queue::open(cx),
        Command::EditScreenshot => crate::markup::pick_source(cx),
        Command::Diagnostics => crate::diagnostics_window::open(cx),
        Command::MicrophoneAccess => {
            crate::show(cx);
            if let Some(bar) = get_bar(cx) {
                let _ = bar.update(cx, |view, _, cx| view.request_mac_microphone(cx));
            }
        }
        Command::Screenshot | Command::Record => {
            if get_bar(cx).is_none() {
                crate::show(cx);
            }
            if let Some(bar) = get_bar(cx) {
                let _ = bar.update(cx, |view, window, cx| {
                    view.start_from_mac_menu(matches!(command, Command::Record), window, cx);
                });
            }
        }
        Command::Pause | Command::Stop | Command::Quit => {
            if let Some(bar) = get_bar(cx) {
                let _ = bar.update(cx, |view, window, cx| match command {
                    Command::Pause => view.mac_pause(cx),
                    Command::Stop => view.mac_stop(cx),
                    Command::Quit => view.request_quit(window, cx),
                    _ => unreachable!(),
                });
            } else if matches!(command, Command::Quit) {
                cx.quit();
            }
        }
    }
}

pub fn smoke_settings(cx: &App) {
    let index = ITEMS
        .iter()
        .position(|(_, command)| *command == Command::Settings)
        .unwrap();
    cx.global::<MacMenu>()
        .menu
        .performActionForItemAtIndex(index as isize);
}

pub fn smoke_open(cx: &App) {
    let app = cx.global::<MacMenu>();
    assert!(app.item.menu(MainThreadMarker::new().unwrap()).is_some());
    app.menu.performActionForItemAtIndex(0);
}

fn native_window(window: &gpui::Window) -> Option<Retained<NSWindow>> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // GPUI borrows the AppKit content view for the lifetime of this window handle.
    unsafe { handle.ns_view.cast::<NSView>().as_ref() }.window()
}

pub fn restore_window(window: &gpui::Window) {
    if let Some(window) = native_window(window)
        && window.isMiniaturized()
    {
        window.deminiaturize(None);
    }
}

pub fn window_is_minimized(window: &gpui::Window) -> bool {
    native_window(window).is_some_and(|window| window.isMiniaturized())
}
