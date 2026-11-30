//! Модель меню (§8 специфікації).
//!
//! Пункт несе іменовану команду, а не замикання (I-8.3): тоді підпис
//! клавіші береться з активного keymap сам, і дія йде тим самим шляхом,
//! що й з клавіатури.

use gpui::Action;

/// Пункт меню: підпис і дія, або роздільник.
pub enum Item {
    Entry {
        label: &'static str,
        action: Box<dyn Action>,
    },
    Separator,
}

impl Item {
    pub fn entry(label: &'static str, action: impl Action) -> Self {
        Item::Entry {
            label,
            action: Box::new(action),
        }
    }
}

pub struct Menu {
    pub title: &'static str,
    pub items: Vec<Item>,
}
