//! The app: a window that shows the queue. `hilera app` starts it. No other command of the binary
//! uses this crate.
//!
//! - `live` finds the facts on its own thread and gives them to GPUI.
//! - `window` has the content of the window.
//! - `tray` has the icon in the tray, with its menu.
//! - `cancel` stops jobs.

mod cancel;
mod live;
mod tray;
mod window;

use std::{panic, process};

use gpui::{
    AnyWindowHandle, App, Bounds, Global, KeyBinding, Menu, MenuItem, QuitMode, TitlebarOptions,
    WindowBounds, WindowOptions, actions, prelude::*, px, size,
};
use hilera_core::{Paths, say};

use cancel::Cancels;
use live::Live;
use tray::Tray;
use window::MainWindow;

const NAME: &str = "Hilera";

actions!(hilera, [CloseWindow, Quit]);

/// The window that is open or was open last.
#[derive(Default)]
struct LastWindow(Option<AnyWindowHandle>);
impl Global for LastWindow {}

/// Runs the app until the user quits it. It returns an error if the app cannot start.
pub fn run(paths: Paths) -> Result<(), String> {
    // Without a display, GPUI runs but shows nothing.
    if cfg!(target_os = "linux") && !has_display() {
        return Err("cannot open a window: there is no display".into());
    }
    let app = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    // On macOS, this is a click on the icon in the Dock.
    app.on_reopen(show_window);
    // GPUI connects to the display at the start of "run", and it panics if the display does not
    // answer. Nothing else runs at that time, so this can end the program.
    let usual = panic::take_hook();
    panic::set_hook(Box::new(|info| {
        let reason = info
            .payload_as_str()
            .unwrap_or("the display does not answer");
        say!("cannot open a window: {reason}");
        process::exit(1);
    }));
    app.run(move |cx| {
        panic::set_hook(usual);
        Live::start(paths.clone(), cx);
        Cancels::start(paths, cx);
        cx.set_global(LastWindow::default());
        set_commands(cx);
        Tray::start(cx);
        // Without a tray icon, nobody can open the window again on Linux.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() && !Tray::is_visible(cx) {
                quit(cx);
            }
        })
        .detach();
        show_window(cx);
    });
    Ok(())
}

fn has_display() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Ends the app. The queue and its jobs continue.
fn quit(cx: &mut App) {
    // On macOS, the code after `run` does not run, so the icon must go now.
    Tray::remove(cx);
    cx.quit();
}

fn set_commands(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| quit(cx));
    let (quit, close) = if cfg!(target_os = "macos") {
        ("cmd-q", "cmd-w")
    } else {
        ("ctrl-q", "ctrl-w")
    };
    cx.bind_keys([
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new(close, CloseWindow, None),
    ]);
    cx.set_menus([Menu::new(NAME).items([
        MenuItem::action("Close Window", CloseWindow),
        MenuItem::separator(),
        MenuItem::action("Quit Hilera", Quit),
    ])]);
}

/// Opens the window, or brings it to the front if it is already open.
fn show_window(cx: &mut App) {
    if let Some(window) = cx.global::<LastWindow>().0
        && window.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        cx.activate(true);
        return;
    }
    let bounds = Bounds::centered(None, size(px(1180.), px(860.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // A smaller window has no space for the load chart and the name of the active job.
        window_min_size: Some(size(px(900.), px(640.))),
        titlebar: Some(TitlebarOptions {
            title: Some(NAME.into()),
            ..Default::default()
        }),
        app_id: Some("hilera".into()),
        ..Default::default()
    };
    cx.spawn(async move |cx| {
        let opened = cx.open_window(options, |window, cx| {
            cx.new(|cx| MainWindow::new(window, cx))
        });
        match opened.await {
            Ok(window) => cx.update(|cx| {
                cx.set_global(LastWindow(Some(window.into())));
                cx.activate(true);
            }),
            Err(error) => {
                say!("cannot open a window: {error:#}");
                // The app also ends if it has an icon in the tray. Without a window, nobody sees this
                // message, and the next start of the app shows it in the terminal.
                // On macOS, "quit" ends the process with code 0, and "run" does not return.
                process::exit(1);
            }
        }
    })
    .detach();
}
