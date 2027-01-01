//! Зв'язок вікна з сесією в Opsbox (doc/SPEC-zmc.md §30, розділи 3–5; SPEC
//! session-client розділ 6): на старті Pult піднімає Opsbox табору, бере
//! факти хоста й бере сесію; усе, що потребує хоста, іде викликами цієї
//! сесії.

use mc_vfs::ssh::{Question, Questions};
use std::rc::Rc;

use mc_session::{CampLink, Take, TakeError, TakeKind, Taken};
use mc_vfs::{VfsError, VfsPath};

use super::*;

/// Зв'язок із сесією (SC-6.1).
#[derive(Default)]
pub(crate) enum LinkState {
    /// Зв'язку нема: старт, сесію не взято чи відпущено.
    #[default]
    None,
    /// Вікно бере сесію `how`: чекає валізи, з'єднання чи відповіді табору.
    Connecting { how: Take },
    /// У таборі є покинуті сесії валізи: людину питають, з'єднання чекає
    /// (S-4.2). З'єднання впало, поки питали, — `camp` нема, а питання
    /// лишається: відповідь піде новим з'єднанням (SC-6.2).
    Offering { camp: Option<Rc<CampLink>> },
    /// Сесію взято.
    Held { camp: Rc<CampLink>, id: u64 },
    /// З'єднання впало: сесію беруть знову чи питають людину.
    Lost,
    /// Своя сесія `id` після обриву: спроба не вдалась, наступна — за
    /// паузою (P-5.8). Номер живе тут, доки людина не відмовилась.
    Waiting { id: u64 },
    /// Вікно закриває сесію чи лишає її (Keep).
    Closing,
}

impl LinkState {
    /// Номер взятої сесії.
    pub(crate) fn id(&self) -> Option<u64> {
        match self {
            LinkState::Held { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// Табір на живому з'єднанні.
    pub(crate) fn camp(&self) -> Option<Rc<CampLink>> {
        match self {
            LinkState::Held { camp, .. } => Some(camp.clone()),
            LinkState::Offering { camp } => camp.clone(),
            _ => None,
        }
    }
}

/// Повторне підключення до своєї сесії (P-5.8, codeReview261006 #8).
#[derive(Default)]
pub(crate) struct Reconnect {
    /// Невдалих спроб підряд: від них — пауза до наступної.
    failed: u32,
    /// Повідомлення «Reconnecting to …» з Cancel.
    notice: Option<crate::modals::Ticket>,
    /// Наступна спроба; кинута — скасована.
    timer: Option<gpui::Task<()>>,
}

impl Reconnect {
    /// Пауза перед наступною спробою: 2, 4, 8 … до 60 с.
    fn delay(&self) -> std::time::Duration {
        std::time::Duration::from_secs((1u64 << self.failed.min(6)).min(60))
    }
}

/// Сесія ще береться (SO-1.4): єдиний текст «сесії нема», крім втраченої.
pub(crate) const NOT_READY: &str = "The session is not ready yet";

/// Що Opsbox уже має на цьому з'єднанні (OP-6.2). Скидається на кожному новому
/// з'єднанні (codeReview261002 #15): після Move camp і після обриву позиція
/// того самого шляху пишеться в базу знову.
#[derive(Default)]
struct LinkCache {
    /// Точка повернення, яку сесія вже має (S-2.3).
    sent_return_point: String,
    /// Позиція Code screen, яку база Opsbox уже має: такт не пише її знову.
    saved_position: Option<(mc_vfs::VfsPath, mc_textfile::FilePos)>,
}

/// Перехідне (OP-6.3): ставиться перед наступною сесією й споживається
/// нею; скидання сесії його не чіпає.
#[derive(Default)]
pub(crate) struct Pending {
    /// Каталоги панелей, які Move camp везе в новий табір; `None` на місці
    /// каталогу — домівка нового хоста.
    dirs: Option<[Option<mc_vfs::VfsPath>; 2]>,
    /// Проєкт, заради якого людина перейшла в його валізу (A-7.2): стає
    /// поточним у новій сесії.
    project: Option<ProjectPick>,
}

/// Проєкт іншої валізи, вибраний у вікні валіз.
pub(crate) struct ProjectPick {
    pub(crate) name: String,
    /// Після вибору — його chats (PJ-2.1).
    pub(crate) chats: bool,
}

impl Pending {
    /// Каталоги панелей — у новий табір. Будує лише `carry_panels`: чи
    /// панелі в місці валізи вікна, знає прив'язка (WB-1.3).
    fn dirs(dirs: [mc_vfs::VfsPath; 2]) -> Self {
        Self { dirs: Some(dirs.map(Some)), project: None }
    }

    /// Вибраний проєкт — у валізу, в яку йде вікно.
    pub(crate) fn project(project: Option<ProjectPick>) -> Self {
        Self { dirs: None, project }
    }

    /// Те саме для Move camp у табір `camp` (P-13.3): каталоги — як їх видно
    /// звідти.
    pub(crate) fn moved_to(self, camp: &crate::camp::Camp) -> Self {
        Self { dirs: self.dirs.map(|dirs| dirs.map(|dir| dir.and_then(|dir| camp.carried(&dir)))), ..self }
    }
}

/// Сесія не встановилась чи дісталась іншій: що Move camp ніс, людину вже
/// не чекає (`take_offer`).
pub(crate) enum Waiting {
    /// Нова сесія на з'єднанні, що питало про покинуті.
    Offered(Rc<CampLink>),
    /// З'єднання, що питало, вже нема.
    Lost,
}

/// Зв'язок вікна з сесією в Opsbox (SO-1.1): стан з'єднання, сесія, повторні
/// спроби, «The session is lost», кеш з'єднання й покоління. Поля бачить лише
/// модуль `link`; решта вікна — методами й входами `require`/`quiet`.
#[derive(Default)]
pub(crate) struct SessionLink {
    state: LinkState,
    /// Сесія Opsbox вікна: живе довше за з'єднання (EN-8).
    session: mc_session::Session,
    /// Повторне підключення до своєї сесії: скільки спроб уже не вдалось,
    /// повідомлення «Reconnecting» і таймер наступної (P-5.8).
    reconnect: Reconnect,
    /// «The session is lost»: його знімає вхід у новий табір (TS-10.2).
    lost: Option<crate::modals::Ticket>,
    /// Сесії нема й не буде без людини — чому (перший рядок питання «Open a
    /// new session?», PT-5.4): Opsbox помер разом із нею, перше з'єднання не
    /// вдалося, відмова версії, сесію підхопило інше вікно (CE-5.1, DR-463).
    /// Валіза, що не відкрилась на старті, сюди не веде: вікно відкриває
    /// локальний табір без валізи (WB-2.3). Питання повертається на першу ж дію,
    /// що потребує сесії, — вікно не лишається без сесії й без виходу.
    gone: Option<String>,
    /// Питання вже ставилось: після скасованого виходу — знову, щойно екран
    /// вільний. Причину, показану повідомленням, питання не наздоганяє.
    gone_asked: bool,
    cache: LinkCache,
    pending: Pending,
    /// Людина вже відповіла на список покинутих сесій, а з'єднання, що
    /// питало, впало: нове з'єднання бере нову сесію без повторного
    /// питання (SC-6.2, R-59).
    offer_answered: bool,
    /// Покоління зв'язку (перепідключення) — адресат `Target::Link`.
    generation: u64,
    /// Подання фактів хоста сесії для панелей (EN-8.1): будується з фактів
    /// сесії лише після їхньої зміни.
    facts: std::cell::RefCell<Option<(mc_session::Session, u64, std::sync::Arc<mc_panel::Host>)>>,
}

impl SessionLink {
    /// Сесія, поки з'єднання є (EN-8.4): вона бере поточне з'єднання на
    /// кожному виклику.
    fn quiet(&self) -> Option<mc_session::Session> {
        self.session.id().map(|_| self.session.clone())
    }

    /// Номер взятої сесії.
    pub(crate) fn id(&self) -> Option<u64> {
        self.state.id()
    }

    /// Табір на живому з'єднанні.
    pub(crate) fn camp(&self) -> Option<Rc<CampLink>> {
        self.state.camp()
    }

    pub(crate) fn is_held(&self) -> bool {
        matches!(self.state, LinkState::Held { .. })
    }

    /// Вікно закриває сесію чи лишає її.
    pub(crate) fn is_closing(&self) -> bool {
        matches!(self.state, LinkState::Closing)
    }

    /// Табір питає людину про покинуті сесії.
    pub(crate) fn is_offering(&self) -> bool {
        matches!(self.state, LinkState::Offering { .. })
    }

    /// Табір, що питає про покинуті сесії.
    pub(crate) fn offering_camp(&self) -> Option<Rc<CampLink>> {
        match &self.state {
            LinkState::Offering { camp } => camp.clone(),
            _ => None,
        }
    }

    /// З'єднання чекає відповіді людини про покинуті сесії (S-4.2).
    pub(crate) fn offer(&mut self, camp: Rc<CampLink>) {
        self.state = LinkState::Offering { camp: Some(camp) };
    }

    /// Відповідь про покинуті сесії: з'єднання, що питало, чи вже жодного.
    /// Інший стан лишається як є (`None`).
    /// Нове з'єднання після відповіді на список, даної на мертвому: питання
    /// вже було (SC-6.2, R-59).
    pub(crate) fn mark_offer_answered(&mut self) {
        self.offer_answered = true;
    }

    pub(crate) fn take_offer(&mut self) -> Option<Waiting> {
        match std::mem::take(&mut self.state) {
            LinkState::Offering { camp: Some(camp) } => Some(Waiting::Offered(camp)),
            LinkState::Offering { camp: None } | LinkState::Lost => Some(Waiting::Lost),
            other => {
                self.state = other;
                None
            }
        }
    }

    /// Зв'язку нема: сесію не взято чи її взяло інше вікно.
    pub(crate) fn clear(&mut self) {
        self.state = LinkState::None;
    }

    /// Сесії нема й не буде без людини (CE-5.1).
    pub(crate) fn gone(&self) -> bool {
        self.gone.is_some()
    }

    /// Чому сесії нема — текстом, де помилка йде в текст (відповідь
    /// `zmc-cmd`, читання каталогу, SO-1.4): причина, коли сесії не буде, інакше
    /// «The session is not ready yet» (CE-5.1).
    pub(crate) fn absent_text(&self) -> String {
        self.gone.clone().unwrap_or_else(|| NOT_READY.to_string())
    }

    /// Сесії не буде, і питання про нову вже ставилось: його повторює
    /// вільний екран (вихід після «No» скасовано).
    pub(crate) fn gone_asked(&self) -> bool {
        self.gone.is_some() && self.gone_asked
    }

    /// «The session is lost» на екрані.
    pub(crate) fn notice_open(&self) -> bool {
        self.lost.is_some()
    }

    /// Покоління зв'язку.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Нове покоління: відповіді старого зв'язку стають нічиїми.
    pub(crate) fn bump(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Чи це сесія вікна (біндер валізи після переїзду чужої не чіпає).
    pub(crate) fn is_session(&self, session: &mc_session::Session) -> bool {
        self.session.same(session)
    }

    /// Точку повернення `text` треба слати: сесія її ще не має. Запам'ятовує
    /// як надіслану.
    pub(crate) fn return_point_unsent(&mut self, text: &str) -> bool {
        if self.cache.sent_return_point == text {
            return false;
        }
        self.cache.sent_return_point = text.to_string();
        true
    }

    /// Підхоплена сесія вже має свою точку повернення.
    pub(crate) fn return_point_known(&mut self, text: String) {
        self.cache.sent_return_point = text;
    }

    /// Позицію `pos` файла `path` треба писати: база Opsbox її ще не має.
    /// Запам'ятовує як записану.
    pub(crate) fn position_unsaved(&mut self, path: &mc_vfs::VfsPath, pos: &mc_textfile::FilePos) -> bool {
        if self.cache.saved_position.as_ref().is_some_and(|(saved, at)| saved == path && at == pos) {
            return false;
        }
        self.cache.saved_position = Some((path.clone(), pos.clone()));
        true
    }

    /// Каталоги, які Move camp привіз у цю сесію.
    pub(crate) fn take_pending_dirs(&mut self) -> Option<[Option<mc_vfs::VfsPath>; 2]> {
        self.pending.dirs.take()
    }

    /// Проєкт, по який вікно прийшло в цю сесію.
    pub(crate) fn take_pending_project(&mut self) -> Option<ProjectPick> {
        self.pending.project.take()
    }

}

/// Куди вікно переходить (SPEC transitions TS-10.1): табір, валіза, як
/// брати сесію і що відкрити в новій. Будується до входу — з готовою
/// валізою.
pub(crate) struct Destination {
    pub(crate) camp: crate::camp::Camp,
    pub(crate) valise: NewValise,
    pub(crate) take: Take,
    pub(crate) pending: Pending,
}

/// Валіза нового табору.
pub(crate) enum NewValise {
    /// Та сама (Move camp, втрачена сесія, підхоплення з тією самою).
    Same,
    /// Інша чи жодна (Switch, підхоплення з іншою, перший запуск).
    Replace(Option<Box<crate::valise::OpenedValise>>),
}

/// Що робити зі старою сесією на вході.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Leave {
    /// Закрити.
    Close,
    /// Лишити без вікна (Keep): її можна підхопити.
    Keep,
    /// Старої нема (перший запуск, Opsbox помер разом із нею).
    Gone,
}

impl McShell {
    /// Що переїзд несе в нову сесію (Move camp, «Open a new session?»):
    /// каталоги панелей, коли вони в місці валізи вікна (WB-1.3, R-30).
    pub(crate) fn carry_panels(&self) -> Pending {
        if !self.binding.carries_place() {
            return Pending::default();
        }
        Pending::dirs([Side::Left, Side::Right].map(|side| self.list(side).cwd.clone()))
    }

    /// Вхід у новий табір (TS-10.2) — один крок для першого запуску,
    /// Switch, Move, підхоплення й «The session is lost → Yes»: зняти
    /// очікування й «The session is lost», відпустити стару сесію, скинути
    /// стан сесії, замінити табір і валізу цілком і взяти сесію.
    pub(crate) fn enter_camp(&mut self, destination: Destination, leave: Leave, cx: &mut Context<Self>) {
        self.reconnect_done(cx);
        self.link.gone = None;
        self.link.gone_asked = false;
        if let Some(lost) = self.link.lost.take() {
            self.dismiss(lost, cx);
        }
        // Своя сесія, якої зв'язок не тримає (обрив під час питань
        // закриття), — закрити окремим коротким з'єднанням зі старим табором.
        let unheld = match self.link.state {
            LinkState::Waiting { id } | LinkState::Connecting { how: Take::Resume(id) } => Some(id),
            _ => None,
        };
        match self.release_link(leave == Leave::Keep) {
            Some(release) if leave != Leave::Gone => cx.spawn(async move |_, _| release.await).detach(),
            Some(_) => {}
            None => {
                if let (Leave::Close, Some(id)) = (leave, unheld) {
                    self.close_unheld(self.camp.clone(), id, cx);
                }
            }
        }
        self.link.state = LinkState::None;
        self.reset_session_state(cx);
        let Destination { camp, valise, take, pending } = destination;
        self.camp = camp;
        // Hotlist, історії й projects — лише з новою валізою: Move і
        // втрачена сесія беруть їх із вікна.
        if let NewValise::Replace(opened) = valise {
            self.apply_valise(opened.map(|opened| *opened), cx);
        }
        self.link.pending = pending;
        self.connect_attach(take, cx);
        cx.notify();
    }

    /// Закрити свою сесію `id` у таборі `camp`, якої зв'язок уже не тримає
    /// (TS-10.2), тим самим шляхом, що F8 у списку сесій. Її тримає вікно —
    /// людині: вона доживе до межі простою.
    fn close_unheld(&mut self, camp: crate::camp::Camp, id: u64, cx: &mut Context<Self>) {
        let closing = self.closing_unheld(camp, id, cx);
        cx.spawn(async move |this, cx| {
            let closed = closing.await;
            this.update(cx, |this, cx| {
                match closed {
                    Ok(mc_session::SessionClosed::Held { .. }) => {
                        this.modals.message("Session", UNHELD_NOT_CLOSED);
                    }
                    Ok(_) => {}
                    // Невдача — як F8 у списку сесій (SC-4.5, PT-5.5, R-35):
                    // людина знає, що стара сесія живе далі.
                    Err(err) => this.notice(format!("Cannot close the session: {err}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Закриття своєї сесії `id`, якої зв'язок не тримає, коротким
    /// з'єднанням із табором `camp`: що відповів табір (`Held` — не закрито,
    /// бо її тримає вікно, PT-5.5; сесії вже нема — те саме, що закрито) чи
    /// чому до нього не дійшло.
    fn closing_unheld(&mut self, camp: crate::camp::Camp, id: u64, cx: &mut Context<Self>) -> futures::future::LocalBoxFuture<'static, Result<mc_session::SessionClosed, String>> {
        let questions = self.ssh_questions(cx);
        let connecting = camp.connect(None, questions, |_| {});
        let machine = crate::pickup::machine_name();
        Box::pin(async move {
            let (connection, driver) = connecting.await.map_err(|err| err.to_string())?;
            let closing = async {
                let link = CampLink::hello(connection, &machine).await.map_err(|err| err.to_string())?;
                link.close_session(id).await.map_err(|err| err.to_string())
            };
            futures::pin_mut!(closing, driver);
            match futures::future::select(closing, driver).await {
                futures::future::Either::Left((closed, _)) => closed,
                futures::future::Either::Right(_) => Err("the connection is closed".to_string()),
            }
        })
    }

    /// Сесія не встановилась: каталоги й екрани, які несли в неї, не
    /// дістаються наступній (іншому переїзду чи валізі).
    fn forget_pending_session(&mut self) {
        self.link.pending = Pending::default();
    }

    /// Нове з'єднання з Opsbox: нова сесія чи своя `resume` (P-5.8).
    fn connect_link(&mut self, resume: Option<u64>, cx: &mut Context<Self>) {
        self.connect_attach(resume.map_or(Take::New, Take::Resume), cx);
    }

    /// Нове з'єднання з Opsbox, щоб узяти сесію `how`: нову, свою після
    /// обриву чи підхоплену (S-5.1).
    pub(crate) fn connect_attach(&mut self, how: Take, cx: &mut Context<Self>) {
        self.link.offer_answered = false;
        self.link.state = LinkState::Connecting { how };
        // Спроба — свій адресат: Cancel чи новіша спроба тим часом роблять її
        // відповідь нічиєю (codeReview261009 #7).
        let link = crate::targets::Target::Link(self.link.bump());
        let route = how.route();
        // Як з'єднатися, знає табір: Opsbox цієї машини чи хост через SSH
        // (розділ 9) — `ssh`, установка, прокинутий сокет.
        let questions = self.ssh_questions(cx);
        // Довге з'єднання (віддалений табір) — із заглушкою: Esc на ній —
        // гілка збою спроби без повідомлення (SO-1.8). Її підпис каже, коли
        // чекати доводиться встановлення, а не з'єднання (P-9.3).
        if let Some(text) = self.camp.connecting() {
            let notice = self.wait_notice(text.clone(), cx);
            let (title, camp) = (notice.title(), self.camp.clone());
            let connecting = self.camp.connect(route, questions, move |step| {
                title.set(match step {
                    mc_session::remote::Step::Installing(percent) => camp.installing(percent),
                    mc_session::remote::Step::Installed => text.clone(),
                });
            });
            self.wait_noted(Some(link), notice, connecting, move |this, cx| this.connect_cancelled(how, cx), move |this, connected, cx| this.connect_landed(how, connected, cx), cx);
            return;
        }
        let connecting = self.camp.connect(route, questions, |_| {});
        cx.notify();
        cx.spawn(async move |this, cx| {
            let connected = connecting.await;
            this.update(cx, |this, cx| {
                if this.still(&link) {
                    this.connect_landed(how, connected, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Відповідь спроби з'єднання, що ще своя.
    fn connect_landed(&mut self, how: Take, connected: Result<(mc_session::Connection, mc_session::Driver), VfsError>, cx: &mut Context<Self>) {
        match connected {
            Ok((connection, driver)) => self.link_established(connection, driver, how, cx),
            // Людина відмовилась відповідати `ssh` — те саме, що Esc.
            Err(VfsError::Cancelled) => self.connect_cancelled(how, cx),
            Err(err) => {
                let err = err.to_string();
                if let Take::Resume(id) = how {
                    return self.reconnect_later(id, err, cx);
                }
                self.link.state = LinkState::None;
                self.forget_pending_session();
                self.session_wont_come(err.clone());
                self.modals.error(err);
            }
        }
    }

    /// Esc на заглушці з'єднання (SO-1.8): гілка збою спроби без
    /// повідомлення про помилку, а пізня відповідь — нічия. Своя сесія після
    /// обриву — наступна спроба за таймером: кинути її можна лише Cancel у
    /// «Reconnecting to …».
    fn connect_cancelled(&mut self, how: Take, cx: &mut Context<Self>) {
        self.link.bump();
        if let Take::Resume(id) = how {
            return self.reconnect_later(id, "Cancelled".into(), cx);
        }
        self.link.state = LinkState::None;
        self.forget_pending_session();
        cx.notify();
    }

    /// З'єднання є: рукостискання, потім сесія. Нова сесія спершу питає, чи
    /// нема в таборі покинутої сесії тієї самої валізи чи, без валізи,
    /// покинутої сесії без валізи (S-4.2, DR-133).
    fn link_established(&mut self, connection: mc_session::Connection, driver: mc_session::Driver, how: Take, cx: &mut Context<Self>) {
        let generation = self.link.bump();
        // Нове з'єднання — нова чи знову та сама сесія: точку повернення їй
        // слати наново (codeReview261002 #15).
        self.link.cache = Default::default();
        // З'єднання скінчилось — підключитися знову (P-5.8).
        cx.spawn(async move |this, cx| {
            let _ = driver.await;
            this.update(cx, |this, cx| this.link_lost(generation, cx)).ok();
        })
        .detach();
        let machine = crate::pickup::machine_name();
        cx.spawn(async move |this, cx| {
            let camp = CampLink::hello(connection, &machine).await;
            this.update(cx, |this, cx| {
                if !this.still(&crate::targets::Target::Link(generation)) {
                    return;
                }
                match camp {
                    Ok(camp) => {
                        let camp = Rc::new(camp);
                        if how == Take::New && !std::mem::take(&mut this.link.offer_answered) {
                            this.ask_abandoned(camp, generation, cx);
                        } else {
                            this.begin_session(camp, generation, how, cx);
                        }
                    }
                    Err(err) => this.take_failed(how, err, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Узяти сесію `how` на з'єднанні з табором `camp` (SC-3.1).
    pub(crate) fn begin_session(&mut self, camp: Rc<CampLink>, generation: u64, how: Take, cx: &mut Context<Self>) {
        self.link.state = LinkState::Connecting { how };
        let taking = {
            let camp = camp.clone();
            async move { camp.take(how, crate::pickup::window_number()).await }
        };
        cx.spawn(async move |this, cx| {
            let taken = taking.await;
            this.update(cx, |this, cx| {
                if !this.still(&crate::targets::Target::Link(generation)) {
                    return;
                }
                match taken {
                    Ok(taken) => this.session_taken(camp, taken, cx),
                    Err(err) => this.take_failed(how, err, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Сесію взято (SC-6.3): один шлях для нової, своєї після обриву й
    /// підхопленої.
    fn session_taken(&mut self, camp: Rc<CampLink>, taken: Taken, cx: &mut Context<Self>) {
        let home = camp.info().home.clone();
        let Taken { host, id, kind, return_point } = taken;
        self.reconnect_done(cx);
        // Сесія є: причина, чому її не буде, — вже не правда (CE-5.1).
        self.link.gone = None;
        self.link.gone_asked = false;
        let info = camp.info().clone();
        if kind == TakeKind::Resumed {
            self.link.session.set_host_info_resumed(info);
            // Своя сесія після обриву (P-5.8): та сама сесія вікна, її
            // дзеркала переприв'язує вона сама (EN-8.3). Opsbox подій не
            // накопичував, тож панелі перечитуються — після `rebind`, що першим
            // кроком прив'язує сесію: раніше читання бачило «нема сесії».
            self.link.state = LinkState::Held { camp, id };
            // Переприв'язку веде сесія (SPEC transitions TS-12): кінець — подія
            // `Rebound`. Питання операцій і Runs старого з'єднання знімають
            // повтори з тими самими номерами й знімок Run.
            let rebinding = self.link.session.rebind(host, id);
            cx.spawn(async move |_, _| rebinding.await).detach();
            return;
        }
        // Opsbox перезапускався (EK-5.7): процесів сесії вже нема — Runs
        // скінчено, екрани файлів відкриються наново з її списку.
        if kind == TakeKind::Restored {
            // Запуски, що чекали, і дзеркала Shells старої сесії — кінець з
            // причиною (PT-2.21). Відповіді запусків приходять до замикань,
            // що чекають старої сесії, а вікно зараз візьме нову: причину
            // людині показує саме вікно, одним повідомленням (PT-4.6).
            // Що саме не стартувало — окремим рядком (CE-4.5, R-509).
            let restarted = self.link.session.restored();
            let mut lines = Vec::new();
            if restarted.runs > 0 {
                lines.push(format!("The command did not start: {}", mc_session::RESTARTED));
            }
            if restarted.shells > 0 {
                lines.push(format!("The shell did not start: {}", mc_session::RESTARTED));
            }
            if !lines.is_empty() {
                self.startup_shell = None;
                self.modals.error(lines.join("\n"));
            }
            self.shells_lost(cx);
            self.runs_lost(cx);
            self.ops_lost(cx);
            self.drop_all_screens(cx);
        }
        // Нова, підхоплена й піднята з диска — нова сесія вікна.
        self.link.session = mc_session::Session::new();
        self.link.session.set_host_info(info);
        self.link.session.bind(host, id);
        self.listen_live(cx);
        self.link.state = LinkState::Held { camp, id };
        // Каталоги панелей нової сесії — відповідь табору.
        let dirs = self.camp.panel_dirs([Side::Left, Side::Right].map(|side| self.list(side).cwd.clone()), &home);
        let start = match kind {
            TakeKind::PickedUp | TakeKind::Restored => {
                self.link.session.adopt_later();
                crate::valise::Start::PickedUp { dirs, return_point }
            }
            _ => crate::valise::Start::Opened { dirs },
        };
        self.session_started(start, cx);
    }

    /// Події сесії (EN-8.3): дзеркала, яких вікно ще не знає. Задача живе,
    /// доки живе сесія. Подія старої сесії у вікні, що вже в новому світі,
    /// не виконується (TS-12.4).
    fn listen_live(&mut self, cx: &mut Context<Self>) {
        let Some(mut events) = self.link.session.events() else { return };
        let world = self.modals.world();
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| if !this.in_world(world) {} else { match event {
                    mc_session::SessionEvent::RunAdopted(mirror, info, events) => this.adopt_run(mirror, info, events, cx),
                    mc_session::SessionEvent::ShellAdopted(mirror, info, events) => this.adopt_shell(mirror, info, events, cx),
                    mc_session::SessionEvent::OperationAdopted(mirror, info, progress, requests) => {
                        this.launch_operation(crate::operations::OpLaunch::Adopted { mirror, info, progress, requests }, cx);
                    }
                    mc_session::SessionEvent::Spawn(work) => cx.spawn(async move |_, _| work.await).detach(),
                    mc_session::SessionEvent::Rebound => this.live_rebound(cx),
                    mc_session::SessionEvent::RunChanged(id) => {
                        if let Some(run) = this.session.shell.runs.get_mut(id) {
                            run.changed_unseen();
                        }
                        cx.notify();
                    }
                } });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Своя сесія переприв'язалась (TS-12.4): панелі — перечитати, стеження
    /// — наново. Дзеркала Runs, полотна й документи підключились самі.
    fn live_rebound(&mut self, cx: &mut Context<Self>) {
        // Середовище Parent — одразу, як після старту Runner (R-34).
        self.link.session.refresh_host_env();
        for side in [Side::Left, Side::Right] {
            self.content_mut(side).watch = None;
            self.reload_panel(side, cx);
        }
        cx.notify();
    }

    /// Сесію не взято (SC-3.1): що далі — за видом відмови.
    fn take_failed(&mut self, how: Take, err: TakeError, cx: &mut Context<Self>) {
        self.link.state = LinkState::None;
        // Чекати далі — лише коли своя сесія просто не відповіла; решта
        // відмов кінчає очікування.
        if !matches!((how, &err), (Take::Resume(_), TakeError::Connect(_))) {
            self.reconnect_done(cx);
        }
        match err {
            TakeError::Busy { machine } => {
                let Take::Pickup { id, .. } = how else {
                    return;
                };
                let on = if machine.is_empty() { String::new() } else { format!(" (on {machine})") };
                self.modals.show(crate::query::QueryDialog::new("Session", format!("The session is open in another window{on}.\nTake it from that window?"), &["&Yes", "&No"], 1, false, move |this, answer, _, cx| {
                    this.answer_pickup_take(answer == Some(0), id, cx);
                }).boxed());
            }
            // Сесію закрив процес Opsbox: причина (PT-5.4).
            TakeError::Ended(why) => self.session_ended(how, why.text(), cx),
            // Сесію підхопило інше вікно (S-5.3).
            TakeError::Taken => self.session_taken_over(cx),
            // Номера сесії процес не знає: Opsbox помер і піднявся новий (P-4.8).
            TakeError::NoSession => self.session_ended(how, SESSION_LOST, cx),
            TakeError::Version { .. } => {
                self.forget_pending_session();
                self.session_wont_come(mc_session::VERSION_MESSAGE);
                self.modals.error(mc_session::VERSION_MESSAGE);
            }
            TakeError::Connect(err) => {
                let why = format!("The host process does not answer\n{err}");
                if let Take::Resume(id) = how {
                    return self.reconnect_later(id, why, cx);
                }
                self.forget_pending_session();
                self.session_wont_come(why.clone());
                self.modals.error(why);
            }
        }
        cx.notify();
    }

    /// З'єднання з Opsbox обірвалось (обрив чи смерть Opsbox): не
    /// під час виходу — підключитися знову й узяти ту саму сесію.
    fn link_lost(&mut self, generation: u64, cx: &mut Context<Self>) {
        if !self.still(&crate::targets::Target::Link(generation)) {
            return;
        }
        match std::mem::take(&mut self.link.state) {
            LinkState::Held { id, .. } => {
                self.link.session.unbind();
                self.link.state = LinkState::Lost;
                // Нове з'єднання дасть полотнам повний кадр: він — не вивід
                // без людини (S-2.4, shown SH-5.1, R-112).
                for run in &mut self.session.shell.runs.list {
                    run.prime();
                }
                for shell in &mut self.session.shell.shells.list {
                    shell.prime();
                }
                self.connect_link(Some(id), cx);
            }
            // Питали про покинуті сесії на з'єднанні, якого вже нема (SC-6.2):
            // питання лишається, а відповідь людини піде новим з'єднанням.
            LinkState::Offering { .. } => self.link.state = LinkState::Offering { camp: None },
            // Узяття ще в дорозі: про обрив скаже його відповідь.
            other => self.link.state = other,
        }
    }

    /// Спроба взяти свою сесію `id` після обриву не вдалась: номер лишається,
    /// наступна спроба — за паузою, що росте; людина бачить, що вікно
    /// чекає, і може не чекати.
    fn reconnect_later(&mut self, id: u64, reason: String, cx: &mut Context<Self>) {
        self.link.reconnect.failed += 1;
        let delay = self.link.reconnect.delay();
        self.link.state = LinkState::Waiting { id };
        let host = self.camp.label();
        if let Some(notice) = self.link.reconnect.notice.take() {
            self.dismiss(notice, cx);
        }
        // Повідомлення, зняте ззовні (підключились, нова спроба), — уже не
        // своє: Cancel лише свого, поточного.
        let attempt = self.link.reconnect.failed;
        // Діалог вікна: зміна сесії його не знімає (TS-2.2).
        self.link.reconnect.notice = Some(self.modals.show_window(crate::query::QueryDialog::new("Connection", format!("Reconnecting to {host} in {} s
{reason}", delay.as_secs()), &["&Cancel"], 0, false, move |this, _, window, cx| {
            if this.link.reconnect.notice.is_some() && this.link.reconnect.failed == attempt {
                this.reconnect_cancel(window, cx);
            }
        }).boxed()));
        self.link.reconnect.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if matches!(this.link.state, LinkState::Waiting { id: waiting } if waiting == id) {
                    this.connect_attach(Take::Resume(id), cx);
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Підключились знову чи перестали чекати: повідомлення й таймер — геть.
    fn reconnect_done(&mut self, cx: &mut Context<Self>) {
        if let Some(notice) = self.link.reconnect.notice.take() {
            self.dismiss(notice, cx);
        }
        self.link.reconnect = Reconnect::default();
    }

    /// Cancel у «Reconnecting to …»: своєї сесії вікно більше не чекає. Вона
    /// лишається на хості покинутою (її можна підхопити, S-4.1), а вікно —
    /// з новою сесією, як після втраченої (PRD §11).
    pub(crate) fn reconnect_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.link.reconnect.notice = None;
        self.reconnect_done(cx);
        self.link.state = LinkState::None;
        // Спроба, що вже йде, нової сесії не зачепить.
        self.link.bump();
        self.answer_session_lost(true, window, cx);
    }

    /// Сесії, яку брали, нема — `why` (PT-5.4): своєї — питання «Open a new
    /// session?»; підхопленої — повідомлення й нова сесія.
    fn session_ended(&mut self, how: Take, why: &'static str, cx: &mut Context<Self>) {
        if matches!(how, Take::Resume(_)) {
            self.link.state = LinkState::Lost;
            self.session_lost(why, cx);
        } else {
            self.modals.message("Session", why);
            self.connect_attach(Take::New, cx);
        }
    }

    /// Своєї сесії нема й не буде — `why`: Opsbox помер разом із нею (P-4.8)
    /// чи сам її закрив (PT-5.4). Що далі — вирішує людина. Квиток — у вікні:
    /// вхід у новий табір знімає діалог (TS-10.2).
    fn session_lost(&mut self, why: &str, cx: &mut Context<Self>) {
        self.link.gone = Some(why.to_string());
        self.link.gone_asked = true;
        if let Some(old) = self.link.lost.take() {
            self.dismiss(old, cx);
        }
        self.link.lost = Some(self.modals.show_window(crate::query::QueryDialog::ended("Error", format!("{why}\nOpen a new session?"), &["&Yes", "&No"], 0, true, move |this, answer, end, window, cx| {
            // Знято входом — відповідати нема чого.
            if end != crate::dialog::DialogEnd::Dismissed {
                this.link.lost = None;
                this.answer_session_lost(answer == Some(0), window, cx);
            }
        }).boxed()));
        cx.notify();
    }

    /// Відповідь на «Open a new session?»: Yes — нова сесія в цьому вікні з
    /// тією самою валізою, з порожнім списком файлів (EK-6.4); No — вікно
    /// закривається.
    pub(crate) fn answer_session_lost(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !yes {
            // Сесію втрачено — вихід без питань і без leftoff (EK-4.6): той
            // самий вхід, що й F10, а не крок виходу з питаннями (R-196).
            self.quit_cancel();
            self.quit_cmd(true, window, cx);
            return;
        }
        // Той самий вхід з тим самим табором (TS-10.2): та сама валіза, тож
        // панелі лишаються, де людина була, як на Move camp (R-108); валіза,
        // що ще не стартувала, — у своїй точці повернення (WB-1.3).
        let pending = self.carry_panels();
        let destination = Destination { camp: self.camp.clone(), valise: NewValise::Same, take: Take::New, pending };
        self.enter_camp(destination, Leave::Gone, cx);
    }

    /// Дія потребує сесії, а її нема: сесія втрачена — знову питання «Open a
    /// new session?» (відповідь No могла скінчитися скасованим виходом);
    /// інакше сесія ще береться.
    pub(crate) fn no_session(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.link.gone.clone() {
            if self.link.lost.is_none() {
                self.session_lost(&why, cx);
            }
        } else {
            self.modals.error(NOT_READY);
        }
        cx.notify();
    }

    /// Сесії не буде без людини — `why` (CE-5.1, R-102): причину людина
    /// вже бачить повідомленням, а перша дія, що потребує сесії, питає «Open
    /// a new session?» з нею ж, а не «not ready yet».
    pub(crate) fn session_wont_come(&mut self, why: impl Into<String>) {
        self.link.gone = Some(why.into());
        self.link.gone_asked = false;
    }

    /// Сесія для службового, де мовчати правильно (SO-1.4): рендер і кеш
    /// фактів хоста, запис позиції файла й точки повернення, стеження,
    /// звільнення.
    pub(crate) fn quiet(&self) -> Option<mc_session::Session> {
        self.link.quiet()
    }

    /// Факти хоста табору (EN-8.1): живуть у сесії; без них — «невідомо».
    pub(crate) fn host_facts(&self) -> std::sync::Arc<mc_panel::Host> {
        let session = &self.link.session;
        let rev = session.facts_rev();
        if let Some((cached, known, facts)) = self.link.facts.borrow().as_ref()
            && cached.same(session)
            && *known == rev
        {
            return facts.clone();
        }
        let facts = std::sync::Arc::new(session.host_info().map(|info| mc_panel::Host::new(host_facts(&info))).unwrap_or_default());
        *self.link.facts.borrow_mut() = Some((session.clone(), rev, facts.clone()));
        facts
    }

    /// Значення `$name` для Pult (SPEC §43.4): середовище хоста з фактів.
    /// Змінних Parent shell там ще нема (Parent не стартував, не відповів) —
    /// сесія питає знову, а це розкриття бере середовище Opsbox (PT-4.7).
    pub(crate) fn host_var(&self, name: &str) -> Option<String> {
        if let Some(session) = self.quiet() {
            session.want_host_env();
        }
        self.host_facts().env(name)
    }

    /// Каталог панелі з Opsbox (P-6.1, SC-2.6, PT-6.21): `Panel.open` і, з
    /// `watch`, конвеєром стеження на відкритому — одним пакетом; чекати
    /// лише прочитаного. Без сесії відкритого нема, а прочитане — помилка.
    pub(crate) fn open_dir(&self, path: VfsPath, watch: bool) -> (Option<crate::panelload::Opened>, impl std::future::Future<Output = Result<mc_panel::Listing, VfsError>> + 'static + use<>) {
        let found = self.quiet().map(|host| host.panel().open(&path, mc_panel::cd_follows_links()));
        let (opened, reply) = match found {
            Some(mc_session::Found { object, reply }) => (Some(crate::panelload::Opened::new(object, watch)), Some(reply)),
            None => (None, None),
        };
        let absent = self.link.absent_text();
        let read = async move {
            let Some(reply) = reply else {
                return Err(VfsError::Io(absent));
            };
            Ok(panel_listing(reply.await?))
        };
        (opened, read)
    }

    /// Відпустити сесію (SC-6.4): Keep — точка повернення їй (S-2.3,
    /// codeReview261002 #15) і з'єднання геть; інакше — закрити її (PRD §9).
    /// Майбутнє тримає з'єднання, доки запит не дійде.
    pub(crate) fn release_link(&mut self, keep: bool) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        let LinkState::Held { camp, .. } = std::mem::replace(&mut self.link.state, LinkState::Closing) else {
            return None;
        };
        let session = std::mem::take(&mut self.link.session);
        // Виклики `zmc-cmd`, які вікно прийняло й не скінчило, — статус 1,
        // поки з'єднання ще живе: Opsbox повторив би їх лише цьому вікну
        // (PT-7.4).
        session.leave_commands();
        if keep {
            let sent = session.set_return_point(&self.return_point().render_session());
            // Копії вікна Keep лишає для підхоплення, а команди фільтрованого
            // перегляду — забуває (EN-4.5).
            let forgotten = session.forget_filters();
            // Запити вже сформовано: сесію відв'язати, щоб переприв'язка, що
            // ще йде, подій у вікно не слала (TS-12.4).
            session.unbind();
            Some(Box::pin(async move {
                futures::future::join(sent, forgotten).await;
                drop((camp, session));
            }))
        } else {
            // Своя сесія закривається на `Session` (PT-5.14). Запит уже
            // пішов: сесію відв'язати одразу, як для Keep, щоб переприв'язка,
            // що ще йде, далі нічого не робила (TS-12.4, R-127); з'єднання
            // живе до відповіді — Opsbox справді її закрив.
            let closing = session.close();
            session.unbind();
            Some(Box::pin(async move {
                if let Err(err) = closing.await {
                    log::warn!("close session: {err}");
                }
                drop((camp, session));
            }))
        }
    }

    /// Вікно закривається: сесія в Opsbox — теж (PRD §9) чи лишається без
    /// вікна (Keep, S-6.1). Вихід чекає, поки запит дійде: інакше процес Pult
    /// завершився б раніше, ніж запит пішов.
    pub(crate) fn close_link_and_quit(&mut self, keep: bool, cx: &mut Context<Self>) {
        // Точка повернення — у валізу, поки сесія закривається (P-12.2). Без
        // зв'язку (обрив під час питання виходу) її не пишуть, а сесія
        // лишається покинутою й підхоплюваною: пізній обрив дає той самий
        // вихід, що й ранній (EK-4.6, P-5.8, R-171, WB-2.2). Пише окрема
        // задача, яка починає одразу, разом із зупинкою lscode (R-461).
        let point = self.write_return_point().map(|point| cx.spawn(async move |_, _| point.await));
        // Процеси lscode — геть через `shutdown` і `exit`, поки зв'язок живий
        // (LC-2.2, quit-debts QD-1.4, R-115): кожна зупинка обмежена
        // `LSP_STOP`.
        self.lsp_reset(cx);
        let stopped = self.debts.settled();
        cx.spawn(async move |this, cx| {
            // Зупинка lscode і точка повернення — під одним лімітом (P-12.4).
            let both = futures::future::join(stopped, async move {
                if let Some(point) = point {
                    point.await;
                }
            });
            let limit = cx.background_executor().timer(std::time::Duration::from_secs(3));
            futures::future::select(Box::pin(both), Box::pin(limit)).await;
            // Сесія відпускається лише після них: запит закриття йде, коли
            // lscode уже зупинено (call-order CO-3.2, R-213).
            let release = this.update(cx, |this, _| this.release_link(keep)).ok().flatten();
            if let Some(release) = release {
                let limit = std::time::Duration::from_secs(if keep { 3 } else { 1 });
                let timeout = cx.background_executor().timer(limit);
                futures::future::select(release, Box::pin(timeout)).await;
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}

/// Сесії нема: процес Opsbox її не знає (P-4.8).
const SESSION_LOST: &str = "The session is lost: the host process has ended.";

/// Сесію, якої зв'язок не тримав, не закрито: її тримає вікно (PT-5.5).
const UNHELD_NOT_CLOSED: &str = "The old session is not closed: it ends by itself after a day without work.";

/// Прочитаний каталог з Opsbox — лістинг панелі.
pub(crate) fn panel_listing(listing: mc_session::Listing) -> mc_panel::Listing {
    mc_panel::Listing::new(listing.path, listing.entries, listing.parent, listing.free, listing.notice)
}

/// Факти хоста для панелей з рукостискання (P-5.5).
pub(crate) fn host_facts(info: &mc_session::HostInfo) -> mc_panel::HostFacts {
    let mut homes = vec![info.home.clone()];
    // Справжня домівка невідома — порожній шлях.
    if info.home_real.components().next().is_some() && !homes.contains(&info.home_real) {
        homes.push(info.home_real.clone());
    }
    mc_panel::HostFacts {
        user: info.user.clone(),
        hostname: info.hostname.clone(),
        homes,
        euid: info.euid,
        groups: info.groups.clone(),
        users: info.users.clone(),
        group_names: info.group_names.clone(),
        env: info.env.clone(),
    }
}

impl McShell {
    /// Кому `ssh` ставить питання — свій (P-4.2) чи табору (P-5.4):
    /// діалогам цього вікна.
    pub(crate) fn ssh_questions(&mut self, cx: &mut Context<Self>) -> Questions {
        self.ssh_questions_with(None, cx)
    }

    /// `ssh_questions` з паролем, набраним в адресі `server`: ним — відповідь
    /// на перше питання пароля саме цієї машини (`ssh` називає її в питанні,
    /// а питати може й проміжна, `ProxyJump`); решту питає людину.
    pub(crate) fn ssh_questions_with(&mut self, password: Option<(mc_vfs::Server, String)>, cx: &mut Context<Self>) -> Questions {
        let (questions, mut incoming) = futures::channel::mpsc::unbounded::<Question>();
        let mut password = password.and_then(|(server, password)| Some((format!("{}@{}", server.user?, server.host).to_lowercase(), password)));
        cx.spawn(async move |this, cx| {
            use futures::{FutureExt as _, StreamExt as _};
            while let Some(Question { prompt, confirm, mut reply }) = incoming.next().await {
                let asks = prompt.to_lowercase();
                if !confirm
                    && asks.contains("password")
                    && let Some((_, password)) = password.take_if(|(account, _)| asks.contains(account.as_str()))
                {
                    let _ = reply.send(Some(password));
                    continue;
                }
                let (answer, mut answered) = futures::channel::oneshot::channel();
                let Ok(ticket) = this.update(cx, |this, cx| this.ask_for_ssh(prompt, confirm, answer, cx)) else { break };
                futures::select! {
                    answer = answered => {
                        let _ = reply.send(answer.unwrap_or_default());
                    }
                    // Зник Opsbox, який питав: відповідати нікому, діалог знято.
                    _ = reply.cancellation().fuse() => {
                        this.update(cx, |this, cx| {
                            this.dismiss(ticket, cx);
                            cx.notify();
                        })
                        .ok();
                    }
                }
            }
        })
        .detach();
        questions
    }

    /// Діалоги `ssh` належать спробі з'єднання, а не сесії (TS-2.2):
    /// підхоплення іншим вікном під час введення пароля їх не знімає.
    /// Закритий без відповіді — відмова: відповідь зникає разом із ним.
    fn ask_for_ssh(&mut self, prompt: String, confirm: bool, reply: futures::channel::oneshot::Sender<Option<String>>, cx: &mut Context<Self>) -> crate::modals::Ticket {
        let reply = crate::cmd_server::InputReply::new(reply);
        let ticket = if confirm {
            // Як відповідати в терміналі — «(yes/no/[fingerprint])» — кнопкам
            // не потрібно.
            let text = match prompt.rsplit_once(" (yes/no") {
                Some((text, _)) => format!("{text}?"),
                None => prompt.trim().to_string(),
            };
            self.modals.show_window(crate::query::QueryDialog::new("SSH", text, &["&Yes", "&No"], 1, false, move |_, answer, _, _| {
                reply.send((answer == Some(0)).then(|| "yes".to_string()));
            }).boxed())
        } else {
            self.modals.show_window(crate::input_dialog::InputDialog::new("Password", prompt.trim().to_string(), Input::new("", 40).masked(), move |_, value, _, _| {
                reply.send(Some(value));
            }).boxed())
        };
        cx.notify();
        ticket
    }
}
