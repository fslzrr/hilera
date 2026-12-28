//! Linux shows the icon with StatusNotifierItem, a D-Bus interface of the panel. Some desktops do
//! not have it, for example GNOME without an extension.

use std::{
    cell::Cell,
    sync::mpsc::{self, Sender},
    thread,
};

use hilera_core::say;
use ksni::{MenuItem, OfflineReason, ToolTip, blocking::TrayMethods, menu::StandardItem};

use super::{Event, Events, OPEN, PICTURE_SIZE, Pixel, QUIT, picture};

/// The icon lives on its own thread, so that a slow panel cannot stop the window. The thread ends
/// when this value is dropped.
pub struct Icon(Sender<Vec<String>>);

impl Icon {
    pub fn new(lines: &[String], events: Events) -> Self {
        let (sender, received) = mpsc::channel::<Vec<String>>();
        let lost = events.clone();
        let item = Item {
            lines: lines.to_vec(),
            events,
            has_panel: Cell::new(true),
        };
        thread::spawn(move || {
            // "assume": the panel can start later than the app.
            let icon = match item.assume_sni_available(true).spawn() {
                Ok(icon) => icon,
                Err(error) => return say!("there is no tray icon: {error}"),
            };
            // From now on, `watcher_online` and `watcher_offline` tell about changes.
            icon.update(|item| item.send(Event::Visible(item.has_panel.get())));
            thread::spawn(move || {
                until_bus_ends();
                let _ = lost.unbounded_send(Event::Visible(false));
            });
            for lines in received {
                icon.update(|item| item.lines = lines);
            }
            icon.shutdown().wait();
        });
        Self(sender)
    }

    /// The thread sends an event when the panel shows the icon.
    pub fn is_visible(&self) -> bool {
        false
    }

    pub fn show(&mut self, lines: &[String]) {
        // Without D-Bus, the thread is gone.
        let _ = self.0.send(lines.to_vec());
    }
}

/// Waits until D-Bus ends. `ksni` does not tell about that. This has its own connection, because
/// `ksni` keeps its connection private. If it cannot connect, D-Bus is already gone.
fn until_bus_ends() {
    if let Ok(connection) = zbus::blocking::Connection::session() {
        connection.closed();
    }
}

struct Item {
    lines: Vec<String>,
    events: Events,
    has_panel: Cell<bool>,
}

impl Item {
    fn send(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn set_panel(&self, has_panel: bool) {
        self.has_panel.set(has_panel);
        self.send(Event::Visible(has_panel));
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "hilera".into()
    }

    fn title(&self) -> String {
        "Hilera".into()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Hilera".into(),
            description: self.lines.join("\n"),
            ..ToolTip::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // The colors of the app icon. The panel can be light or dark, so the picture has its own
        // ground.
        let (ground, posts, lane) = ([0x16, 0x18, 0x1b], [0xe6, 0xe7, 0xe9], [0x3c, 0xe7, 0xff]);
        let color = |pixel: Pixel| {
            let rest = 1.0 - pixel.posts - pixel.lane;
            let mix = |n: usize| {
                let [ground, posts, lane] =
                    [ground, posts, lane].map(|color: [u8; 3]| f32::from(color[n]));
                (ground * rest + posts * pixel.posts + lane * pixel.lane).round() as u8
            };
            [0xff, mix(0), mix(1), mix(2)]
        };
        vec![ksni::Icon {
            width: PICTURE_SIZE as i32,
            height: PICTURE_SIZE as i32,
            data: picture().flat_map(color).collect(),
        }]
    }

    /// Some panels call this for a left click. Other panels open the menu.
    fn activate(&mut self, _: i32, _: i32) {
        self.send(Event::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let line = |text: &String| {
            StandardItem {
                // In a menu, "_" marks a key, and "__" is the character.
                label: text.replace('_', "__"),
                enabled: false,
                ..StandardItem::default()
            }
            .into()
        };
        let command = |label: &str, event: fn() -> Event| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |item: &mut Self| item.send(event())),
                ..StandardItem::default()
            }
            .into()
        };
        self.lines
            .iter()
            .map(line)
            .chain([
                MenuItem::Separator,
                command(OPEN, || Event::Open),
                command(QUIT, || Event::Quit),
            ])
            .collect()
    }

    fn watcher_online(&self) {
        self.set_panel(true);
    }

    fn watcher_offline(&self, _: OfflineReason) -> bool {
        self.set_panel(false);
        true
    }
}
