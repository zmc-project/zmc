//! Стек екранів Code layer (SPEC one-path OP-4.1): екрани з номерами,
//! активний і траса «звідки прийшли». Поля приватні: екран стає активним
//! лише через `push` і `activate`, і траса ведеться тут, а не в `render`.
//!
//! Нульовий екран — файловий менеджер; він не закривається (F-12.3).

use super::Screen;

/// Номер файлового менеджера: перший екран стеку.
pub(crate) const PANELS: u64 = 0;

pub(crate) struct Screens {
    list: Vec<(u64, Screen)>,
    active: usize,
    /// Номери екранів у порядку, в якому їх робили активними (останній —
    /// поточний): закриття повертає на попередній (SPEC §35.3).
    trail: Vec<u64>,
    next_id: u64,
}

/// Що сталося з активацією: той, хто активував, доробляє своє (фокус,
/// застарілі файли переглядача різниць, блок редактора).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Activated {
    pub previous: u64,
    pub current: u64,
}

impl Default for Screens {
    fn default() -> Self {
        Self { list: vec![(PANELS, Screen::Panels)], active: 0, trail: vec![PANELS], next_id: PANELS + 1 }
    }
}

impl Screens {
    /// Новий екран — активний (F-12.1); повертає його номер.
    pub(in crate::screens) fn push(&mut self, screen: Screen) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.list.push((id, screen));
        self.activate(id);
        id
    }

    /// Єдине «екран став активним». Невідомий номер — нічого.
    pub(in crate::screens) fn activate(&mut self, id: u64) -> Activated {
        let previous = self.active_id();
        if let Some(index) = self.index_of(id) {
            self.active = index;
            if self.trail.last() != Some(&id) {
                self.trail.retain(|seen| *seen != id);
                self.trail.push(id);
            }
        }
        Activated { previous, current: self.active_id() }
    }

    /// Активує екран за місцем у стеку (список екранів, F-12.2).
    pub(in crate::screens) fn activate_at(&mut self, index: usize) -> Activated {
        let index = index.min(self.list.len().saturating_sub(1));
        self.activate(self.list[index].0)
    }

    /// Активний — файловий менеджер.
    pub(in crate::screens) fn show_panels(&mut self) -> Activated {
        self.activate(PANELS)
    }

    /// Прибирає екран `id`; файловий менеджер не прибирається. Активним
    /// стає той, з якого прийшли.
    pub(in crate::screens) fn remove(&mut self, id: u64) -> Option<Screen> {
        if id == PANELS {
            return None;
        }
        let index = self.index_of(id)?;
        let active = self.active_id();
        let (_, screen) = self.list.remove(index);
        self.trail.retain(|seen| *seen != id);
        if active == id {
            let back = self.trail.iter().rev().find_map(|seen| self.index_of(*seen)).unwrap_or(0);
            self.active = back;
            let back_id = self.list[back].0;
            if self.trail.last() != Some(&back_id) {
                self.trail.retain(|seen| *seen != back_id);
                self.trail.push(back_id);
            }
        } else {
            self.active = self.index_of(active).unwrap_or(0);
        }
        Some(screen)
    }

    /// Лишається тільки файловий менеджер (нова сесія, Move camp); прибрані
    /// екрани — тому, хто прибирає.
    pub(in crate::screens) fn clear(&mut self) -> Vec<Screen> {
        let removed = self.list.drain(1..).map(|(_, screen)| screen).collect();
        self.active = 0;
        self.trail = vec![PANELS];
        removed
    }

    pub(in crate::screens) fn active(&self) -> &Screen {
        &self.list[self.active].1
    }

    pub(in crate::screens) fn active_mut(&mut self) -> &mut Screen {
        &mut self.list[self.active].1
    }

    pub(in crate::screens) fn active_id(&self) -> u64 {
        self.list[self.active].0
    }

    /// Місце активного в стеку (список екранів).
    pub(in crate::screens) fn active_index(&self) -> usize {
        self.active
    }

    pub(in crate::screens) fn panels_shown(&self) -> bool {
        self.active == 0
    }

    pub(in crate::screens) fn contains(&self, id: u64) -> bool {
        self.index_of(id).is_some()
    }

    pub(in crate::screens) fn index_of(&self, id: u64) -> Option<usize> {
        self.list.iter().position(|(seen, _)| *seen == id)
    }

    pub(in crate::screens) fn get(&self, index: usize) -> Option<&Screen> {
        self.list.get(index).map(|(_, screen)| screen)
    }

    pub(in crate::screens) fn get_mut(&mut self, index: usize) -> Option<&mut Screen> {
        self.list.get_mut(index).map(|(_, screen)| screen)
    }

    pub(in crate::screens) fn len(&self) -> usize {
        self.list.len()
    }

    pub(in crate::screens) fn iter(&self) -> impl DoubleEndedIterator<Item = &Screen> + ExactSizeIterator {
        self.list.iter().map(|(_, screen)| screen)
    }

    pub(in crate::screens) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Screen> + ExactSizeIterator {
        self.list.iter_mut().map(|(_, screen)| screen)
    }

    /// Екрани з номерами.
    pub(in crate::screens) fn with_ids(&self) -> impl DoubleEndedIterator<Item = (u64, &Screen)> {
        self.list.iter().map(|(id, screen)| (*id, screen))
    }

    /// Номери у трасі, від щойно активного.
    pub(in crate::screens) fn trail(&self) -> impl Iterator<Item = u64> + '_ {
        self.trail.iter().rev().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn закриття_повертає_туди_звідки_прийшли() {
        let mut screens = Screens::default();
        let a = screens.push(Screen::Panels);
        let b = screens.push(Screen::Panels);
        screens.activate(a);
        screens.activate(b);
        assert_eq!(screens.active_id(), b);
        screens.remove(b);
        assert_eq!(screens.active_id(), a);
        screens.remove(a);
        assert_eq!(screens.active_id(), PANELS);
        assert!(screens.remove(PANELS).is_none(), "файловий менеджер не закривається");
    }

    #[test]
    fn закриття_неактивного_лишає_активний() {
        let mut screens = Screens::default();
        let a = screens.push(Screen::Panels);
        let b = screens.push(Screen::Panels);
        screens.remove(a);
        assert_eq!(screens.active_id(), b);
        assert_eq!(screens.index_of(b), Some(1));
    }
}
