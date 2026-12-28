//! The app: a window that shows the queue. `hilera app` starts it, and `hilera dashboard` starts
//! `hilera app` in the background. No other command of the binary uses this crate.
//!
//! - `live` finds the facts on its own thread and gives them to GPUI.
//! - `window` has the content of the window.
//! - `tray` has the icon in the tray, with its menu.
//! - `cancel` stops jobs.
//! - `bundle` finds `Hilera.app` on macOS.
//! - `command` adds the command `hilera` to the terminal on macOS.
//! - `update` finds and installs a new release.
//! - `instance` makes sure that a queue has one app at most.

#[cfg(target_os = "macos")]
pub mod bundle;
mod cancel;
#[cfg(target_os = "macos")]
mod command;
mod instance;
mod live;
mod tray;
mod update;
mod window;

use std::{mem, panic, path::PathBuf, process};

use futures::{StreamExt, channel::mpsc::unbounded};
use gpui::{
    AnyWindowHandle, App, Bounds, Global, KeyBinding, Menu, MenuItem, Pixels, QuitMode, Size,
    TitlebarOptions, WindowBounds, WindowOptions, actions, prelude::*, px, size,
};
use hilera_core::{Paths, reason, say, sys};

use cancel::Cancels;
use instance::Instance;
use live::Live;
use tray::Tray;
use update::Updates;
use window::MainWindow;

const NAME: &str = "Hilera";

/// The smallest size of the window.
const MIN_SIZE: Size<Pixels> = size(px(900.), px(640.));

actions!(hilera, [CloseWindow, Quit]);

/// The state of the main window. The app has one window at most.
#[derive(Default)]
struct Main {
    /// The window that is open or was open last.
    window: Option<AnyWindowHandle>,
    is_opening: bool,
}
impl Global for Main {}

/// What other processes know about this app.
struct Public {
    instance: Instance,
    /// `hilera dashboard` waits until the window is open.
    has_waiting_parent: bool,
}
impl Global for Public {}

/// Runs the app until the user quits it. It returns an error if the app cannot start. If the app of
/// this queue already runs, that app shows its window, and this returns immediately.
///
/// `in_background` is true if `sys::start_in_background` started this process.
pub fn run(paths: Paths, in_background: bool) -> Result<(), String> {
    let (wakes, mut woken) = unbounded();
    sys::on_wake(move || {
        let _ = wakes.unbounded_send(());
    })
    .map_err(|error| reason(&error))?;
    // An older app can still run. The command must work then too, so this comes before it.
    #[cfg(target_os = "macos")]
    let command = command::install_here(&paths);
    // This comes before the search for a display, because the app that runs has one.
    let Some(instance) = Instance::claim(&paths.dir)? else {
        #[cfg(target_os = "macos")]
        command.alert();
        return Ok(());
    };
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
        window::load_fonts(cx);
        Live::start(paths.clone(), cx);
        Updates::start(&paths, cx);
        Cancels::start(paths, cx);
        #[cfg(target_os = "macos")]
        command::Command::set(command, cx);
        cx.set_global(Main::default());
        cx.set_global(Public {
            instance,
            has_waiting_parent: in_background,
        });
        set_commands(cx);
        Tray::start(cx);
        watch_close(cx);
        cx.spawn(async move |cx| {
            while woken.next().await.is_some() {
                cx.update(show_window);
            }
        })
        .detach();
        show_window(cx);
    });
    Ok(())
}

fn watch_close(cx: &mut App) {
    cx.on_window_closed(|cx, _| {
        if !cx.windows().is_empty() {
            return;
        }
        Live::set_window_open(false, cx);
        // Without a tray icon, nobody can open the window again on Linux.
        if !Tray::is_visible(cx) {
            quit(cx);
        }
    })
    .detach();
}

/// Tells other processes that the window is visible.
fn announce(cx: &mut App) {
    // A test has no other processes.
    if !cx.has_global::<Public>() {
        return;
    }
    let public = cx.global_mut::<Public>();
    if let Err(error) = public.instance.announce() {
        say!("a second start cannot find this app: {}", reason(&error));
    }
    if mem::take(&mut public.has_waiting_parent)
        && let Err(error) = sys::is_ready()
    {
        say!("cannot answer the command: {}", reason(&error));
    }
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

/// Ends the app and opens the new version at this path. GPUI opens it only after this process ended, so
/// the lock of the queue is then free.
fn restart(app: PathBuf, cx: &mut App) {
    Tray::remove(cx);
    cx.set_restart_path(app);
    cx.restart();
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
    let main = cx.global_mut::<Main>();
    if main.is_opening {
        return;
    }
    if let Some(window) = main.window
        && window.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        cx.activate(true);
        announce(cx);
        return;
    }
    cx.global_mut::<Main>().is_opening = true;
    // This comes before the window, so that it soon has new facts.
    Live::set_window_open(true, cx);
    let bounds = Bounds::centered(None, size(px(1180.), px(860.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // A smaller window has no space for the chart of the CPU use and the name of the active job. If the
        // window draws its own title bar on Linux, the bar takes 36 pixels from the list of
        // finished jobs.
        window_min_size: Some(MIN_SIZE),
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
                cx.set_global(Main {
                    window: Some(window.into()),
                    is_opening: false,
                });
                cx.activate(true);
                announce(cx);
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use hilera_core::dashboard::Snapshot;

    #[test]
    fn two_requests_at_the_same_time_open_one_window() {
        let cx = TestAppContext::single();
        let dir = std::path::PathBuf::from("/dev/null/queue");
        let log = dir.join("events.jsonl");
        let is_open = cx.update(|cx| {
            watch_close(cx);
            Live::set(Snapshot::default(), cx);
            Cancels::start(Paths { dir, log }, cx);
            cx.set_global(Main::default());
            let is_open = Live::window_state(cx);
            show_window(cx);
            show_window(cx);
            is_open
        });
        let is_open = || is_open.load(std::sync::atomic::Ordering::Relaxed);
        assert!(is_open());
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        cx.update(show_window);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);

        let window = cx.windows()[0];
        cx.update(|cx| window.update(cx, |_, window, _| window.remove_window()))
            .unwrap();
        assert!(!is_open(), "the thread can measure less often");
        cx.update(show_window);
        assert!(is_open());
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "it opens again");
    }
}
