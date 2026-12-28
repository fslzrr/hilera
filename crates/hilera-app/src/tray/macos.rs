use std::sync::Arc;

use hilera_core::say;
use tray_icon::{
    TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use super::{Event, Events, OPEN, PICTURE_SIZE, QUIT, picture};

pub struct Icon {
    /// The icon disappears when this value is dropped.
    icon: Option<TrayIcon>,
    menu: Menu,
    /// The lines about the queue. They are at the top of the menu.
    lines: Vec<MenuItem>,
}

impl Icon {
    pub fn new(lines: &[String], events: Events) -> Self {
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let event = match event.id.0.as_str() {
                OPEN => Event::Open,
                QUIT => Event::Quit,
                _ => return,
            };
            let _ = events.unbounded_send(event);
        })));
        let menu = Menu::new();
        let mut this = Self {
            icon: None,
            menu: menu.clone(),
            lines: Vec::new(),
        };
        let items = menu.append_items(&[
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(OPEN, OPEN, true, None),
            &MenuItem::with_id(QUIT, QUIT, true, None),
        ]);
        this.show(lines);
        let size = PICTURE_SIZE as u32;
        let pixels = picture().flat_map(|pixel| {
            let opacity = (pixel.posts + pixel.lane) * 255.0;
            [0, 0, 0, opacity.round() as u8]
        });
        let picture = tray_icon::Icon::from_rgba_with_scale(pixels.collect(), size, size, 2.0)
            .expect("the picture has the right size");
        let icon = TrayIconBuilder::new()
            .with_id("hilera")
            .with_tooltip("Hilera")
            // The menu bar gives the picture its color.
            .with_icon_templated(picture)
            .with_menu(Box::new(menu))
            .build();
        match (items, icon) {
            (Ok(()), Ok(icon)) => this.icon = Some(icon),
            (Err(error), _) => say!("there is no icon in the menu bar: {error}"),
            (_, Err(error)) => say!("there is no icon in the menu bar: {error}"),
        }
        this
    }

    /// The user can also open the window with the icon in the Dock.
    pub fn is_visible(&self) -> bool {
        true
    }

    pub fn show(&mut self, lines: &[String]) {
        // In a menu, "&" marks a key, and "&&" is the character.
        let texts: Vec<_> = lines.iter().map(|line| line.replace('&', "&&")).collect();
        for item in self.lines.drain(texts.len().min(self.lines.len())..) {
            let _ = self.menu.remove(&item);
        }
        for (n, text) in texts.iter().enumerate() {
            match self.lines.get(n) {
                // The menu can be open now, so this changes only what is different.
                Some(item) => item.set_text(text),
                None => {
                    let item = MenuItem::new(text, false, None);
                    let _ = self.menu.insert(&item, n);
                    self.lines.push(item);
                }
            }
        }
    }
}
