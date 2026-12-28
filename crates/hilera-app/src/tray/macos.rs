use std::{ptr::NonNull, sync::Arc};

use block2::RcBlock;
use hilera_core::say;
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName,
};
use objc2_foundation::{NSArray, NSAttributedString, NSDictionary, NSString};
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
        for (n, (text, line)) in texts.iter().zip(lines).enumerate() {
            match self.lines.get(n) {
                // The menu can be open now, so this changes only what is different.
                Some(item) => item.set_text(text),
                None => {
                    let item = MenuItem::new(text, false, None);
                    let _ = self.menu.insert(&item, n);
                    self.lines.push(item);
                }
            }
            // A new text removes the color, so this comes after it.
            self.lines[n].set_attributed_title(Some(&readable(line)));
        }
    }
}

/// A line about the queue. Nobody can click it, and macOS makes such lines so pale that they are hard
/// to read. So it has its own color.
fn readable(line: &str) -> Retained<NSAttributedString> {
    let font = NSFont::menuFontOfSize(0.0);
    let color = line_color();
    // SAFETY: AppKit sets these names before the app starts, and it never changes them.
    let names = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let values: [&AnyObject; 2] = [font.as_ref(), color.as_ref()];
    let attributes = NSDictionary::from_slices(&names, &values);
    // SAFETY: the values have the types that AppKit needs for these names.
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(line), &attributes) }
}

/// The color of the lines about the queue. The menu is translucent, so this has a contrast of 4.5 also
/// in a light menu over black and in a dark menu over white.
///
/// macOS asks for it each time that it draws the menu, so it follows light and dark mode. macOS also
/// makes a line pale if its color is a fixed color or a color of the system, for example `labelColor`.
fn line_color() -> Retained<NSColor> {
    let color = RcBlock::new(|appearance: NonNull<NSAppearance>| {
        // SAFETY: AppKit gives a valid appearance, and it sets the names before the app starts.
        let (appearance, light, dark) = unsafe {
            (
                appearance.as_ref(),
                NSAppearanceNameAqua,
                NSAppearanceNameDarkAqua,
            )
        };
        let names = NSArray::from_slice(&[light, dark]);
        let is_dark = appearance
            .bestMatchFromAppearancesWithNames(&names)
            .is_some_and(|name| &*name == dark);
        let [_, red, green, blue] = if is_dark { 0xd9dbde_u32 } else { 0x3c4045 }
            .to_be_bytes()
            .map(|part| f64::from(part) / 255.0);
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.0);
        NonNull::new(Retained::autorelease_ptr(color)).expect("a color is not null")
    });
    // SAFETY: the block returns a valid color.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &color) }
}
