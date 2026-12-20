//! A probe for FER-246: one GPUI window and one tray icon with a menu.
//! It prints each event, so that a test can see what happened.

use std::sync::Arc;

use futures::{StreamExt, channel::mpsc};
use gpui::{
    AnyWindowHandle, App, Bounds, Context, Global, IntoElement, QuitMode, Render, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

struct Probe;

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x18181a))
            .text_color(rgb(0xff6a2b))
            .text_xl()
            .child("Tray probe")
    }
}

/// The tray icon disappears when this value is dropped, so the app keeps it.
struct Tray {
    _icon: TrayIcon,
    window: Option<AnyWindowHandle>,
}
impl Global for Tray {}

enum Event {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
}

/// An orange ring on a transparent background.
fn icon() -> Icon {
    const N: i32 = 32;
    let mut rgba = Vec::new();
    for y in 0..N {
        for x in 0..N {
            let d = (((2 * x - N + 1).pow(2) + (2 * y - N + 1).pow(2)) as f32).sqrt() / 2.0;
            let on = (8.0..15.0).contains(&d);
            rgba.extend([0xff, 0x6a, 0x2b, if on { 255 } else { 0 }]);
        }
    }
    Icon::from_rgba(rgba, N as u32, N as u32).expect("the icon data is valid")
}

fn show_window(cx: &mut App) {
    if let Some(window) = cx.global::<Tray>().window
        && window.update(cx, |_, w, _| w.activate_window()).is_ok()
    {
        println!("window: existing window activated");
        return;
    }
    let bounds = Bounds::centered(None, size(px(420.), px(260.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };
    cx.spawn(async move |cx| {
        let opened = cx.open_window(options, |window, cx| {
            window.set_window_title("Tray probe");
            cx.new(|_| Probe)
        });
        match opened.await {
            Ok(handle) => cx.update(|cx| {
                cx.global_mut::<Tray>().window = Some(handle.into());
                cx.activate(true);
                println!("window: opened, {} in total", cx.windows().len());
            }),
            Err(e) => println!("window: cannot open: {e:#}"),
        }
    })
    .detach();
}

fn main() {
    gpui_platform::application()
        // On Linux, the default is to quit when the last window closes.
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            // The callbacks can come from another thread. The channel brings them to GPUI's thread.
            let (tx, mut rx) = mpsc::unbounded();
            let menu_tx = tx.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |e| {
                let _ = menu_tx.unbounded_send(Event::Menu(e));
            })));
            TrayIconEvent::set_event_handler(Some(move |e| {
                let _ = tx.unbounded_send(Event::Tray(e));
            }));

            let menu = Menu::new();
            menu.append_items(&[
                &MenuItem::with_id("open", "Open window", true, None),
                &PredefinedMenuItem::separator(),
                &MenuItem::with_id("quit", "Quit", true, None),
            ])
            .expect("the menu accepts its items");
            let icon = TrayIconBuilder::new()
                .with_id("tray-probe")
                .with_tooltip("Tray probe")
                .with_icon(icon())
                .with_menu(Box::new(menu))
                .build()
                .expect("the tray icon starts");
            println!("tray: created");
            cx.set_global(Tray {
                _icon: icon,
                window: None,
            });

            cx.on_window_closed(|cx, _| println!("window: closed, {} left", cx.windows().len()))
                .detach();
            cx.spawn(async move |cx| {
                while let Some(event) = rx.next().await {
                    match event {
                        Event::Menu(e) => {
                            println!("menu: {}", e.id.0);
                            cx.update(|cx| match e.id.0.as_str() {
                                "open" => show_window(cx),
                                "quit" => cx.quit(),
                                _ => {}
                            });
                        }
                        Event::Tray(TrayIconEvent::Click {
                            button,
                            button_state,
                            ..
                        }) => {
                            println!("tray: click {button:?} {button_state:?}");
                        }
                        Event::Tray(_) => {}
                    }
                }
            })
            .detach();
            show_window(cx);
        });
    println!("app: ended");
}
