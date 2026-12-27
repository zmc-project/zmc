//! Плавна течія клавіш, key smooth flow (SPEC GL-3.2): клавіша, яку тримають, веде аркуш
//! рівно, доки її не відпустять. Натиснули — цілий крок одразу; досі тримають —
//! крок не завмирає, а переходить у течію. Автоповтор клавіатури тут ні до чого:
//! течія сама подає клавішу кожного кадру й каже, скільки часу минуло.
//!
//! Щоб щось потекло, його дія питає `step()`: `Whole` — зробити цілий крок,
//! `Part` — стільки, скільки набігло за цей час.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{App, Context, Keystroke, Window};

use crate::McShell;
use crate::keyplace::Place;
use crate::keypress::{self, Finger};

/// Коротше — це натискання: цілий крок і нічого більше. Довше — утримання. Крок
/// сторінки на цей час ще їде, тож течія підхоплює його на ходу.
const TAP: Duration = Duration::from_millis(200);

thread_local! {
    static FLOW: RefCell<KeysFlow> = RefCell::default();
}

/// Скільки зробити дії, яку кличе клавіша.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    Whole,
    Part(Duration),
}

#[derive(Default)]
struct KeysFlow {
    /// Натискання, яке веде течію.
    press: Option<u64>,
    /// До якої миті вже пройдено; `None` — ще не тече.
    told: Option<Instant>,
    /// Кадр замовлено.
    frame: bool,
    /// Клавішу зараз подає течія, і чи спитала дія `step()`.
    tick: bool,
    asked: bool,
}

impl KeysFlow {
    fn step(&mut self, finger: Option<&Finger>, now: Instant) -> Step {
        let Some(finger) = finger else { return Step::Whole };
        if self.tick {
            self.asked = true;
            let since = self.told.replace(now).unwrap_or(now);
            return Step::Part(now.saturating_duration_since(since));
        }
        self.press = Some(finger.id);
        self.told = None;
        // Клавішу вже тримали, коли дія до неї дійшла: цілий крок запізнився б.
        if finger.repeat { Step::Part(Duration::ZERO) } else { Step::Whole }
    }

    /// Чи веде течію клавіша, яку тримають.
    fn runs(&self, finger: Option<&Finger>) -> bool {
        self.press.is_some() && self.press == finger.map(|finger| finger.id)
    }

    /// Новий кадр: клавіша, яку час подати. Відпустили чи опинилися в іншому
    /// місці — течії кінець.
    fn next(&mut self, finger: Option<Finger>, place: &Place, now: Instant) -> Option<Keystroke> {
        self.frame = false;
        let finger = finger.filter(|finger| self.runs(Some(finger)) && finger.place == *place);
        let Some(finger) = finger else {
            self.press = None;
            return None;
        };
        if self.told.is_none() {
            // Тече від цього кадру, а не від кінця натискання: після важкого
            // кадру відпускання ще може чекати в черзі подій.
            self.told = Some(now).filter(|now| now.saturating_duration_since(finger.since) >= TAP);
            return None;
        }
        Some(finger.keystroke)
    }
}

/// Дія питає, скільки їй зробити.
pub(crate) fn step() -> Step {
    let finger = keypress::finger();
    FLOW.with_borrow_mut(|flow| {
        // Клавіша з черги — окреме натискання, яке давно скінчилося.
        let finger = finger.filter(|_| flow.tick || !keypress::resending());
        flow.step(finger.as_ref(), Instant::now())
    })
}

/// Клавіша, яку тримають, тече: її автоповтор зайвий.
pub(crate) fn runs() -> bool {
    let finger = keypress::finger();
    FLOW.with_borrow(|flow| flow.runs(finger.as_ref()))
}

/// Подати клавішу ще раз. Дія `step()` не спитала — тече вже не вона, і далі
/// йде звичайний автоповтор.
fn tick(keystroke: Keystroke, window: &mut Window, cx: &mut App) {
    FLOW.with_borrow_mut(|flow| (flow.tick, flow.asked) = (true, false));
    keypress::resend(keystroke, window, cx);
    FLOW.with_borrow_mut(|flow| {
        flow.tick = false;
        if !flow.asked {
            flow.press = None;
        }
    });
}

impl McShell {
    /// Клавіша тече — замовити наступний кадр, один на вікно.
    pub(crate) fn keep_flowing(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !FLOW.with_borrow_mut(|flow| flow.press.is_some() && !std::mem::replace(&mut flow.frame, true)) {
            return;
        }
        let this = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let Ok(place) = this.read_with(cx, |this, _| this.key_place()) else { return };
            let finger = keypress::finger();
            if let Some(keystroke) = FLOW.with_borrow_mut(|flow| flow.next(finger, &place, Instant::now())) {
                tick(keystroke, window, cx);
            }
            // Наступний кадр замовить `settle`.
            this.update(cx, |_, cx| cx.notify()).ok();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finger(id: u64, since: Instant) -> Finger {
        Finger { id, keystroke: Keystroke::parse("pagedown").unwrap(), place: Place::section("viewer"), since, repeat: false }
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn натиснули_цілий_крок_тримають_тече_рівно() {
        let (now, place) = (Instant::now(), Place::section("viewer"));
        let (mut flow, held) = (KeysFlow::default(), finger(1, now));
        assert_eq!(flow.step(Some(&held), now), Step::Whole);
        // Коротке натискання — рівно один крок.
        assert_eq!(flow.next(Some(held.clone()), &place, now + ms(190)), None);
        // Важкий кадр: чи відпустили, видно буде лише на наступному.
        assert_eq!(flow.next(Some(held.clone()), &place, now + ms(300)), None);
        let mut flowed = Duration::ZERO;
        for frame in [316, 333, 450, 466] {
            let at = now + ms(frame);
            assert!(flow.next(Some(held.clone()), &place, at).is_some());
            flow.tick = true;
            let Step::Part(part) = flow.step(Some(&held), at) else { panic!("цілий крок посеред течії") };
            flow.tick = false;
            flowed += part;
        }
        assert_eq!(flowed, ms(166));
        assert_eq!(flow.next(None, &place, now + ms(483)), None);
        assert!(!flow.runs(Some(&held)));
    }

    #[test]
    fn течія_не_переходить_в_інше_місце_й_на_інше_натискання() {
        let now = Instant::now();
        let mut flow = KeysFlow::default();
        flow.step(Some(&finger(1, now)), now);
        assert_eq!(flow.next(Some(finger(1, now)), &Place::section("editor"), now + ms(300)), None);
        assert_eq!(flow.step(Some(&finger(2, now)), now), Step::Whole);
        assert_eq!(flow.next(Some(finger(3, now)), &Place::section("viewer"), now + ms(300)), None);
        // Пізно — вже з повтору: тече одразу, без цілого кроку.
        let late = Finger { repeat: true, ..finger(4, now) };
        assert_eq!(flow.step(Some(&late), now + ms(500)), Step::Part(Duration::ZERO));
        assert_eq!(flow.step(None, now), Step::Whole);
    }
}
