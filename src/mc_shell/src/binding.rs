//! Прив'язка вікна (bigjob window-binding WB-1, archReview261215 RC-11):
//! валіза, яку несе вікно, і її фаза. Разом зі станом зв'язку (`SessionLink`)
//! вона відповідає на все, що раніше кожна дія складала сама з `valise`,
//! `valise_started`, `restore` і `quiet()`: поточна валіза, точка
//! повернення, каталоги, які несе переїзд, чи питати перед виходом.

use mc_valise::ReturnPoint;

use super::*;
use crate::valise::ValiseState;

/// Фаза валізи вікна (WB-1.1).
enum Phase {
    /// Валізу прочитано й застосовано, а сесія вікна з нею ще не стартувала:
    /// її точка повернення чекає першої сесії (P-10.3, PJ-1.7).
    Unstarted(Option<Box<ReturnPoint>>),
    /// З нею стартувала сесія вікна, і ця сесія досі у вікні (і під час
    /// перепідключення): валіза поточна (P-13.2).
    Current,
    /// Сесія, що з нею стартувала, пішла з вікна (відібрано, вхід у новий
    /// табір): панелі — в місці цієї валізи, а поточної валізи нема.
    Former,
}

/// Валіза вікна з фазою.
struct Carried {
    state: ValiseState,
    phase: Phase,
}

/// Прив'язка вікна (WB-1.1): поля бачить лише цей модуль, тож обійти
/// відповіді хазяїна нема як.
#[derive(Default)]
pub(crate) struct Binding {
    valise: Option<Carried>,
}

impl Binding {
    /// Вхід у табір з іншою валізою чи без неї (WB-1.2): її точка повернення
    /// чекає першої сесії.
    pub(crate) fn replace(&mut self, valise: Option<(ValiseState, Option<ReturnPoint>)>) {
        self.valise = valise.map(|(state, restore)| Carried { state, phase: Phase::Unstarted(restore.map(Box::new)) });
    }

    /// Сесію вікна відкрито чи підхоплено: валіза стає поточною; точку
    /// повернення, що чекала, віддає один раз.
    pub(crate) fn start(&mut self) -> Option<ReturnPoint> {
        let carried = self.valise.as_mut()?;
        match std::mem::replace(&mut carried.phase, Phase::Current) {
            Phase::Unstarted(restore) => restore.map(|point| *point),
            Phase::Current | Phase::Former => None,
        }
    }

    /// Стан сесії скинуто (вхід у табір, сесію відібрано): поточна валіза
    /// стає колишньою; точка повернення валізи, що ще не стартувала, чекає далі.
    pub(crate) fn session_gone(&mut self) {
        if let Some(carried) = self.valise.as_mut().filter(|carried| matches!(carried.phase, Phase::Current)) {
            carried.phase = Phase::Former;
        }
    }

    /// Валіза, яку несе вікно: її файли показуються й пишуться.
    pub(crate) fn valise(&self) -> Option<&ValiseState> {
        self.valise.as_ref().map(|carried| &carried.state)
    }

    pub(crate) fn valise_mut(&mut self) -> Option<&mut ValiseState> {
        self.valise.as_mut().map(|carried| &mut carried.state)
    }

    /// Поточна валіза (P-13.2): з нею стартувала сесія, що досі у вікні.
    pub(crate) fn current(&self) -> Option<&ValiseState> {
        self.valise.as_ref().filter(|carried| matches!(carried.phase, Phase::Current)).map(|carried| &carried.state)
    }

    /// Панелі стоять у місці валізи вікна чи валізи нема: тоді переїзд несе
    /// їхні каталоги в нову сесію. Валіза, що ще не стартувала, приносить
    /// своє місце точкою повернення (P-13.3, PJ-1.7, R-30).
    pub(crate) fn carries_place(&self) -> bool {
        !self.valise.as_ref().is_some_and(|carried| matches!(carried.phase, Phase::Unstarted(_)))
    }
}

impl McShell {
    /// Чи є що питати перед виходом чи переїздом (P-13.4): лише коли вікно
    /// тримає сесію. Інакше питати нема про що (EK-4.6, R-04).
    pub(crate) fn asks_before_leaving(&self) -> bool {
        self.link.is_held()
    }

    /// Валіза, у яку пишеться точка повернення (P-12.2, PJ-1.6a): поточна, і
    /// лише поки вікно тримає сесію — вихід чи переїзд без сесії її не пишуть,
    /// як падіння Pult (EK-4.6, R-206).
    pub(crate) fn return_point_valise(&self) -> Option<&ValiseState> {
        self.binding.current().filter(|_| self.link.is_held())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valise() -> ValiseState {
        ValiseState::for_test("work")
    }

    fn point(project: &str) -> ReturnPoint {
        ReturnPoint { project: project.to_string(), ..Default::default() }
    }

    #[test]
    fn точку_повернення_віддає_перша_сесія_і_лише_раз() {
        let mut binding = Binding::default();
        binding.replace(Some((valise(), Some(point("zmc")))));
        assert!(binding.current().is_none());
        assert!(!binding.carries_place());
        assert_eq!(binding.start().map(|p| p.project), Some("zmc".to_string()));
        assert!(binding.current().is_some());
        assert!(binding.carries_place());
        assert!(binding.start().is_none());
    }

    #[test]
    fn скидання_сесії_не_чіпає_валізи_що_не_стартувала() {
        let mut binding = Binding::default();
        binding.replace(Some((valise(), Some(point("zmc")))));
        binding.session_gone();
        assert!(!binding.carries_place());
        assert_eq!(binding.start().map(|p| p.project), Some("zmc".to_string()));
    }

    #[test]
    fn колишня_валіза_не_поточна_але_несе_місце() {
        let mut binding = Binding::default();
        binding.replace(Some((valise(), None)));
        binding.start();
        binding.session_gone();
        assert!(binding.current().is_none());
        assert!(binding.valise().is_some());
        assert!(binding.carries_place());
        assert!(binding.start().is_none());
        assert!(binding.current().is_some());
    }

    #[test]
    fn без_валізи_місце_несе_завжди() {
        let mut binding = Binding::default();
        assert!(binding.carries_place());
        binding.replace(None);
        assert!(binding.carries_place());
        assert!(binding.start().is_none());
        assert!(binding.current().is_none());
    }
}
