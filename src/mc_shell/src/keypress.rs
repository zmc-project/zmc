//! Клавіша під пальцем (SPEC I-3.6b): її натиснули, тримають, відпустили. GPUI
//! шле утриману клавішу натисканнями одне за одним, і команда не знає, котре з
//! них зробила рука, а котре — автоповтор; тут це відомо. Питають звідси плавна
//! течія (`keysflow`) і команди, яким повтор шкодить.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{App, Keystroke, Modifiers, Window};

use crate::keyplace::Place;

/// Автоповтор X11 — це відпускання й натискання разом, і рушій прибирає таке
/// відпускання не завжди. Рука так швидко не тисне.
const REPEAT_WITHIN: Duration = Duration::from_millis(20);

thread_local! {
    /// Клавіатура в людини одна, а інтерфейс живе в одному потоці.
    static PRESS: RefCell<Press> = RefCell::default();
}

/// Натиснута клавіша.
#[derive(Clone, Debug)]
pub(crate) struct Finger {
    /// Номер натискання: те саме натискання — той самий номер.
    pub id: u64,
    pub keystroke: Keystroke,
    /// Де її натиснули.
    pub place: Place,
    pub since: Instant,
    /// Те, що обробляється зараз, — повтор, а не саме натискання.
    pub repeat: bool,
}

#[derive(Default)]
struct Press {
    count: u64,
    finger: Option<Finger>,
    lifted: Option<(Finger, Instant)>,
    modifiers: Modifiers,
    /// Обробляється клавіша, яку ZMC подає сам: з черги чи від течії.
    resending: bool,
}

impl Press {
    fn down(&mut self, keystroke: &Keystroke, place: Place, now: Instant) {
        // Відпущений сам модифікатор GPUI теж подає клавішею.
        if self.resending || matches!(keystroke.key.as_str(), "shift" | "control" | "alt" | "platform" | "function") {
            return;
        }
        let lifted = self.lifted.take().filter(|(_, at)| now.saturating_duration_since(*at) <= REPEAT_WITHIN).map(|(finger, _)| finger);
        if let Some(mut finger) = self.finger.take().or(lifted).filter(|finger| finger.keystroke == *keystroke) {
            finger.repeat = true;
            self.finger = Some(finger);
            return;
        }
        self.count += 1;
        self.finger = Some(Finger { id: self.count, keystroke: keystroke.clone(), place, since: now, repeat: false });
    }

    /// Відпустили саме її: попередня клавіша швидкого набору відпускається вже
    /// після неї.
    fn up(&mut self, keystroke: &Keystroke, now: Instant) {
        if let Some(finger) = self.finger.take_if(|finger| finger.keystroke.key == keystroke.key) {
            self.lifted = Some((finger, now));
        }
    }

    /// Змінився модифікатор — це вже інший акорд. Та сама клавіша без нього може
    /// й зватися інакше (`Ctl-c` на українській розкладці), і її відпускання не
    /// впізнати.
    fn modifiers(&mut self, modifiers: Modifiers) {
        if std::mem::replace(&mut self.modifiers, modifiers) != modifiers {
            self.release();
        }
    }

    fn release(&mut self) {
        (self.finger, self.lifted) = (None, None);
    }
}

/// Клавіша прийшла (гачок клавіш вікна); `place` — місце, що її візьме.
pub(crate) fn down(keystroke: &Keystroke, place: Place) {
    PRESS.with_borrow_mut(|press| press.down(keystroke, place, Instant::now()));
}

pub(crate) fn up(keystroke: &Keystroke) {
    PRESS.with_borrow_mut(|press| press.up(keystroke, Instant::now()));
}

pub(crate) fn modifiers(modifiers: Modifiers) {
    PRESS.with_borrow_mut(|press| press.modifiers(modifiers));
}

/// Вікно втратило клавіатуру: відпускання воно вже не побачить.
pub(crate) fn release() {
    PRESS.with_borrow_mut(Press::release);
}

/// Клавіша, яку тримають.
pub(crate) fn finger() -> Option<Finger> {
    PRESS.with_borrow(|press| press.finger.clone())
}

/// Обробляється клавіша, яку подав ZMC, а не рука.
pub(crate) fn resending() -> bool {
    PRESS.with_borrow(|press| press.resending)
}

/// Команду кличе автоповтор утриманої клавіші, а не нове натискання.
pub(crate) fn is_repeat() -> bool {
    PRESS.with_borrow(|press| !press.resending && press.finger.as_ref().is_some_and(|finger| finger.repeat))
}

/// Подати клавішу самому: ту, що чекала в черзі, чи крок течії. Палець тут ні до
/// чого, і відпускання в неї не буде.
pub(crate) fn resend(keystroke: Keystroke, window: &mut Window, cx: &mut App) {
    let before = PRESS.with_borrow_mut(|press| std::mem::replace(&mut press.resending, true));
    window.dispatch_keystroke(keystroke, cx);
    PRESS.with_borrow_mut(|press| press.resending = before);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Keystroke {
        Keystroke::parse(name).unwrap()
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn repeat(press: &Press) -> Option<bool> {
        press.finger.as_ref().map(|finger| finger.repeat)
    }

    #[test]
    fn повтор_відрізняється_від_натискання() {
        let (mut press, now, place) = (Press::default(), Instant::now(), Place::section("viewer"));
        press.down(&key("pagedown"), place.clone(), now);
        assert_eq!(repeat(&press), Some(false));
        // Перший автоповтор приходить через пів секунди.
        press.down(&key("pagedown"), place.clone(), now + ms(500));
        assert_eq!(repeat(&press), Some(true));
        press.up(&key("pagedown"), now + ms(600));
        assert_eq!(repeat(&press), None);
        press.down(&key("pagedown"), place.clone(), now + ms(700));
        assert_eq!(repeat(&press), Some(false));
        // Автоповтор X11, відпускання якого рушій не прибрав.
        press.up(&key("pagedown"), now + ms(1200));
        press.down(&key("pagedown"), place, now + ms(1201));
        assert_eq!(repeat(&press), Some(true));
    }

    #[test]
    fn відпускається_саме_та_клавіша_або_акорд() {
        let (mut press, now, place) = (Press::default(), Instant::now(), Place::section("viewer"));
        press.down(&key("down"), place.clone(), now);
        press.down(&key("pagedown"), place.clone(), now + ms(50));
        press.up(&key("down"), now + ms(80));
        assert_eq!(repeat(&press), Some(false));
        let control = Modifiers { control: true, ..Modifiers::default() };
        press.modifiers(control);
        assert_eq!(repeat(&press), None);
        press.down(&key("ctrl-insert"), place, now + ms(100));
        press.modifiers(control);
        assert_eq!(repeat(&press), Some(false));
        press.modifiers(Modifiers::default());
        assert_eq!(repeat(&press), None);
    }

    #[test]
    fn клавіша_з_черги_пальця_не_займає() {
        let mut press = Press { resending: true, ..Press::default() };
        press.down(&key("pagedown"), Place::section("viewer"), Instant::now());
        assert_eq!(repeat(&press), None);
    }
}
