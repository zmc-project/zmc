//! Прокрутка: документ — аркуш під вікном (SPEC GL-1).
//!
//! Екран знає своє місце — рядок, що стоїть згори, — і дія людини міняє його
//! одразу. Показане відстає від місця на лишок, і лишок тане кадр за кадром.
//! Тут — лишок і те, як він тане; де місце й що намальовано, знає екран.

use std::time::{Duration, Instant};

/// Довший за це кадр руху не надолужує (GL-2.5): аркуш їде далі, а не стрибає.
const LONGEST_STEP: Duration = Duration::from_millis(33);
/// Однакові жести, частіші за це, — повтор утриманої клавіші (GL-3.2).
const HELD_WITHIN: Duration = Duration::from_millis(60);
/// Стільки без повтору — клавішу відпустили.
const HELD_UNTIL: Duration = Duration::from_millis(150);
/// Стільки без подій — пальці з тачпада зняли (GL-3.4).
const FINGERS_UNTIL: Duration = Duration::from_millis(100);

/// Характер руху: наскільки м'яко аркуш рушає і як довго завмирає, у
/// мілісекундах (GL-2.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    pub start: f64,
    pub fade: f64,
}

/// Лишок: наскільки показане відстало від місця; плюс — показаному ще їхати до
/// кінця документа. Одиниця — та, якою екран міряє місце: рядок, а в Markdown,
/// де рядки різні заввишки, — піксель.
#[derive(Clone, Debug)]
pub struct Glide {
    rest: f64,
    /// Те саме для згладженої цілі: показане наздоганяє її, а вона — місце.
    aim: f64,
    pace: Pace,
    /// Останній кадр чи жест, з якого рух почався; `None` — аркуш стоїть.
    at: Option<Instant>,
    /// Пальці на тачпаді: до цієї миті лишок не тане.
    fingers: Option<Instant>,
    frames: u32,
    longest: Duration,
}

impl Default for Glide {
    fn default() -> Self {
        Self { rest: 0., aim: 0., pace: Pace { start: 0., fade: 0. }, at: None, fingers: None, frames: 0, longest: Duration::ZERO }
    }
}

impl Glide {
    /// Місце зсунулося на `by`: показане лишається, де було, і їде
    /// далі з тією самою швидкістю, лише шлях інший (GL-2.3).
    pub fn go(&mut self, by: f64, pace: Pace, now: Instant) {
        if by == 0. {
            return;
        }
        if self.at.is_none() {
            (self.at, self.frames, self.longest) = (Some(now), 0, Duration::ZERO);
        }
        self.fingers = None;
        let kept = self.aim + by;
        self.rest += by;
        // Швидкість — `(rest − aim) / fade`: з іншим fade та сама швидкість
        // означає інше відставання від згладженої цілі.
        self.aim = if pace.fade == self.pace.fade || self.pace.fade == 0. {
            kept
        } else {
            let aim = self.rest - (self.rest - kept) * pace.fade / self.pace.fade;
            // Через нуль — і показане проскочило б місце.
            if aim * kept < 0. { 0. } else { aim }
        };
        self.pace = pace;
    }

    /// Пальці ведуть аркуш самі: показане вже там, куди вони його привели, а до
    /// найближчого рядка — місця — лишилося `rest` (GL-3.4).
    pub fn follow(&mut self, rest: f64, pace: Pace, now: Instant) {
        if self.at.is_none() {
            (self.frames, self.longest) = (0, Duration::ZERO);
        }
        (self.rest, self.aim, self.pace) = (rest, rest, pace);
        (self.at, self.fingers) = (Some(now), Some(now + FINGERS_UNTIL));
    }

    /// Показане дорівнює місцю: перехід на назване місце (GL-2.6).
    pub fn stop(&mut self) {
        (self.rest, self.aim, self.at, self.fingers) = (0., 0., None, None);
    }

    /// Під рукою є лише стільки назад і вперед від місця (GL-4.4).
    pub fn limit(&mut self, back: f64, ahead: f64) {
        let rest = self.rest.clamp(-ahead.max(0.), back.max(0.));
        if rest != self.rest {
            self.rest = rest;
            self.aim = self.aim.clamp(-ahead.max(0.), back.max(0.));
        }
    }

    /// Кадр: лишок тане за час від попереднього. `false` — аркуш став, кадрів
    /// більше не треба. `pixel` — піксель екрана в одиницях лишку.
    pub fn frame(&mut self, now: Instant, pixel: f64) -> bool {
        let Some(at) = self.at else { return false };
        let gap = now.saturating_duration_since(at);
        self.at = Some(now);
        self.frames += 1;
        self.longest = self.longest.max(gap);
        if self.fingers.is_some_and(|until| now < until) {
            return true;
        }
        self.fingers = None;
        let was = self.rest;
        (self.rest, self.aim) = melt(self.rest, self.aim, self.pace, gap.min(LONGEST_STEP).as_secs_f64() * 1000.);
        if self.rest.abs() < pixel && self.aim.abs() < pixel && (was - self.rest).abs() < pixel {
            log::debug!("прокрутка: кадрів {}, найдовший проміжок {} мс", self.frames, self.longest.as_millis());
            self.stop();
            return false;
        }
        true
    }

    /// Скільки показаному ще їхати: показане — це місце мінус лишок.
    pub fn rest(&self) -> f64 {
        self.rest
    }

    /// Показане, коли лишок — у рядках: на скільки рядків вище за місце
    /// починається екран (мінус — нижче) і скільки пікселів верхнього рядка вже за
    /// краєм. `row` — висота рядка в пікселях екрана; лишок округлюється до
    /// пікселя один раз на весь аркуш (GL-4.2).
    pub fn above(&self, row: u32) -> (i64, u32) {
        let row = i64::from(row.max(1));
        let rest = (self.rest * row as f64).round() as i64;
        let up = (rest + row - 1).div_euclid(row);
        (up, (up * row - rest) as u32)
    }

    pub fn is_moving(&self) -> bool {
        self.at.is_some()
    }

    /// Кадрів у цьому русі й найдовший проміжок між ними (GL-4.5).
    pub fn frames(&self) -> (u32, Duration) {
        (self.frames, self.longest)
    }
}

/// Лишок і згладжена ціль за `t` мілісекунд (GL-2.2).
fn melt(rest: f64, aim: f64, pace: Pace, t: f64) -> (f64, f64) {
    let Pace { start, fade } = pace;
    let part = |time: f64| if time > 0. { (-t / time).exp() } else { 0. };
    if start <= 0. {
        return (rest * part(fade), 0.);
    }
    // Рівні сталі ділили б на нуль.
    let start = if (start - fade).abs() < fade * 0.01 { fade * 0.99 } else { start };
    let left = aim * part(start);
    if fade <= 0. {
        return (left, left);
    }
    let share = aim * start / (start - fade);
    ((rest - share) * part(fade) + share * part(start), left)
}

/// Утримана клавіша сторінки (GL-3.2): окремі натискання рахуються всі, а
/// повтор задає швидкість, а не кількість сторінок.
#[derive(Clone, Debug, Default)]
pub struct Hold {
    last: Option<(bool, Instant)>,
    held: bool,
}

impl Hold {
    /// Скільки гортає це натискання: `full` — цілий крок, `flow` — швидкість
    /// утриманої клавіші за секунду, у тих самих одиницях. Угору — мінус.
    pub fn step(&mut self, down: bool, full: f64, flow: f64, now: Instant) -> f64 {
        let gap = self.last.filter(|(way, _)| *way == down).map(|(_, at)| now.saturating_duration_since(at));
        let limit = if self.held { HELD_UNTIL } else { HELD_WITHIN };
        let gap = gap.filter(|gap| *gap <= limit);
        (self.last, self.held) = (Some((down, now)), gap.is_some());
        let step = gap.map_or(full, |gap| (flow * gap.as_secs_f64()).min(full));
        if down { step } else { -step }
    }

    /// Останнє натискання було повтором: крок — частка сторінки.
    pub fn is_held(&self) -> bool {
        self.held
    }
}

/// Частки рядка чекають, поки складуться в цілий (GL-3.5).
#[derive(Clone, Copy, Debug, Default)]
pub struct Carry(f64);

impl Carry {
    /// Цілих рядків із `by` і того, що чекало; інший напрям старе кидає.
    pub fn whole(&mut self, by: f64) -> i64 {
        if by * self.0 < 0. {
            self.0 = 0.;
        }
        self.0 += by;
        // Сума часток буває на волосину меншою за ціле.
        let whole = (self.0 + self.0.signum() * 1e-6).trunc();
        self.0 -= whole;
        whole as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn показане_в_рядках_і_пікселях() {
        let mut glide = Glide::default();
        assert_eq!(glide.above(26), (0, 0));
        // Їхати ще півтора рядка вниз: екран починається на два рядки вище, і
        // пів рядка вже за краєм.
        glide.go(1.5, WHEEL, Instant::now());
        assert_eq!(glide.above(26), (2, 13));
        glide.go(-3., WHEEL, Instant::now());
        assert_eq!(glide.above(26), (-1, 13));
        glide.go(0.5, WHEEL, Instant::now());
        assert_eq!(glide.above(26), (-1, 0));
    }

    const WHEEL: Pace = Pace { start: 15., fade: 40. };
    const PAGE: Pace = Pace { start: 30., fade: 80. };

    fn ms(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.)
    }

    /// Лишок після кожного кадру, поки аркуш не став.
    fn run(glide: &mut Glide, mut now: Instant, every: f64) -> Vec<f64> {
        let mut rests = Vec::new();
        while glide.frame(now, 1.) {
            rests.push(glide.rest());
            now += ms(every);
            assert!(rests.len() < 2000, "рух не скінчився: {glide:?}");
        }
        rests
    }

    #[test]
    fn рух_скінчується_на_місці_й_не_проскакує_його() {
        for pace in [WHEEL, PAGE, Pace { start: 40., fade: 40. }, Pace { start: 200., fade: 10. }, Pace { start: 0., fade: 40. }, Pace { start: 40., fade: 0. }] {
            for by in [78., -1000.] {
                let now = Instant::now();
                let mut glide = Glide::default();
                glide.go(by, pace, now);
                let rests = run(&mut glide, now, 1000. / 60.);
                assert!(rests.iter().all(|rest| rest * by >= 0.), "{pace:?}: {rests:?}");
                assert!(rests.windows(2).all(|pair| pair[1].abs() <= pair[0].abs()), "{pace:?}: {rests:?}");
                assert_eq!((glide.rest(), glide.is_moving()), (0., false), "{pace:?}");
            }
        }
    }

    #[test]
    fn без_характеру_руху_нема() {
        let now = Instant::now();
        let mut glide = Glide::default();
        glide.go(500., Pace { start: 0., fade: 0. }, now);
        assert!(!glide.frame(now + ms(1.), 1.) || !glide.frame(now + ms(2.), 1.));
        assert_eq!(glide.rest(), 0.);
    }

    #[test]
    fn частота_кадрів_кривої_не_міняє() {
        let now = Instant::now();
        let after = |hz: u32| {
            let mut glide = Glide::default();
            glide.go(1000., PAGE, now);
            // Чверть секунди — ціле число кадрів і на 60, і на 144.
            for frame in 1..=hz / 4 {
                glide.frame(now + Duration::from_secs(1) * frame / hz, 1.);
            }
            glide.rest()
        };
        assert!((after(60) - after(144)).abs() < 1e-3, "{} {}", after(60), after(144));
    }

    #[test]
    fn колесо_без_старту_таке_як_було() {
        let now = Instant::now();
        let mut glide = Glide::default();
        glide.go(78., Pace { start: 0., fade: 38.69 }, now);
        for frame in 1..=5 {
            glide.frame(now + Duration::from_secs(1) * frame / 60, 0.01);
            let was = 78. * 0.65f64.powi(frame as i32);
            assert!((glide.rest() - was).abs() < 0.1, "{frame}: {} {was}", glide.rest());
        }
    }

    /// Швидкість показаного: скільки пройде за мить.
    fn speed(glide: &Glide) -> f64 {
        glide.rest - melt(glide.rest, glide.aim, glide.pace, 0.001).0
    }

    #[test]
    fn новий_жест_швидкості_не_смикає() {
        for (first, then) in [(WHEEL, WHEEL), (PAGE, WHEEL), (WHEEL, PAGE)] {
            for by in [300., -40.] {
                let now = Instant::now();
                let mut glide = Glide::default();
                glide.go(300., first, now);
                for frame in 1..=3 {
                    glide.frame(now + Duration::from_secs(1) * frame / 60, 1.);
                }
                let (was, rest) = (speed(&glide), glide.rest());
                glide.go(by, then, now);
                assert_eq!(glide.rest(), rest + by);
                assert!((speed(&glide) - was).abs() < was.abs() * 0.01, "{first:?} → {then:?} на {by}: {was} і {}", speed(&glide));
            }
        }
    }

    #[test]
    fn затримка_кадру_не_дає_стрибка() {
        let now = Instant::now();
        let (mut late, mut plain) = (Glide::default(), Glide::default());
        late.go(1000., PAGE, now);
        plain.go(1000., PAGE, now);
        late.frame(now + ms(500.), 1.);
        plain.frame(now + LONGEST_STEP, 1.);
        assert_eq!(late.rest(), plain.rest());
        assert_eq!(late.frames(), (1, ms(500.)));
    }

    #[test]
    fn під_пальцями_аркуш_чекає_а_тоді_стає_на_рядок() {
        let now = Instant::now();
        let mut glide = Glide::default();
        glide.follow(9., WHEEL, now);
        assert!(glide.frame(now + ms(50.), 1.));
        assert_eq!(glide.rest(), 9.);
        assert!(glide.frame(now + ms(120.), 1.));
        assert!(glide.rest() < 9.);
        run(&mut glide, now + ms(136.), 16.);
        assert_eq!(glide.rest(), 0.);
    }

    #[test]
    fn лишок_не_більший_за_те_що_є() {
        let now = Instant::now();
        let mut glide = Glide::default();
        glide.go(1000., PAGE, now);
        glide.limit(300., 0.);
        assert_eq!(glide.rest(), 300.);
        glide.limit(400., 400.);
        assert_eq!(glide.rest(), 300.);
    }

    #[test]
    fn утримана_сторінка_тече_а_натискання_рахуються_всі() {
        let now = Instant::now();
        let (full, flow) = (40., 120.);
        for every in [25., 40.] {
            let mut hold = Hold::default();
            assert_eq!(hold.step(true, full, flow, now), full);
            // Затримка клавіатури до першого повтору.
            let first = now + ms(400.);
            assert_eq!(hold.step(true, full, flow, first), full);
            let flowed: f64 = (1..=40).map(|n| hold.step(true, full, flow, first + ms(every) * n)).sum();
            assert!((flowed - flow * every * 40. / 1000.).abs() < 0.01, "{every}: {flowed}");
            // Важкий кадр посеред повтору цілої сторінки не дає.
            assert!(hold.step(true, full, flow, first + ms(every) * 40 + ms(140.)) < full);
        }
        let mut hold = Hold::default();
        for press in 0..3 {
            assert_eq!(hold.step(true, full, flow, now + ms(120.) * press), full);
        }
        assert_eq!(hold.step(false, full, flow, now + ms(270.)), -full);
    }

    #[test]
    fn частки_рядка_складаються_в_цілий() {
        let mut carry = Carry::default();
        let rows: Vec<i64> = std::iter::repeat_n(0.3, 10).map(|by| carry.whole(by)).collect();
        assert_eq!(rows.iter().sum::<i64>(), 3, "{rows:?}");
        assert_eq!(carry.whole(-0.5), 0);
        assert_eq!(carry.whole(-0.5), -1);
        assert_eq!(carry.whole(3.), 3);
    }
}
