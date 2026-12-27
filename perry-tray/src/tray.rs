//! Turns the menu model into a native tray icon and menu.

use std::collections::HashMap;

use perry_tray::{
    icon::{self, IconState},
    menu::{Action, Entry, Update, menu_update},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{
        CheckMenuItem, IsMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::Accelerator,
    },
};

use crate::platform;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Tray {
    icon: TrayIcon,
    /// what the icon shows now
    icon_state: IconState,
    /// model of the menu currently shown
    shown: Option<Vec<Entry>>,
    /// the native items of that menu, in model order
    items: Vec<Item>,
    /// actions of the menu currently shown
    actions: HashMap<MenuId, Action>,
    /// Actions of the menu replaced last. Windows delivers a menu command
    /// after the popup closes, so a replacement can land between the user's
    /// choice and its delivery; such a late click is still recognized.
    retired: HashMap<MenuId, Action>,
    /// distinguishes menus, so a click on a replaced one is not misread
    generation: u64,
}

impl Tray {
    /// must be called on the main thread once the event loop is running
    pub fn new(state: IconState) -> Result<Self> {
        let builder = TrayIconBuilder::new().with_tooltip(state.tooltip());
        // a template image is recoloured to match the menu bar
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(image(state)?);
        #[cfg(windows)]
        let builder = builder.with_icon(image(state)?);
        Ok(Self {
            icon: builder.build()?,
            icon_state: state,
            shown: None,
            items: Vec::new(),
            actions: HashMap::new(),
            retired: HashMap::new(),
            generation: 0,
        })
    }

    /// Change the icon and its tooltip, but only if the state is a new one: the
    /// menu bar flickers when an icon is set again. A failure is retried with the
    /// next call.
    pub fn set_icon_state(&mut self, state: IconState) {
        if state == self.icon_state {
            return;
        }
        match self.draw(state) {
            Ok(()) => {
                log::info!("icon: {state:?}");
                self.icon_state = state;
            }
            Err(e) => log::error!("cannot change the icon: {e}"),
        }
    }

    fn draw(&self, state: IconState) -> Result<()> {
        // the template flag is set together with the image, so the new image is
        // never drawn as a plain one for a moment
        #[cfg(target_os = "macos")]
        self.icon.set_icon_templated(Some(image(state)?))?;
        #[cfg(windows)]
        self.icon.set_icon(Some(image(state)?))?;
        self.icon.set_tooltip(Some(state.tooltip()))?;
        Ok(())
    }

    /// Show `model`, changing items in place where possible. Returns `false` if
    /// the menu has to be replaced but is open: call again later.
    pub fn update(&mut self, model: Vec<Entry>) -> Result<bool> {
        match menu_update(self.shown.as_deref(), &model) {
            Update::Keep => {}
            Update::InPlace => {
                let shown = self.shown.take().unwrap_or_default();
                self.actions.clear();
                apply(&self.items, &shown, &model, &mut self.actions);
                self.shown = Some(model);
            }
            Update::Replace if platform::menu_open() => return Ok(false),
            Update::Replace => self.replace(model)?,
        }
        Ok(true)
    }

    /// restore the check marks, which native items toggle by themselves
    pub fn reapply(&mut self) {
        if let Some(shown) = &self.shown {
            apply(&self.items, shown, shown, &mut self.actions);
        }
    }

    fn replace(&mut self, model: Vec<Entry>) -> Result<()> {
        self.generation += 1;
        let mut ids = Ids {
            generation: self.generation,
            next: 0,
        };
        let menu = Menu::new();
        let mut items = Vec::with_capacity(model.len());
        for entry in &model {
            let item = ids.item(entry)?;
            menu.append(item.native())?;
            items.push(item);
        }
        self.icon.set_menu(Some(Box::new(menu)));
        self.items = items;
        self.shown = Some(model);
        self.retired = std::mem::take(&mut self.actions);
        self.reapply();
        Ok(())
    }

    /// The action of a clicked item and whether it came from the menu that was
    /// just replaced (so the caller can refuse actions that may be stale).
    pub fn action(&self, id: &MenuId) -> Option<(Action, bool)> {
        if let Some(action) = self.actions.get(id) {
            return Some((action.clone(), false));
        }
        self.retired.get(id).map(|action| (action.clone(), true))
    }
}

#[cfg(target_os = "macos")]
fn image(state: IconState) -> Result<Icon> {
    let (width, height) = icon::TEMPLATE_SIZE;
    let pixels = icon::template_rgba(state);
    // without the scale it would be resized, and blurred
    Ok(Icon::from_rgba_with_scale(
        pixels,
        width,
        height,
        icon::TEMPLATE_SCALE,
    )?)
}

#[cfg(windows)]
fn image(state: IconState) -> Result<Icon> {
    let size = icon::COLOR_SIZE;
    Ok(Icon::from_rgba(icon::color_rgba(state), size, size)?)
}

/// a single `&` marks a mnemonic
fn text(label: &str) -> String {
    label.replace('&', "&&")
}

enum Item {
    /// labels and clickable items
    Plain(MenuItem),
    Check(CheckMenuItem),
    Submenu(Submenu, Vec<Item>),
    Separator(PredefinedMenuItem),
}

impl Item {
    fn native(&self) -> &dyn IsMenuItem {
        match self {
            Item::Plain(item) => item,
            Item::Check(item) => item,
            Item::Submenu(item, _) => item,
            Item::Separator(item) => item,
        }
    }
}

/// Change `items` from showing `old` to showing `new`, which has the same
/// structure, and record their actions.
fn apply(items: &[Item], old: &[Entry], new: &[Entry], actions: &mut HashMap<MenuId, Action>) {
    for ((item, old), new) in items.iter().zip(old).zip(new) {
        match (item, old, new) {
            (Item::Plain(item), Entry::Label(old), Entry::Label(new)) => {
                if old != new {
                    item.set_text(text(new));
                }
            }
            (
                Item::Plain(item),
                Entry::Item {
                    label: old_label,
                    enabled: was_enabled,
                    ..
                },
                Entry::Item {
                    label,
                    enabled,
                    action,
                },
            ) => {
                if old_label != label {
                    item.set_text(text(label));
                }
                if was_enabled != enabled {
                    item.set_enabled(*enabled);
                }
                actions.insert(item.id().clone(), action.clone());
            }
            (
                Item::Check(item),
                Entry::Check {
                    label: old_label,
                    enabled: was_enabled,
                    ..
                },
                Entry::Check {
                    label,
                    checked,
                    enabled,
                    action,
                },
            ) => {
                if old_label != label {
                    item.set_text(text(label));
                }
                if was_enabled != enabled {
                    item.set_enabled(*enabled);
                }
                // always: a click has toggled the native mark
                item.set_checked(*checked);
                actions.insert(item.id().clone(), action.clone());
            }
            (
                Item::Submenu(item, items),
                Entry::Submenu {
                    label: old_label,
                    entries: old,
                },
                Entry::Submenu {
                    label,
                    entries: new,
                },
            ) => {
                if old_label != label {
                    item.set_text(text(label));
                }
                apply(items, old, new, actions);
            }
            (Item::Separator(_), Entry::Separator, Entry::Separator) => {}
            _ => log::error!("the menu does not match its model"),
        }
    }
}

struct Ids {
    generation: u64,
    next: usize,
}

impl Ids {
    fn id(&mut self) -> MenuId {
        self.next += 1;
        MenuId::new(format!("{}:{}", self.generation, self.next))
    }

    fn item(&mut self, entry: &Entry) -> Result<Item> {
        Ok(match entry {
            Entry::Label(label) => {
                Item::Plain(MenuItem::new(text(label), false, None::<Accelerator>))
            }
            Entry::Item { label, enabled, .. } => Item::Plain(MenuItem::with_id(
                self.id(),
                text(label),
                *enabled,
                None::<Accelerator>,
            )),
            Entry::Check {
                label,
                checked,
                enabled,
                ..
            } => Item::Check(CheckMenuItem::with_id(
                self.id(),
                text(label),
                *enabled,
                *checked,
                None::<Accelerator>,
            )),
            Entry::Submenu { label, entries } => {
                let submenu = Submenu::new(text(label), true);
                let mut items = Vec::with_capacity(entries.len());
                for entry in entries {
                    let item = self.item(entry)?;
                    submenu.append(item.native())?;
                    items.push(item);
                }
                Item::Submenu(submenu, items)
            }
            Entry::Separator => Item::Separator(PredefinedMenuItem::separator()),
        })
    }
}
