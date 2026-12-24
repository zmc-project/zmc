//! Переглядач (§18 специфікації): ASCII і HEX, без читання файлу цілком.
//!
//! I-18.2: великий файл не вантажиться в пам'ять — тримаються лише сторінки
//! навколо поточної позиції. Файл лежить на хості Opsbox (P-6.2): сторінок,
//! яких ще нема, переглядач просить (`take_wanted`), а крок, якому їх
//! забракло, відкочується й повторюється, коли вони прийдуть (`attempt`).

pub use mc_textfile::search;

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use mc_scroll::{Glide, Pace};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Ascii,
    Hex,
}

/// Вигляд знака в режимі Format (`mcview_get_next_maybe_nroff_char`):
/// кольори `viewbold`, `viewunderline`, `viewboldunderline` скіна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr {
    Normal,
    Bold,
    Underline,
    BoldUnderline,
}

/// Рядок екрана переглядача.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLine {
    pub text: String,
    /// Знаки рядка, що лежать у знайденому (`VIEW_SELECTED_COLOR`).
    pub found: Option<std::ops::Range<usize>>,
    /// Вигляд кожного знака `text`; порожній — усі звичайні.
    pub attrs: Vec<Attr>,
    /// Колір підсвітки синтаксису кожного знака (`0xRRGGBBAA`); порожній —
    /// підсвітки нема.
    pub colors: Vec<Option<u32>>,
}

/// Знаки без послідовностей SGR (байт-джерело кожного), їхні кольори й вигляд.
type Stripped = (Vec<(char, usize)>, Vec<Option<u32>>, Vec<Attr>);

/// Рядок, розібраний для показу: знаки, вигляд і байт-джерело кожного, кольори SGR.
type Styled = (String, Vec<Attr>, Vec<usize>, Vec<Option<u32>>);

/// Підсвітка шматка тексту: діапазони байтів і їхні кольори `0xRRGGBBAA`.
pub type Highlighter = Box<dyn Fn(&str) -> Vec<(std::ops::Range<usize>, u32)>>;

/// Скільки байтів перед видимим віддавати підсвітці як контекст: коментар
/// чи рядок, що почався вище, має бути видно як такий.
const HIGHLIGHT_CONTEXT: u64 = 16 * 1024;

/// Кодові сторінки з `mc.charsets` MC: ім'я для iconv і підпис у діалозі
/// «Choose codepage» (F-8.12).
pub const CODEPAGES: [(&str, &str); 13] = [
    ("ASCII", "7-bit ASCII"),
    ("ISO-8859-1", "ISO 8859-1"),
    ("ISO-8859-2", "ISO 8859-2"),
    ("ISO-8859-5", "ISO 8859-5"),
    ("CP1250", "Windows 1250"),
    ("CP1251", "Windows 1251"),
    ("CP437", "CP 437"),
    ("CP850", "CP 850"),
    ("CP852", "CP 852"),
    ("CP866", "CP 866"),
    ("KOI8-R", "KOI8-R"),
    ("KOI8-U", "KOI8-U"),
    ("UTF-8", "UTF-8"),
];

/// Як перекодовувати байти для показу.
#[derive(Clone)]
enum Charset {
    /// Без перекодування (`< No translation >`) і UTF-8: байти — UTF-8.
    Utf8,
    /// Однобайтова сторінка: знак на кожен байт, непереведене — `.`.
    Table(std::sync::Arc<[char; 256]>),
}

/// Таблиця однобайтової сторінки через iconv — те саме, чим перекодовує
/// MC (`g_iconv`); непереведене — `.`. `None` — iconv такої сторінки не знає.
fn iconv_table(name: &str) -> Option<[char; 256]> {
    Some(codepage_chars(name)?.map(|c| c.unwrap_or('.')))
}

pub use mc_textfile::codepage_chars;

/// Сторінка кешу переглядача.
pub const PAGE: u64 = 64 * 1024;
/// Скільки сторінок тримати: решта, найдальші від показаного, викидаються.
const MAX_PAGES: usize = 64;
/// Скільки найбільше читати вперед, шукаючи кінець рядка: половина кешу
/// сторінок (SPEC §45.1).
const SCAN_LIMIT: u64 = (MAX_PAGES as u64 / 2) * PAGE;
/// Назад із переносом — не далі за стільки байтів, як MC
/// (`MAX_BACKWARDS_WALK_IN_PARAGRAPH`, `viewer/ascii.c:186`).
const WRAP_BACK_LIMIT: u64 = 100_000;
/// Наперед — скільки байтів після верхнього рядка й перед ним.
const PREFETCH_AHEAD: u64 = 512 * 1024;
const PREFETCH_BEHIND: u64 = 256 * 1024;

/// Сторінки файла, що вже прийшли, і ті, яких бракувало.
struct Pages {
    map: HashMap<u64, Arc<[u8]>>,
    wanted: BTreeSet<u64>,
    /// Читання натрапило на сторінку, якої нема.
    missed: bool,
    /// Сторінки, яких бракувало саме цьому кроку: пришпилюються лише вони, а
    /// не все, чого просить prefetch (OP-2.5).
    step_missed: BTreeSet<u64>,
    /// Сторінки, яких чекає крок, що не вдався: їх не витісняють, поки крок
    /// не вдасться (codeReview261006 #13).
    pinned: BTreeSet<u64>,
}

impl Pages {
    fn new() -> Self {
        Self { map: HashMap::new(), wanted: BTreeSet::new(), missed: false, step_missed: BTreeSet::new(), pinned: BTreeSet::new() }
    }

    /// Сторінка `index`: з кешу або `None` — і вона в `wanted`.
    fn page(&mut self, index: u64) -> Option<Arc<[u8]>> {
        if let Some(page) = self.map.get(&index) {
            return Some(page.clone());
        }
        self.missed = true;
        self.step_missed.insert(index);
        self.wanted.insert(index);
        None
    }
}

pub struct Viewer {
    /// Номер цього переглядача: сторінка, що прийшла, шукає свій.
    pub id: u64,
    pub path: PathBuf,
    /// Команда, чий вивід показано (`view->command`, Filtered view): у
    /// рядку стану й заголовку замість імені файлу.
    pub command: Option<String>,
    pub size: u64,
    pub mode: Mode,
    pub wrap: bool,
    /// Format (F9): послідовності nroff — жирний і підкреслений
    /// (`mode_flags.nroff`).
    pub nroff: bool,
    /// Кольори SGR (вивід Run і пейджер ZMC, SPEC §37 SH-9.8):
    /// послідовності `ESC [ … m` — кольором і виглядом знаків, а не текстом.
    pub ansi: bool,
    /// Кодова сторінка з `CODEPAGES`; `None` — без перекодування (F-8.12).
    pub codepage: Option<usize>,
    charset: Charset,
    /// Зміщення початку верхнього видимого рядка.
    pub top: u64,
    /// Байт після останнього показаного знака (`dpy_end` MC).
    pub dpy_end: u64,
    /// З переносом: файловий рядок `top` і байт, з якого починається його
    /// перший показаний екранний рядок (`dpy_state_top` MC). Показ і кроки
    /// читають від цього байта вікно сталого розміру, хоч би як глибоко
    /// прокручено довгий рядок (codeReview261011 R-01, друге коло). Хто
    /// поставить `top` деінде (пошук, Goto, End), той скидає й це: зміщення
    /// діє, лише поки перше значення — `top`.
    wrap_at: (u64, u64),
    /// Вікно показу — рядків і знакомісць (B-124): модель знає його сама,
    /// а не отримує параметром у кожен крок.
    rows: usize,
    columns: usize,
    /// Перша показана колонка без переносу (`dpy_text_column`).
    pub left: usize,
    /// Знайдене (`search_start - 1 .. search_end`) — підсвічується.
    pub found: Option<std::ops::Range<u64>>,
    /// Звідки шукати далі (`search_start`).
    pub search_start: u64,
    /// Двійковий файл (NUL на початку): показуються лише друковані ASCII,
    /// решта — `.`, як ASCII-колонка hexdump. Випадкові байти як UTF-8 дають
    /// знаки всіх письменностей, і кожен рядок шукав би шрифти-замінники.
    pub binary: bool,
    /// Підсвітка синтаксису (B-021): вікно навколо видимого, без читання
    /// файла цілком.
    pub highlighter: Option<Highlighter>,
    /// Кольори довкола останнього вікна —
    /// кадр без прокрутки не розбирає текст знову.
    syntax_cache: Option<SyntaxCache>,
    /// Показане відстає від місця (`top`) на лишок, у рядках екрана.
    pub glide: Glide,
    /// Крок, що зараз виконується, — зсув, а не перехід.
    scrolled: bool,
    pages: Pages,
    /// Вміст файла без розміру (`/proc`, `/sys`: `st_size` 0,
    /// `mcview_set_datasource_vfs_pipe`) прочитано цілком: розмір не росте.
    whole: bool,
}

/// Скільки читати з файла без розміру.
pub const SIZELESS_LIMIT: u64 = 16 * 1024 * 1024;

/// Позиція переглядача — те, що крок міняє й що відкочується.
#[derive(Clone)]
struct Position {
    top: u64,
    dpy_end: u64,
    wrap_at: (u64, u64),
    left: usize,
    found: Option<std::ops::Range<u64>>,
    search_start: u64,
}

impl Viewer {
    /// Файл `path` розміром `size` на хості Opsbox; `head` — його перша
    /// сторінка (або менше, якщо файл менший). `whole` — вміст файла без
    /// розміру, прочитаний цілком: тоді `size` і `head` — з нього.
    pub fn new(path: PathBuf, size: u64, head: Vec<u8>, whole: bool) -> Self {
        let binary = head[..head.len().min(8192)].contains(&0);
        let mut pages = Pages::new();
        if whole {
            // Уміст цілком — сторінками.
            for (index, chunk) in head.chunks(PAGE as usize).enumerate() {
                pages.map.insert(index as u64, chunk.into());
            }
        } else if head.len() as u64 == PAGE.min(size) && !head.is_empty() {
            pages.map.insert(0, head.into());
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            path,
            command: None,
            size,
            mode: Mode::Ascii,
            wrap: false,
            nroff: false,
            ansi: false,
            codepage: None,
            charset: Charset::Utf8,
            top: 0,
            dpy_end: 0,
            wrap_at: (0, 0),
            rows: 24,
            columns: 80,
            left: 0,
            found: None,
            search_start: 0,
            binary,
            highlighter: None,
            syntax_cache: None,
            glide: Glide::default(),
            scrolled: false,
            pages,
            whole,
        }
    }

    /// Файл дописується (вивід команди, що ще працює): новий розмір.
    /// Остання сторінка могла бути неповною — її прочитано наново.
    pub fn set_size(&mut self, size: u64) {
        if self.whole || size == self.size {
            return;
        }
        let last = self.size / PAGE;
        self.pages.map.retain(|index, _| *index < last);
        self.size = size;
    }

    /// Файл знайдено наново (bigjob opsbox-protocol PT-6.24): той самий
    /// показ з того самого місця, а сторінки — з нового файла (`size`,
    /// `head`, `whole` — як у [`Self::new`]). Місце за новим кінцем — початок
    /// файла; знайдене підсвічування — геть.
    pub fn reload(&mut self, size: u64, head: Vec<u8>, whole: bool) {
        let fresh = Self::new(self.path.clone(), size, head, whole);
        self.pages = fresh.pages;
        self.size = fresh.size;
        self.whole = fresh.whole;
        self.binary = fresh.binary;
        self.syntax_cache = None;
        self.found = None;
        if self.top >= self.size.max(1) {
            self.top = 0;
            self.wrap_at = (0, 0);
            self.search_start = 0;
        }
    }

    /// Уміст — з пам'яті (`whole`): сторінок просити не треба.
    pub fn is_whole(&self) -> bool {
        self.whole
    }

    /// Уміст, що є в пам'яті, від початку: для `whole` — файл цілком.
    pub fn read_whole(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut index = 0;
        while let Some(page) = self.pages.map.get(&index) {
            out.extend_from_slice(page);
            index += 1;
        }
        out
    }

    /// Сторінки, яких бракувало, — для запиту в Opsbox.
    pub fn take_wanted(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pages.wanted).into_iter().collect()
    }

    /// Сторінка прийшла.
    pub fn put_page(&mut self, index: u64, bytes: Vec<u8>) {
        self.pages.map.insert(index, bytes.into());
        self.syntax_cache = None;
        // Далекі від показаного — геть, крім тих, яких чекає крок: інакше End
        // у великому файлі викидав би щойно прийняту останню сторінку і
        // замовляв її знову без кінця.
        if self.pages.map.len() > MAX_PAGES {
            let here = self.top / PAGE;
            let pinned = &self.pages.pinned;
            let mut indexes: Vec<u64> = self.pages.map.keys().copied().filter(|i| *i != index && !pinned.contains(i)).collect();
            indexes.sort_by_key(|i| std::cmp::Reverse(i.abs_diff(here)));
            let excess = self.pages.map.len() - MAX_PAGES;
            for index in indexes.into_iter().take(excess) {
                self.pages.map.remove(&index);
            }
        }
    }

    /// Сторінки навколо показаного, яких нема, — у `wanted`: людина гортає,
    /// а наступний шматок уже тут.
    pub fn prefetch(&mut self) {
        if self.whole || self.size == 0 {
            return;
        }
        let first = self.top.saturating_sub(PREFETCH_BEHIND) / PAGE;
        let last = (self.top + PREFETCH_AHEAD).min(self.size - 1) / PAGE;
        for index in first..=last {
            if !self.pages.map.contains_key(&index) {
                self.pages.wanted.insert(index);
            }
        }
    }

    fn position(&self) -> Position {
        Position {
            top: self.top,
            dpy_end: self.dpy_end,
            wrap_at: self.wrap_at,
            left: self.left,
            found: self.found.clone(),
            search_start: self.search_start,
        }
    }

    fn set_position(&mut self, p: Position) {
        self.top = p.top;
        self.dpy_end = p.dpy_end;
        self.wrap_at = p.wrap_at;
        self.left = p.left;
        self.found = p.found;
        self.search_start = p.search_start;
    }

    /// Крок (прокрутка, перехід): `false` — йому забракло сторінок, позиція
    /// лишилась як була, а сторінки — у `wanted`; крок повторюють, коли
    /// вони прийдуть.
    pub fn attempt(&mut self, step: &dyn Fn(&mut Self)) -> bool {
        let before = self.position();
        let place = (self.top, self.row_start());
        self.scrolled = false;
        self.pages.missed = false;
        self.pages.step_missed.clear();
        step(self);
        if std::mem::take(&mut self.pages.missed) {
            self.set_position(before);
            let missed = std::mem::take(&mut self.pages.step_missed);
            self.pages.pinned.extend(missed);
            return false;
        }
        self.pages.pinned.clear();
        // Перехід на назване місце показується одразу.
        if !self.scrolled && place != (self.top, self.row_start()) {
            self.glide.stop();
        }
        true
    }

    /// Крок, що не вдався, чекає сторінки `page` (OP-2.5).
    pub fn waits_for(&self, page: u64) -> bool {
        self.pages.pinned.contains(&page)
    }

    /// Кроки, що чекали, кинуто: їхні сторінки більше не пришпилені.
    pub fn stop_waiting(&mut self) {
        self.pages.pinned.clear();
    }

    /// `mcview_toggle_hex_mode` (`lib.c:126`): у hex верх — униз до 16,
    /// щоб колонки збігалися з адресами; назад у текст — початок рядка, у
    /// якому стояв верх.
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            Mode::Ascii => Mode::Hex,
            Mode::Hex => Mode::Ascii,
        };
        self.top = match self.mode {
            Mode::Hex => self.top / 16 * 16,
            Mode::Ascii => self.bol(self.top, SCAN_LIMIT),
        };
        self.wrap_at = (self.top, self.top);
    }

    /// Верх на `offset`; у hex — униз до 16 (`mcview_moveto_offset`,
    /// `move.c:323`).
    fn place_top(&mut self, offset: u64) {
        let offset = offset.min(self.size);
        self.top = if self.mode == Mode::Hex { offset / 16 * 16 } else { offset };
        self.moved();
    }

    /// Номер рядка (з нуля) верхнього видимого: переводи рядка до `top`
    /// (F4 — редактор з того самого місця).
    /// Рахує від початку файла: для файла на хості Opsbox це його запит
    /// (`lineOf`), тут — лише для локального джерела.
    pub fn top_line(&mut self) -> u32 {
        let mut lines = 0u32;
        let mut offset = 0u64;
        while offset < self.top {
            let chunk = self.read_at(offset, (self.top - offset).min(PAGE) as usize);
            if chunk.is_empty() {
                break;
            }
            lines += chunk.iter().filter(|b| **b == b'\n').count() as u32;
            offset += chunk.len() as u64;
        }
        lines
    }

    pub fn toggle_wrap(&mut self) {
        self.wrap = !self.wrap;
    }

    /// `mcview_toggle_nroff_mode`.
    pub fn toggle_nroff(&mut self) {
        self.nroff = !self.nroff;
        // Згорнуті послідовності міняють ширину рядків: верхній рядок
        // переносу рахується заново.
        self.wrap_at = (self.top, self.top);
    }

    /// F-8.12: зміна кодування перемальовує вміст, не перечитуючи файл.
    /// Що показується: команда Filtered view або шлях файлу.
    pub fn label(&self) -> String {
        self.command.clone().unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }

    /// `do_set_codepage`: сторінка з `CODEPAGES` або без перекодування.
    /// `false` — iconv такої сторінки не знає, лишається попередня.
    pub fn set_codepage(&mut self, codepage: Option<usize>) -> bool {
        let charset = match codepage.map(|i| CODEPAGES.get(i).map(|(name, _)| *name)) {
            None | Some(Some("UTF-8")) => Charset::Utf8,
            Some(None) => return false,
            Some(Some(name)) => match iconv_table(name) {
                Some(table) => Charset::Table(std::sync::Arc::new(table)),
                None => return false,
            },
        };
        self.codepage = codepage;
        self.charset = charset;
        true
    }

    /// Рядок файлу для показу (`mcview_display_text`): табуляція — до
    /// наступної восьмої колонки, керівні знаки й биті байти UTF-8 — `.` (по
    /// одному на байт), у двійковому файлі — все, крім друкованого ASCII.
    fn decode(&self, raw: &[u8]) -> String {
        self.decode_attrs(raw).0
    }

    /// Кольори SGR рядка (`ansi`): знаки без послідовностей і колір кожного —
    /// `0xRRGGBBFF`, а іменований чи індексований `N` — `0x0000NN00` з
    /// нульовою прозорістю (колір теми підставляє той, хто малює).
    fn strip_sgr(chars: Vec<(char, usize)>) -> Stripped {
        let (mut out, mut colors, mut attrs) = (Vec::with_capacity(chars.len()), Vec::new(), Vec::new());
        let (mut fg, mut bold, mut underline): (Option<u32>, bool, bool) = (None, false, false);
        let mut i = 0;
        while i < chars.len() {
            if chars[i].0 == '\u{1b}' && chars.get(i + 1).map(|c| c.0) == Some('[') {
                let mut j = i + 2;
                while j < chars.len() && !('\u{40}'..='\u{7e}').contains(&chars[j].0) {
                    j += 1;
                }
                if chars.get(j).map(|c| c.0) == Some('m') {
                    let params: String = chars[i + 2..j].iter().map(|c| c.0).collect();
                    let codes: Vec<u16> = if params.is_empty() { vec![0] } else { params.split([';', ':']).map(|p| p.parse().unwrap_or(0)).collect() };
                    let mut k = 0;
                    while k < codes.len() {
                        match codes[k] {
                            0 => (fg, bold, underline) = (None, false, false),
                            1 => bold = true,
                            4 => underline = true,
                            22 => bold = false,
                            24 => underline = false,
                            30..=37 => fg = Some(((codes[k] - 30) as u32) << 8),
                            90..=97 => fg = Some(((codes[k] - 90 + 8) as u32) << 8),
                            39 => fg = None,
                            38 if codes.get(k + 1) == Some(&5) => {
                                fg = codes.get(k + 2).map(|n| (*n as u32 & 0xff) << 8);
                                k += 2;
                            }
                            38 if codes.get(k + 1) == Some(&2) => {
                                if let (Some(r), Some(g), Some(b)) = (codes.get(k + 2), codes.get(k + 3), codes.get(k + 4)) {
                                    fg = Some((*r as u32 & 0xff) << 24 | (*g as u32 & 0xff) << 16 | (*b as u32 & 0xff) << 8 | 0xff);
                                }
                                k += 4;
                            }
                            48 => k += if codes.get(k + 1) == Some(&5) { 2 } else { 4 },
                            _ => {}
                        }
                        k += 1;
                    }
                }
                i = j + 1;
                continue;
            }
            out.push(chars[i]);
            colors.push(fg);
            attrs.push(match (bold, underline) {
                (true, true) => Attr::BoldUnderline,
                (true, false) => Attr::Bold,
                (false, true) => Attr::Underline,
                _ => Attr::Normal,
            });
            i += 1;
        }
        (out, colors, attrs)
    }

    /// `decode` із виглядом кожного знака: у режимі Format послідовності
    /// nroff згортаються в один знак (`attrs` порожній, якщо їх нема).
    /// Третє — байт `raw`, з якого взято кожен знак.
    fn decode_attrs(&self, raw: &[u8]) -> (String, Vec<Attr>, Vec<usize>) {
        let (text, attrs, sources, _) = self.decode_styled(raw);
        (text, attrs, sources)
    }

    /// `decode_attrs` разом із кольорами SGR кожного знака (`ansi`).
    fn decode_styled(&self, raw: &[u8]) -> Styled {
        let mut chars: Vec<(char, usize)> = Vec::with_capacity(raw.len());
        match &self.charset {
            Charset::Utf8 if self.binary => {
                for (i, &b) in raw.iter().enumerate() {
                    chars.push((if b == b'\t' || b == 8 || (0x20..0x7f).contains(&b) { b as char } else { '.' }, i));
                }
            }
            Charset::Utf8 => {
                let mut at = 0;
                for chunk in raw.utf8_chunks() {
                    chars.extend(chunk.valid().char_indices().map(|(i, c)| (c, at + i)));
                    at += chunk.valid().len();
                    chars.extend((0..chunk.invalid().len()).map(|i| ('.', at + i)));
                    at += chunk.invalid().len();
                }
            }
            Charset::Table(table) => chars.extend(raw.iter().enumerate().map(|(i, &b)| (table[b as usize], i))),
        }
        let (chars, sgr_colors, sgr_attrs) = if self.ansi { Self::strip_sgr(chars) } else { (chars, Vec::new(), Vec::new()) };
        let styled: Vec<(char, Attr, usize)> = if self.nroff {
            nroff(&chars)
        } else if self.ansi {
            chars.into_iter().zip(sgr_attrs).map(|((c, i), attr)| (c, attr, i)).collect()
        } else {
            chars.into_iter().map(|(c, i)| (c, Attr::Normal, i)).collect()
        };
        // Колір знака — за байтом, з якого його взято.
        let color_at: std::collections::HashMap<usize, Option<u32>> = if self.ansi && !self.nroff {
            styled.iter().map(|(_, _, i)| *i).zip(sgr_colors.iter().copied()).collect()
        } else {
            Default::default()
        };
        let mut colors = Vec::new();

        let mut out = String::with_capacity(styled.len());
        let mut attrs = Vec::with_capacity(styled.len());
        let mut sources = Vec::with_capacity(styled.len());
        let mut column = 0usize;
        for (c, attr, source) in styled {
            if c == '\t' {
                let next = (column / 8 + 1) * 8;
                out.extend(std::iter::repeat_n(' ', next - column));
                colors.extend(std::iter::repeat_n(None, next - column));
                attrs.extend(std::iter::repeat_n(Attr::Normal, next - column));
                sources.extend(std::iter::repeat_n(source, next - column));
                column = next;
            } else if c.is_control() {
                out.push('.');
                colors.push(None);
                attrs.push(Attr::Normal);
                sources.push(source);
                column += 1;
            } else {
                out.push(c);
                colors.push(color_at.get(&source).copied().flatten());
                attrs.push(attr);
                sources.push(source);
                column += shown_width(c);
            }
        }
        if attrs.iter().all(|a| *a == Attr::Normal) {
            attrs.clear();
        }
        if colors.iter().all(Option::is_none) {
            colors.clear();
        }
        (out, attrs, sources, colors)
    }

    /// Колір підсвітки кожного байта вікна `window` із зміщення `top`:
    /// підсвітці віддається ще й контекст перед ним, від початку рядка.
    /// Порожньо — підсвітки нема (двійковий файл, hex).
    /// Кольори підсвітки вікна показу, що починається з байта `start`.
    /// Кольори байтів вікна і де воно в них починається. Лічаться із запасом у
    /// вікно по обидва боки: поки аркуш їде, їх не перелічують щокадру (GL-5.4).
    fn syntax_colors(&mut self, start: u64, window_len: usize) -> (std::rc::Rc<Vec<Option<u32>>>, usize) {
        if self.highlighter.is_none() || self.binary {
            return Default::default();
        }
        if let Some(cache) = &self.syntax_cache
            && cache.size == self.size
            && cache.from <= start
            && cache.from + cache.colors.len() as u64 >= start + window_len as u64
        {
            return (cache.colors.clone(), (start - cache.from) as usize);
        }
        let mut from = start.saturating_sub(window_len as u64);
        let mut len = self.read_at(from, (start - from) as usize + window_len * 2).len();
        // Сторінки запасу ще не прийшли — саме вікно.
        if from + (len as u64) < start + window_len as u64 {
            (from, len) = (start, window_len);
        }
        let colors = std::rc::Rc::new(self.compute_syntax_colors(from, len));
        self.syntax_cache = Some(SyntaxCache { from, size: self.size, colors: colors.clone() });
        (colors, (start - from) as usize)
    }

    fn compute_syntax_colors(&mut self, start: u64, window_len: usize) -> Vec<Option<u32>> {
        let mut from = start.saturating_sub(HIGHLIGHT_CONTEXT);
        if from > 0 {
            let head = self.read_at(from, (start - from) as usize);
            match head.iter().position(|b| *b == b'\n') {
                Some(i) => from += i as u64 + 1,
                None => from = start,
            }
        }
        let before = (start - from) as usize;
        let bytes = self.read_at(from, before + window_len);
        // Текст для розбору — сторінкою переглядача, як його показано
        // (I-18.9, FO-5.2, R-151): не UTF-8 теж фарбується, а кольори
        // повертаються на байти файла через відповідність знаків байтам.
        let (text, _, sources) = self.decode_attrs(&bytes);
        // Показ малює керівні знаки крапками, а розборові потрібні самі рядки:
        // без них коментар `//` тягнувся б до кінця вікна.
        let text: String = text.chars().zip(&sources).map(|(c, &at)| if bytes[at] == b'\n' { '\n' } else { c }).collect();
        let char_starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        let source_of = |at: usize| sources.get(char_starts.partition_point(|&s| s < at)).copied().unwrap_or(bytes.len());
        let Some(highlighter) = &self.highlighter else {
            return Vec::new();
        };
        let mut colors = vec![None; window_len];
        for (range, color) in highlighter(&text) {
            let (range_start, range_end) = (source_of(range.start), source_of(range.end));
            let start = range_start.max(before) - before;
            let end = range_end.saturating_sub(before).min(window_len);
            if start < end {
                colors[start..end].fill(Some(color));
            }
        }
        colors
    }

    /// Читає `count` байтів від `offset`, не виходячи за межі файлу. Сторінки,
    /// якої нема, — кінець прочитаного (і вона в `wanted`).
    pub fn read_at(&mut self, offset: u64, count: usize) -> Vec<u8> {
        if offset >= self.size {
            return Vec::new();
        }
        let end = offset + (count as u64).min(self.size - offset);
        let mut out = Vec::with_capacity((end - offset) as usize);
        let mut at = offset;
        while at < end {
            let index = at / PAGE;
            let Some(page) = self.pages.page(index) else {
                // Решта прочитаного теж знадобиться — одним запитом.
                self.pages.wanted.extend(index + 1..=(end - 1) / PAGE);
                break;
            };
            let from = (at - index * PAGE) as usize;
            let to = ((end - index * PAGE) as usize).min(page.len());
            if from >= to {
                break;
            }
            out.extend_from_slice(&page[from..to]);
            at += (to - from) as u64;
        }
        out
    }

    /// Вікно показу: рядків тексту й знакомісць. Ставить той, хто показує, —
    /// при кожному малюванні; кроки беруть його звідси.
    pub fn set_window(&mut self, rows: usize, columns: usize) {
        self.rows = rows.max(1);
        self.columns = columns.max(1);
    }

    /// Рядки для показу: `rows` рядків шириною `columns`.
    pub fn lines(&mut self) -> Vec<String> {
        self.marked_lines().into_iter().map(|line| line.text).collect()
    }

    /// Рядки з місця, з позначкою знайденого й виглядом знаків.
    pub fn marked_lines(&mut self) -> Vec<ViewLine> {
        let mut lines = self.shown_lines(0);
        lines.truncate(self.rows);
        lines
    }

    /// Рядки показаного: воно починається на `up` рядків вище за місце (мінус —
    /// нижче); на рядок більше, ніж уміщує вікно. Кінець показаного (`dpy_end`),
    /// за яким живуть відсоток і межа прокрутки, лічиться від місця (GL-5.4).
    pub fn shown_lines(&mut self, up: i64) -> Vec<ViewLine> {
        let (above, below) = (up.max(0) as usize, (-up).max(0) as usize);
        let mut start = self.row_start();
        if above > 0 {
            let place = self.position();
            self.pages.missed = false;
            self.walk(-(above as isize));
            // Сторінок над місцем нема — цей кадр показує саме місце.
            if !self.pages.missed {
                start = self.row_start();
            }
            self.set_position(place);
        }
        let above = if start == self.row_start() { 0 } else { above };
        let (count, end) = (above + below + self.rows + 1, above + self.rows);
        let mut lines = match self.mode {
            Mode::Ascii => self.ascii_lines(start, count, end),
            Mode::Hex => self
                .hex_lines(start, count, end)
                .into_iter()
                .map(|text| ViewLine { text, found: None, attrs: Vec::new(), colors: Vec::new() })
                .collect(),
        };
        lines.drain(..below.min(lines.len()));
        lines
    }

    /// Знаки рядка `raw` з файлового зсуву `at`, що потрапили в знайдене.
    fn found_chars(&self, raw: &[u8], at: u64) -> Option<std::ops::Range<usize>> {
        let found = self.found.as_ref()?;
        let end = at + raw.len() as u64;
        if found.end <= at || found.start >= end {
            return None;
        }
        let from = found.start.saturating_sub(at) as usize;
        let to = (found.end.min(end) - at) as usize;
        let chars = |n: usize| self.decode(&raw[..n.min(raw.len())]).chars().count();
        Some(chars(from)..chars(to))
    }

    /// `rows` екранних рядків від байта `start` — початку екранного рядка; з них
    /// вікно, що стоїть на місці, закінчується на `end`-му.
    fn ascii_lines(&mut self, start: u64, rows: usize, end: usize) -> Vec<ViewLine> {
        let columns = self.columns;
        // Читаємо із запасом: довгий рядок не має обриватись на межі вікна.
        // З переносом — від першого показаного екранного рядка: вікно сталого
        // розміру, хоч би як глибоко прокручено рядок (codeReview261011
        // R-13; R-01 другого кола).
        // Без переносу рядок показується зі знакомісця `left`: прочитане мусить
        // сягати його й екрана за ним, інакше Ctl-e чи знахідка далеко в довгому
        // рядку дають порожній екран (R-92). Межа — та сама, що в пошуку
        // початку рядка: її досягають і Ctl-e, і знахідка.
        let screen = rows * columns.max(1) * 4 + 4096;
        let want = if self.wrap { screen } else { (rows * (self.left + columns.max(1)) * 4 + 4096).clamp(screen, SCAN_LIMIT as usize) };
        let window = self.read_at(start, want);
        let (syntax, ahead) = self.syntax_colors(start, window.len());
        let mut out = Vec::with_capacity(rows);
        // Рядки ріжемо по байтах, щоб знати, де в файлі закінчився показаний
        // текст (`dpy_end` MC — з нього відсоток у рядку стану).
        let mut consumed = 0usize;
        let mut shown = 0usize;
        let mut pieces = window.split(|&b| b == b'\n').peekable();
        while let Some(raw) = pieces.next() {
            if out.len() >= rows {
                break;
            }
            let has_newline = pieces.peek().is_some();
            // `\r` перед `\n` — кінець рядка DOS, не знак.
            let (text, attrs, sources, sgr_colors) = self.decode_styled(raw.strip_suffix(b"\r").unwrap_or(raw));
            let line = text.as_str();
            let colors_of = |from: usize, len: usize| -> Vec<Option<u32>> {
                if !sgr_colors.is_empty() {
                    sgr_colors.iter().copied().skip(from).take(len).collect()
                } else if syntax.is_empty() {
                    Vec::new()
                } else {
                    sources
                        .iter()
                        .skip(from)
                        .take(len)
                        .map(|s| syntax.get(ahead + consumed + s).copied().flatten())
                        .collect()
                }
            };
            let attrs_of = |from: usize, len: usize| -> Vec<Attr> {
                if attrs.is_empty() {
                    Vec::new()
                } else {
                    attrs.iter().copied().skip(from).take(len).collect()
                }
            };
            let mark = self.found_chars(raw, start + consumed as u64);
            let mut shown_all = true;
            if self.wrap && !line.is_empty() {
                let width = columns.max(1);
                let parts = chunks(line, width);
                let total = parts.len();
                // Позначка — у знаках рядка; шматок починається зі знака `base`.
                let mut base: usize = 0;
                for (index, chunk) in parts.into_iter().enumerate() {
                    if out.len() >= rows {
                        shown_all = index >= total;
                        break;
                    }
                    let len = chunk.chars().count();
                    let part_mark = mark.as_ref().and_then(|m| {
                        let (s, e) = (m.start.max(base), m.end.min(base + len));
                        (s < e).then(|| s - base..e - base)
                    });
                    let part_attrs = attrs_of(base, len);
                    let colors = colors_of(base, len);
                    base += len;
                    out.push(ViewLine { text: chunk, found: part_mark, attrs: part_attrs, colors });
                }
            } else {
                // Без переносу — зі знакомісця `left` (`dpy_text_column`):
                // лівий край, Ctl-e і знайдене рахують знакомісця, а
                // показ відкидає знаки, що їх займають (codeReview261009
                // #24). Позначка, атрибути й кольори — у знаках рядка.
                // Знак, що перетинає лівий край, пропускається, а його частину
                // правіше за край займають пробіли (`ascii.c:672`): інакше
                // рядок став би на знакомісце правіше (R-182).
                let width = columns.max(1);
                let skip = chars_before_column(line, self.left);
                let before: usize = line.chars().take(skip).map(shown_width).sum();
                let crossing = line.chars().nth(skip).map(shown_width).filter(|w| before + w > self.left && before < self.left);
                let (skip, pad) = match crossing {
                    Some(w) => (skip + 1, before + w - self.left),
                    None => (skip, 0),
                };
                let padded = format!("{}{}", " ".repeat(pad), line.chars().skip(skip).collect::<String>());
                let text = chunks(&padded, width).into_iter().next().unwrap_or_default();
                let len = text.chars().count().saturating_sub(pad);
                let part_mark = mark.as_ref().and_then(|m| {
                    let (s, e) = (m.start.max(skip), m.end.min(skip + len));
                    (s < e).then(|| s - skip + pad..e - skip + pad)
                });
                let mut part_attrs = attrs_of(skip, len);
                if pad > 0 && !part_attrs.is_empty() {
                    part_attrs.splice(0..0, std::iter::repeat_n(Attr::Normal, pad));
                }
                let mut colors = colors_of(skip, len);
                if pad > 0 && !colors.is_empty() {
                    colors.splice(0..0, std::iter::repeat_n(None, pad));
                }
                out.push(ViewLine { text, found: part_mark, attrs: part_attrs, colors });
            }
            if !shown_all {
                break;
            }
            consumed += raw.len() + usize::from(has_newline);
            if out.len() <= end {
                shown = consumed;
            }
        }
        self.dpy_end = (start + shown as u64).min(self.size);
        out
    }

    /// Відсоток за кінцем показаного (`mcview_calc_percent`, `lib.c:400`).
    pub fn percent(&self) -> u64 {
        if self.size == 0 || self.dpy_end >= self.size {
            100
        } else {
            self.dpy_end * 100 / self.size
        }
    }

    fn hex_lines(&mut self, start: u64, rows: usize, end: usize) -> Vec<String> {
        let bytes = self.read_at(start, rows * 16);
        self.dpy_end = start + bytes.len().min(end * 16) as u64;
        bytes
            .chunks(16)
            .enumerate()
            .map(|(row, chunk)| {
                let offset = start + (row * 16) as u64;
                let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
                let ascii: String = chunk
                    .iter()
                    .map(|b| {
                        if b.is_ascii_graphic() || *b == b' ' {
                            *b as char
                        } else {
                            '.'
                        }
                    })
                    .collect();
                format!("{offset:08X}  {:<47}  {ascii}", hex.join(" "))
            })
            .collect()
    }

    /// Байт, з якого починається перший показаний екранний рядок: з
    /// переносом — збережене зміщення, якщо воно для цього `top`; інакше —
    /// сам `top`.
    fn row_start(&self) -> u64 {
        if self.wrap && self.wrap_at.0 == self.top { self.wrap_at.1.max(self.top) } else { self.top }
    }

    /// Знаки файлового рядка від `from` (межі екранного рядка) до `\n` чи
    /// кінця прочитаного, не далі `count` байтів: ширина кожного знака й
    /// його байт від `from`. Межа посеред рядка — те саме, що початок
    /// рядка: шматки від межі екранного рядка ті самі, що від початку.
    fn row_chars(&mut self, from: u64, count: usize) -> Vec<(usize, usize)> {
        let window = self.read_at(from, count);
        let raw = match window.iter().position(|b| *b == b'\n') {
            Some(index) => &window[..index],
            None => &window[..],
        };
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let (text, _, sources, _) = self.decode_styled(raw);
        text.chars().zip(sources).map(|(c, at)| (shown_width(c), at)).collect()
    }

    /// Байт, з якого починається `rows`-й екранний рядок після межі `from`
    /// шириною `width`. Читає лише ці рядки: вікно сталого розміру.
    fn advance_rows(&mut self, from: u64, rows: usize, width: usize) -> u64 {
        if rows == 0 {
            return from;
        }
        let chars = self.row_chars(from, (rows + 1) * width * 4 + 4096);
        let (mut row, mut used) = (0, 0);
        for (w, at) in chars {
            if used + w > width && used > 0 {
                row += 1;
                used = 0;
                if row == rows {
                    return from + at as u64;
                }
            }
            used += w;
        }
        from
    }

    /// Межі екранних рядків між `from` і `to` того самого файлового рядка —
    /// байти їхніх початків, від `from`, без `to`. `to` — межа екранного
    /// рядка: рядки складаються назад від неї, тож вона й лишається межею, а
    /// неповний рядок (шов, як у MC) — на дальньому кінці, біля `from`. `to`
    /// — кінець файлового рядка: рядки складаються вперед від `from`, як їх
    /// показує рендер.
    fn row_starts(&mut self, from: u64, to: u64, width: usize, to_is_row: bool) -> Vec<u64> {
        let chars = self.row_chars(from, (to - from) as usize);
        let chars: Vec<(usize, u64)> = chars.into_iter().map(|(w, at)| (w, from + at as u64)).filter(|(_, at)| *at < to).collect();
        let mut starts = Vec::new();
        let mut used = 0;
        if to_is_row {
            for index in (0..chars.len()).rev() {
                let w = chars[index].0;
                if used + w > width && used > 0 {
                    starts.push(chars[index + 1].1);
                    used = 0;
                }
                used += w;
            }
            starts.push(from);
            starts.reverse();
        } else {
            starts.push(from);
            for (w, at) in chars {
                if used + w > width && used > 0 {
                    starts.push(at);
                    used = 0;
                }
                used += w;
            }
        }
        starts.dedup();
        starts.retain(|start| *start < to);
        starts
    }

    /// На `left` екранних рядків назад від `at` у файловому рядку `top`, не
    /// виходячи з нього; `at` — межа екранного рядка чи (`line_end`) кінець
    /// рядка. Повертає нову межу й скільки кроків лишилось. Глибоко в довгому
    /// рядку межі рахуються від точки не далі `WRAP_BACK_LIMIT` назад, як MC
    /// (`MAX_BACKWARDS_WALK_IN_PARAGRAPH`): вікно сталого розміру.
    fn rows_back_in_line(&mut self, top: u64, mut at: u64, mut left: usize, width: usize, line_end: bool) -> (u64, usize) {
        let mut to_is_row = !line_end;
        while left > 0 && at > top {
            // Та сама точка відліку, що й у кроку на попередній рядок
            // (`bol` з тією ж межею).
            let anchor = self.bol(at - 1, WRAP_BACK_LIMIT).max(top);
            let starts = self.row_starts(anchor, at, width, to_is_row);
            if self.pages.missed || starts.is_empty() {
                break;
            }
            if starts.len() >= left {
                at = starts[starts.len() - left];
                left = 0;
            } else {
                left -= starts.len();
                at = anchor;
            }
            to_is_row = true;
        }
        (at, left)
    }

    /// Екранні рядки файлового рядка від `offset` шириною `columns`: скільки
    /// їх (не більше `cap`) і довжина рядка в байтах разом із `\n` (`None` —
    /// рядок довший за прочитане).
    fn line_rows(&mut self, offset: u64, columns: usize, cap: usize) -> (usize, Option<usize>) {
        let window = self.read_at(offset, (cap + 1) * columns.max(1) * 4 + 4096);
        let (raw, len) = match window.iter().position(|b| *b == b'\n') {
            Some(index) => (&window[..index], Some(index + 1)),
            None if offset + window.len() as u64 >= self.size => (&window[..], Some(window.len())),
            None => (&window[..], None),
        };
        let text = self.decode(raw.strip_suffix(b"\r").unwrap_or(raw));
        (chunks(&text, columns.max(1)).len().max(1), len)
    }

    /// З переносом прокрутка йде екранними рядками, а не файловими
    /// (`mcview_ascii_move_down` / `_up`): інакше рядки, що не влізли на
    /// екран, пропускались би, а рядок, довший за екран, не прочитати далі
    /// першого екрана.
    fn scroll_wrapped(&mut self, delta: isize, columns: usize) {
        let width = columns.max(1);
        if delta < 0 {
            self.scroll_back_wrapped(delta.unsigned_abs(), width);
            self.moved();
            return;
        }
        // Позиція — файловий рядок `top` і межа його першого показаного
        // екранного рядка `at`: від неї й читаємо, а не від початку рядка.
        let (mut top, mut at) = (self.top, self.row_start());
        let mut left = delta.unsigned_abs();
        while left > 0 && top < self.size {
            let (rows, len) = self.line_rows(at, width, left);
            match len {
                Some(len) if left >= rows => {
                    let next = at + len as u64;
                    if next >= self.size {
                        // Останній рядок файла: далі нема куди.
                        at = self.advance_rows(at, rows - 1, width);
                        break;
                    }
                    left -= rows;
                    top = next;
                    at = next;
                }
                _ => {
                    at = self.advance_rows(at, left, width);
                    left = 0;
                }
            }
        }
        // Не далі верху останньої сторінки: низ упирається в кінець
        // файла (`mcview_ascii_move_down`, codeReview261009 #25).
        if !self.fills_screen(at) {
            let old = (self.top, self.row_start());
            let last = self.last_page();
            let limit = if last.1 >= old.1 { last } else { old };
            if at > limit.1 {
                (top, at) = limit;
            }
        }
        self.top = top;
        self.wrap_at = (top, at);
        self.moved();
    }

    /// Назад на `left` екранних рядків з переносом, від поточної позиції.
    fn scroll_back_wrapped(&mut self, mut left: usize, width: usize) {
        let (mut top, mut at) = (self.top, self.row_start());
        while left > 0 {
            if at > top {
                (at, left) = self.rows_back_in_line(top, at, left, width, false);
                if self.pages.missed {
                    break;
                }
                continue;
            }
            if top == 0 {
                break;
            }
            // Початок попереднього файлового рядка: `\n` перед `top` —
            // його кінець; з переносом назад — не далі, ніж MC
            // (`MAX_BACKWARDS_WALK_IN_PARAGRAPH`, `ascii.c:186`). Стаємо на
            // його останній екранний рядок.
            let prev = self.bol(top - 1, WRAP_BACK_LIMIT);
            if self.pages.missed {
                break;
            }
            let (last, _) = self.rows_back_in_line(prev, top, 1, width, true);
            if self.pages.missed {
                break;
            }
            top = prev;
            at = last;
            left -= 1;
        }
        self.top = top;
        self.wrap_at = (top, at);
    }

    /// Прокрутка на `delta` рядків: місце — одразу, показане доїжджає.
    pub fn scroll(&mut self, delta: isize, pace: Pace) {
        let moved = self.lead(delta);
        // Крок, якому забракло сторінок, повторять, коли вони прийдуть.
        if !self.pages.missed {
            self.glide.go(moved as f64, pace, Instant::now());
        }
    }

    /// Пальці на тачпаді зсунули показане на `by` рядків; місце — найближчий
    /// рядок (GL-3.4).
    pub fn follow(&mut self, by: f64, pace: Pace) {
        let to = by - self.glide.rest();
        let asked = to.round() as i64;
        let moved = self.lead(asked as isize);
        if !self.pages.missed {
            self.glide.follow(moved as f64 - to, pace, Instant::now());
            // За краями файла показувати нема чого.
            let at_end = moved < asked || moved == 0 && self.dpy_end >= self.size;
            let back = if self.row_start() == 0 { 0. } else { f64::INFINITY };
            self.glide.limit(back, if at_end { 0. } else { f64::INFINITY });
        }
    }

    /// Веде місце на `delta` рядків і каже, на скільки екранних рядків воно
    /// справді зсунулося: біля кінця файла це менше за просте.
    fn lead(&mut self, delta: isize) -> i64 {
        let from = (self.top, self.row_start());
        self.walk(delta);
        self.scrolled = true;
        let to = (self.top, self.row_start());
        if to.1 >= from.1 { self.rows_between(from, to) } else { -self.rows_between(to, from) }
    }

    /// Екранних рядків між двома місцями; `from` — вище.
    fn rows_between(&mut self, from: (u64, u64), to: (u64, u64)) -> i64 {
        if self.mode == Mode::Hex {
            return ((to.0 - from.0) / 16) as i64;
        }
        if !self.wrap {
            let mut rows = 0;
            let mut at = from.0;
            while at < to.0 {
                let chunk = self.read_at(at, (to.0 - at).min(PAGE) as usize);
                if chunk.is_empty() {
                    break;
                }
                rows += chunk.iter().filter(|b| **b == b'\n').count() as i64;
                at += chunk.len() as u64;
            }
            return rows;
        }
        let width = self.columns.max(1);
        let mut rows = 0;
        let mut at = from.1;
        while at < to.1 {
            let window = self.read_at(at, (to.1 - at) as usize);
            if window.is_empty() {
                break;
            }
            match window.iter().position(|b| *b == b'\n') {
                Some(index) => {
                    let (count, _) = self.line_rows(at, width, index + 1);
                    rows += count as i64;
                    at += index as u64 + 1;
                }
                // Той самий файловий рядок: `to` — межа його екранного рядка.
                None => {
                    rows += self.row_starts(at, to.1, width, false).len() as i64;
                    break;
                }
            }
        }
        rows
    }

    /// Місце на `delta` рядків далі. Назад шукаємо межі рядків від запасу.
    fn walk(&mut self, delta: isize) {
        let columns = self.columns;
        if delta == 0 {
            return;
        }
        if self.wrap && self.mode == Mode::Ascii {
            self.scroll_wrapped(delta, columns);
            return;
        }
        // Кінець файла вже на екрані — униз далі нікуди (`viewer/ascii.c:902`,
        // `viewer/move.c:156`): інакше екран порожніє до 100 %.
        if delta > 0 && self.dpy_end >= self.size && self.dpy_end > self.top {
            return;
        }
        let old_top = self.top;
        match self.mode {
            Mode::Hex => {
                // Початок рядка hex — кратний 16, не далі останнього рядка.
                let last = self.size.saturating_sub(1) / 16 * 16;
                let step = 16i64 * delta as i64;
                let top = (self.top as i64 + step).clamp(0, last as i64) as u64;
                self.top = top / 16 * 16;
            }
            Mode::Ascii if delta > 0 => {
                // Дочитуємо, доки не знайдеться `delta` переносів: верх ніколи
                // не стає посеред рядка чи знака (codeReview260927 #60).
                // Межа сканування (codeReview261009 WGF #53): у файлі без
                // переводів рядка крок не дочитує файл цілком — сторінки
                // пришпилюються, поки крок чекає, і кеш їх не витіснив би.
                let mut left = delta as usize;
                let mut at = self.top;
                let mut line = self.top;
                while left > 0 && at < self.size && at - self.top < SCAN_LIMIT {
                    let chunk = self.read_at(at, 64 * 1024);
                    if chunk.is_empty() || self.pages.missed {
                        break;
                    }
                    let mut i = 0;
                    while left > 0
                        && let Some(k) = chunk[i..].iter().position(|b| *b == b'\n')
                    {
                        i += k + 1;
                        left -= 1;
                        line = at + i as u64;
                    }
                    at += chunk.len() as u64;
                }
                self.top = line;
            }
            Mode::Ascii => {
                // Кожен крок — початок рядка перед верхом
                // (`mcview_ascii_move_up`, `viewer/ascii.c:949`): з початку
                // рядка — на попередній, з середини (перехід за зміщенням,
                // межа сканування) — на початок свого. Без попереднього
                // вирівнювання, що поглинало б перший крок
                // (codeReview261011 R-10); так само крокує й режим з
                // переносом.
                let mut top = self.top;
                for _ in 0..-delta {
                    if top == 0 {
                        break;
                    }
                    top = self.bol(top - 1, SCAN_LIMIT);
                    if self.pages.missed {
                        break;
                    }
                }
                self.top = top;
            }
        }
        // Униз — не далі верху останньої сторінки: низ упирається в кінець
        // файла, а не відкриває порожній екран (`mcview_ascii_move_down`,
        // `viewer/ascii.c:902`; codeReview261009 #25).
        if delta > 0 && self.top > old_top && (self.mode == Mode::Hex || !self.fills_screen(self.top)) {
            let (limit, _) = self.last_page();
            self.top = self.top.min(limit.max(old_top));
        }
        self.moved();
    }

    /// Від межі екранного рядка `top` до кінця файла — щонайменше екран
    /// рядків. Читає лише те, що й так буде на екрані: кінець великого
    /// файла не потрібен, поки до нього далеко.
    fn fills_screen(&mut self, mut top: u64) -> bool {
        let rows = self.rows.max(1);
        let width = self.columns.max(1);
        let start = top;
        let mut count = 0;
        while top < self.size {
            if self.wrap && self.mode == Mode::Ascii {
                let (lines, len) = self.line_rows(top, width, rows - count);
                count += lines;
                match len {
                    Some(len) => top += len as u64,
                    None => return true,
                }
            } else {
                // До межі сторінки: сусідня, може, й не знадобиться.
                let window = self.read_at(top, (PAGE - top % PAGE) as usize);
                // Не прочитано — крок не обмежується; нескінченний рядок теж.
                if window.is_empty() || top - start > SCAN_LIMIT {
                    return true;
                }
                match window.iter().position(|b| *b == b'\n') {
                    Some(index) => {
                        top += index as u64 + 1;
                        count += 1;
                    }
                    None if top + window.len() as u64 >= self.size => {
                        top = self.size;
                        count += 1;
                    }
                    None => top += window.len() as u64,
                }
            }
            if count >= rows {
                return true;
            }
        }
        false
    }

    /// Верх останньої сторінки (`mcview_moveto_bottom`, `viewer/move.c:262`):
    /// від початку останнього рядка — фінальний `\n` окремого порожнього
    /// рядка не дає (codeReview261009 #26) — на висоту екрана вгору. Позиція
    /// — файловий рядок і екранний рядок у ньому (з переносом).
    fn last_page(&mut self) -> (u64, u64) {
        let saved = (self.top, self.wrap_at, self.search_start, self.found.clone());
        let rows = self.rows.max(1);
        match self.mode {
            Mode::Hex => self.top = self.size.div_ceil(16).saturating_sub(rows as u64) * 16,
            Mode::Ascii => {
                let last = self.bol(self.size.saturating_sub(1), SCAN_LIMIT);
                self.top = last;
                if self.wrap {
                    // Останній екранний рядок останнього рядка — межами від
                    // точки не далі `WRAP_BACK_LIMIT` назад: вікно сталого
                    // розміру й для рядка на мегабайти.
                    let width = self.columns.max(1);
                    let (at, _) = self.rows_back_in_line(last, self.size, 1, width, true);
                    self.wrap_at = (last, at);
                    self.scroll_back_wrapped(rows - 1, width);
                } else {
                    self.walk(-(rows as isize - 1));
                }
            }
        }
        let page = (self.top, self.row_start());
        (self.top, self.wrap_at, self.search_start, self.found) = saved;
        page
    }

    /// Остання сторінка файлу (`mcview_moveto_bottom`).
    pub fn to_last_page(&mut self) {
        let (top, at) = self.last_page();
        self.top = top;
        self.wrap_at = (top, at);
        self.moved();
    }

    /// Рядків даних у вікні (`view->data_area.lines`).
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Знайдене — у вікні й по горизонталі (UT-5.1): без переносу збіг лівіше
    /// чи правіше за видиму частину ставить лівий край так, щоб його було
    /// видно (R-302). MC краю не рухає, і збіг лишався невидимим.
    pub fn reveal_column(&mut self, offset: u64) {
        if self.wrap || self.mode != Mode::Ascii {
            return;
        }
        let start = self.line_start_of(offset);
        let bytes = self.read_at(start, offset.saturating_sub(start).min(SCAN_LIMIT) as usize);
        let column: usize = self.decode(&bytes).chars().map(shown_width).sum();
        let columns = self.columns.max(1);
        if column < self.left || column >= self.left + columns {
            self.left = column.saturating_sub(columns / 4);
        }
    }

    /// End (`mcview_moveto_eol`, Ctl-e): без переносу — до кінця верхнього
    /// рядка, так що його останні знаки стають біля правого краю. Лівий
    /// край — у знакомісцях, як і показ (codeReview261009 #24).
    pub fn line_end(&mut self) {
        let columns = self.columns;
        if self.wrap || self.mode != Mode::Ascii {
            return;
        }
        // Рядок до переносу; довший за межу пошуку рядка — до неї.
        let window = self.read_at(self.top, SCAN_LIMIT as usize);
        let raw = match window.iter().position(|b| *b == b'\n') {
            Some(end) => &window[..end],
            None => &window[..],
        };
        let text = self.decode(raw.strip_suffix(b"\r").unwrap_or(raw));
        let width: usize = text.chars().map(shown_width).sum();
        self.left = width.saturating_sub(columns);
    }

    /// `mcview_movement_fixups (view, TRUE)`: після руху пошук іде від
    /// першого видимого рядка, знайдене гасне.
    fn moved(&mut self) {
        self.search_start = self.top;
        self.found = None;
    }

    /// End (`mcview_moveto_bottom`): пошук назад — від кінця файла.
    pub fn search_from_end(&mut self) {
        self.search_start = self.size;
    }

    /// Перехід за номером рядка, зміщенням або відсотком (F-8.6).
    pub fn goto_offset(&mut self, offset: u64) {
        self.place_top(offset);
    }

    /// Перехід за зміщенням із діалогу Goto: у тексті — з початку рядка
    /// (R-220).
    pub fn goto_offset_line(&mut self, offset: u64) {
        let top = self.goto_bol(offset);
        self.place_top(top);
    }

    pub fn goto_percent(&mut self, percent: u64) {
        let top = self.goto_bol(self.size * percent.min(100) / 100);
        self.place_top(top);
    }

    /// Верх переходу за відсотком чи зміщенням: у тексті — початок рядка, як
    /// `mcview_bol` у `mcview_dialog_goto` (`dialogs.c:212-228`); за край
    /// файла й у HEX — як є (R-220).
    fn goto_bol(&mut self, offset: u64) -> u64 {
        if self.mode == Mode::Ascii && offset < self.size { self.line_start_of(offset) } else { offset }
    }

    pub fn goto_line(&mut self, line: u64) {
        if let Some(offset) = self.line_start(line) {
            self.place_top(offset);
        }
    }

    /// Зміщення початку рядка `line` (з одиниці). Рахуємо з початку: індексу
    /// рядків не тримаємо (I-18.2). Для файла на хості Opsbox це його запит
    /// (`lineOffset`), тут — лише для локального джерела.
    fn line_start(&mut self, line: u64) -> Option<u64> {
        let mut offset = 0u64;
        let mut remaining = line.saturating_sub(1);
        while remaining > 0 && offset < self.size {
            let chunk = self.read_at(offset, PAGE as usize);
            if chunk.is_empty() {
                break;
            }
            match line_offset_in(&chunk, &mut remaining) {
                Some(index) => return Some(offset + index as u64),
                None => offset += chunk.len() as u64,
            }
        }
        Some(offset)
    }

    /// Початок рядка, у якому лежить `offset` (`mcview_bol`).
    /// Підсвітку змінено (тема, Ctl-s): кольори рахуються наново (R-225).
    pub fn set_highlighter(&mut self, highlighter: Option<Highlighter>) {
        self.highlighter = highlighter;
        self.syntax_cache = None;
    }

    pub fn line_start_of(&mut self, offset: u64) -> u64 {
        self.bol(offset, SCAN_LIMIT)
    }

    /// Початок рядка, у якому лежить `offset` (OP-9.1): один пошук для Up,
    /// гортання з переносом, End і місця знахідки. Розрив — лише `\n`, як у
    /// рендері (`mcview_bol` рве й на одиночному `\r`, але Up не має знати
    /// межі, якої не знають Down і показ). Шукає не далі `limit` байтів
    /// назад; межу вичерпано — верх стає на неї, вирівняну на початок знака
    /// UTF-8 (MC погоджується на розірваний знак, `ascii.c:174`). Сторінок,
    /// яких нема, просить звичайний сигнал `missed`, як униз.
    fn bol(&mut self, offset: u64, limit: u64) -> u64 {
        let floor = offset.saturating_sub(limit);
        let mut end = offset;
        while end > floor {
            // До межі сторінки: читаємо назад шматками сторінок.
            let start = ((end - 1) / PAGE * PAGE).max(floor);
            let window = self.read_at(start, (end - start) as usize);
            if self.pages.missed || window.is_empty() {
                return offset;
            }
            if let Some(index) = window.iter().rposition(|b| *b == b'\n') {
                return start + index as u64 + 1;
            }
            end = start;
        }
        if floor == 0 {
            return 0;
        }
        // Межа посеред знака: вперед до його початку.
        let head = self.read_at(floor, 4);
        floor + head.iter().take_while(|b| (**b & 0xC0) == 0x80).count() as u64
    }

}

/// Шукає в `chunk` кінець `remaining`-го рядка: зсув після його `\n`, або
/// `None` — і `remaining` зменшено на рядки шматка.
pub fn line_offset_in(chunk: &[u8], remaining: &mut u64) -> Option<usize> {
    for (index, byte) in chunk.iter().enumerate() {
        if *byte == b'\n' {
            *remaining -= 1;
            if *remaining == 0 {
                return Some(index + 1);
            }
        }
    }
    None
}



/// `mcview_get_next_maybe_nroff_char`: `x\bx` — жирний, `_\bx` —
/// підкреслений, `_\bx\bx` — жирний підкреслений; `_\b_` — як попередній
/// підкреслений чи жирний. Навколо керівних знаків форматування нема.
fn nroff(chars: &[(char, usize)]) -> Vec<(char, Attr, usize)> {
    let printable = |c: char| !c.is_control();
    let mut out = Vec::with_capacity(chars.len());
    let mut underscore_is_underlined = false;
    let mut i = 0;
    while i < chars.len() {
        let (c, source) = chars[i];
        let at = |k: usize| chars.get(i + k).map(|(c, _)| *c);
        if !printable(c) || at(1) != Some('\u{8}') || !at(2).is_some_and(printable) {
            out.push((c, Attr::Normal, source));
            i += 1;
            continue;
        }
        let c3 = chars[i + 2].0;
        if c == '_' && at(3) == Some('\u{8}') && at(4) == Some(c3) {
            out.push((c3, Attr::BoldUnderline, source));
            i += 5;
        } else if c == '_' && c3 == '_' {
            out.push(('_', if underscore_is_underlined { Attr::Underline } else { Attr::Bold }, source));
            i += 3;
        } else if c == c3 {
            underscore_is_underlined = false;
            out.push((c, Attr::Bold, source));
            i += 3;
        } else if c == '_' {
            underscore_is_underlined = true;
            out.push((c3, Attr::Underline, source));
            i += 3;
        } else {
            out.push((c, Attr::Normal, source));
            i += 1;
        }
    }
    out
}

/// Рядок, порізаний на шматки шириною `width` знакомісць: широкий знак
/// (CJK) займає два й не розрізається.
/// Скільки знаків рядка цілком лежить лівіше знакомісця `column`.
fn chars_before_column(line: &str, column: usize) -> usize {
    let mut used = 0;
    line.chars()
        .take_while(|c| {
            used += shown_width(*c);
            used <= column
        })
        .count()
}

fn chunks(line: &str, width: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut used = 0;
    for c in line.chars() {
        let w = shown_width(c);
        if used + w > width && !part.is_empty() {
            parts.push(std::mem::take(&mut part));
            used = 0;
        }
        part.push(c);
        used += w;
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

/// Знакомісця знака в переглядачі: керуючий показується крапкою в одне
/// знакомісце, решта — за єдиною шириною знака (`mc_textfile::column`, B-125).
fn shown_width(c: char) -> usize {
    if c.is_control() { 1 } else { mc_textfile::column::char_width(c) }
}

/// Кольори останнього вікна (`Viewer::syntax_cache`).
struct SyntaxCache {
    /// Байт файла, з якого починаються кольори.
    from: u64,
    size: u64,
    colors: std::rc::Rc<Vec<Option<u32>>>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// Файл цілком у пам'яті — як переглядач над прочитаним.
    fn load(path: &std::path::Path) -> Viewer {
        let data = std::fs::read(path).unwrap();
        Viewer::new(path.to_path_buf(), data.len() as u64, data, true)
    }

    fn file_with(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("файл");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[test]
    fn знаки_як_у_mc() {
        let (_dir, path) = file_with("a\tb\x01c\r\n\u{4e2d}\u{6587}xyz\n");
        let mut viewer = load(&path);
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["a       b.c", "\u{4e2d}\u{6587}xyz"]);
        viewer.wrap = true;
        // Широкі знаки займають по два знакомісця й не розрізаються.
        let lines = { viewer.set_window(10, 3); viewer.lines() };
        assert_eq!(lines[lines.len() - 4..lines.len() - 1], ["\u{4e2d}", "\u{6587}x", "yz"]);
    }

    /// Файл, що росте (вивід команди), не застигає: `set_size` бачить новий
    /// розмір, а неповна остання сторінка читається наново.
    #[test]
    fn файл_росте() {
        let mut viewer = paged(b"a\n");
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["a", ""]);
        viewer.set_size(4);
        step(&mut viewer, b"a\nb\n", &|v| {
            v.set_window(2, 80);
            v.lines();
        });
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["a", "b"]);
    }

    /// codeReview261006 #13 (R-66): кеш повний, End просить останню сторінку
    /// — вона не витісняється, щойно прийшла, і крок за скінченну кількість
    /// кругів удається: верх — на початку рядка останньої сторінки. Крок —
    /// справжній перехід на останню сторінку, що читає сторінки.
    #[test]
    fn сторінка_кроку_не_витісняється() {
        const LINE: &[u8] = b"0123456789abcde\n";
        let page = || LINE.repeat(PAGE as usize / LINE.len());
        let size = PAGE * (MAX_PAGES as u64 + 40);
        let mut viewer = Viewer::new(PathBuf::from("x"), size, page(), false);
        viewer.set_window(10, 80);
        for index in 1..=MAX_PAGES as u64 {
            viewer.put_page(index, page());
        }
        let mut done = false;
        for _ in 0..8 {
            if viewer.attempt(&|v| v.to_last_page()) {
                done = true;
                break;
            }
            let wanted = viewer.take_wanted();
            assert!(!wanted.is_empty(), "крок не вдався й нічого не просить");
            for index in wanted {
                viewer.put_page(index, page());
            }
        }
        assert!(done, "End не дійшов до кінця за скінченну кількість кругів");
        let line = LINE.len() as u64;
        assert_eq!(viewer.top % line, 0, "верх — на початку рядка");
        assert_eq!(viewer.top, size - 10 * line, "останні десять рядків на екрані");
    }

    /// #39: PgDn біля кінця не порожнить екрана; у hex початок кратний 16.
    #[test]
    fn гортання_не_за_кінець() {
        let text: String = (0..10).map(|i| format!("рядок {i}\n")).collect();
        let (_dir, path) = file_with(&text);
        let mut viewer = load(&path);
        let _ = { viewer.set_window(20, 80); viewer.lines() };
        { viewer.set_window(24, 80); viewer.walk(20) };
        assert_eq!(viewer.top, 0, "кінець файла вже на екрані");
        viewer.mode = Mode::Hex;
        { viewer.set_window(1, 80); viewer.lines() };
        { viewer.set_window(24, 80); viewer.walk(100) };
        assert_eq!(viewer.top % 16, 0);
        assert!(viewer.top < viewer.size);
    }

    /// 261009 #25, #26: PgDn і End зупиняються, щойно низ дійшов до кінця
    /// файла; фінальний `\n` не дає порожнього нижнього рядка.
    #[test]
    fn остання_сторінка_повна() {
        let text: String = (1..=30).map(|i| format!("{i}\n")).collect();
        let (_dir, path) = file_with(&text);
        let line = |n: usize| text.lines().take(n - 1).map(|l| l.len() as u64 + 1).sum::<u64>();
        for wrap in [false, true] {
            let mut viewer = load(&path);
            viewer.wrap = wrap;
            { viewer.set_window(24, 80); viewer.walk(24) };
            assert_eq!(viewer.top, line(7), "PgDn, перенос {wrap}");
            { viewer.set_window(24, 80); viewer.walk(24) };
            assert_eq!(viewer.top, line(7), "PgDn удруге, перенос {wrap}");
            viewer.goto_offset(0);
            { viewer.set_window(24, 80); viewer.to_last_page() };
            assert_eq!(viewer.top, line(7), "End, перенос {wrap}");
        }
        for wrap in [false, true] {
            let text: String = (1..=60).map(|i| format!("line {i}\n")).collect();
            let (_dir, path) = file_with(&text);
            let mut viewer = load(&path);
            viewer.wrap = wrap;
            let _ = { viewer.set_window(31, 111); viewer.lines() };
            { viewer.set_window(31, 111); viewer.to_last_page() };
            let lines = { viewer.set_window(31, 111); viewer.lines() };
            assert_eq!(lines.first().map(String::as_str), Some("line 30"), "перенос {wrap}");
            assert_eq!(lines.last().map(String::as_str), Some("line 60"), "перенос {wrap}");
        }
        for wrap in [false, true] {
            let text: String = (1..=30).map(|i| format!("line {i}\n")).collect();
            let (_dir, path) = file_with(&text);
            let mut viewer = load(&path);
            viewer.wrap = wrap;
            { viewer.set_window(33, 111); viewer.walk(33) };
            assert_eq!(viewer.top, 0, "весь на екрані, перенос {wrap}");
        }
        // Файл, що весь на екрані: з переносом PgDn не гортає.
        let (_dir, path) = file_with("a\nb\n");
        let mut viewer = load(&path);
        viewer.wrap = true;
        { viewer.set_window(24, 80); viewer.walk(24) };
        assert_eq!(viewer.top, 0);
    }

    /// 260927 #60: довгі рядки — верх стає лише на початок рядка.
    #[test]
    fn pgdn_через_довгі_рядки() {
        let long = "x".repeat(10_000);
        let text = format!("{long}\n{long}\nкінець\n");
        let (_dir, path) = file_with(&text);
        let mut viewer = load(&path);
        { viewer.set_window(1, 10); viewer.walk(2) };
        assert_eq!(viewer.top, 2 * 10_001);
    }

    /// Сторінок бракує — крок відкочується, сторінки просяться; прийшли —
    /// той самий крок удається.
    #[test]
    fn крок_чекає_сторінок() {
        let text: String = (0..20_000).map(|i| format!("рядок {i}\n")).collect();
        let bytes = text.into_bytes();
        let head = bytes[..PAGE as usize].to_vec();
        let mut viewer = Viewer::new(PathBuf::from("x"), bytes.len() as u64, head, false);
        assert!(viewer.attempt(&|v| { v.set_window(24, 80); v.walk(3) }));
        let far = bytes.len() as u64 - 10;
        assert!(!viewer.attempt(&|v| {
            v.goto_offset(far);
            { v.set_window(24, 80); v.walk(-2) };
        }));
        assert_eq!(viewer.top, 3 * "рядок 0\n".len() as u64, "позиція лишилась");
        for index in viewer.take_wanted() {
            let start = (index * PAGE) as usize;
            let end = (start + PAGE as usize).min(bytes.len());
            viewer.put_page(index, bytes[start..end].to_vec());
        }
        assert!(viewer.attempt(&|v| {
            v.goto_offset(far);
            { v.set_window(24, 80); v.walk(-2) };
        }));
        // З середини останнього рядка перше Up — на його початок, друге — на
        // попередній, як у MC (codeReview261011 R-10).
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["рядок 19998"]);
    }

    /// 261009 WGF #53: PgDn в однорядковому файлі на мегабайти не просить
    /// сторінок понад межу сканування.
    #[test]
    fn крок_у_файлі_без_переводів_має_межу() {
        let size = 8 * 1024 * 1024u64;
        let head = vec![b'x'; PAGE as usize];
        let mut viewer = Viewer::new(PathBuf::from("x"), size, head, false);
        let mut asked = 0u64;
        for _ in 0..200 {
            if viewer.attempt(&|v| { v.set_window(24, 80); v.walk(24) }) {
                break;
            }
            for index in viewer.take_wanted() {
                asked += 1;
                viewer.put_page(index, vec![b'x'; PAGE as usize]);
            }
        }
        assert!(asked * PAGE <= SCAN_LIMIT + PREFETCH_AHEAD + PAGE, "сторінок: {asked}");
        assert_eq!(viewer.top, 0, "верх не стає посеред рядка");
    }

    /// OP-2.5: крок, що не вдався, чекає своїх сторінок, а не тих, яких
    /// просить prefetch.
    #[test]
    fn крок_чекає_лише_своїх_сторінок() {
        let text: String = (0..20_000).map(|i| format!("рядок {i}\n")).collect();
        let bytes = text.into_bytes();
        let head = bytes[..PAGE as usize].to_vec();
        let mut viewer = Viewer::new(PathBuf::from("x"), bytes.len() as u64, head, false);
        // Prefetch просить сторінки ще до кроку: вони вже в черзі, коли крок
        // не вдається, і пришпилитися не мають (codeReview261011 R-13).
        viewer.prefetch();
        assert!(viewer.take_wanted().contains(&1));
        viewer.prefetch();
        let far = bytes.len() as u64 - 10;
        assert!(!viewer.attempt(&|v| {
            v.goto_offset(far);
            { v.set_window(24, 80); v.walk(-2) };
        }));
        let last = far / PAGE;
        assert!(viewer.waits_for(last));
        assert!(!viewer.waits_for(1), "сторінка prefetch кроку не тримає");
        viewer.stop_waiting();
        assert!(!viewer.waits_for(last));
    }

    #[test]
    fn двійковий_файл_лише_ascii() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin");
        std::fs::write(&path, b"MZ\0\xe4\xb8\xadok\xff").unwrap();
        let mut viewer = load(&path);
        assert!(viewer.binary);
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["MZ....ok."]);
    }

    #[test]
    fn биті_байти_utf8() {
        let (_dir, path) = file_with("");
        std::fs::write(&path, b"a\xffb\xe4\xb8\n").unwrap();
        let mut viewer = load(&path);
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["a.b.."]);
    }

    #[test]
    fn з_переносом_гортає_екранними_рядками() {
        // Рядок `abcdefgh` на ширині 3 — три екранні рядки.
        let (_dir, path) = file_with("abcdefgh\nxy\nz\n");
        let mut viewer = load(&path);
        viewer.wrap = true;
        assert_eq!({ viewer.set_window(2, 3); viewer.lines() }, vec!["abc", "def"]);
        { viewer.set_window(2, 3); viewer.walk(2) };
        assert_eq!({ viewer.set_window(2, 3); viewer.lines() }, vec!["gh", "xy"], "середину рядка не пропущено");
        { viewer.set_window(2, 3); viewer.walk(1) };
        assert_eq!({ viewer.set_window(2, 3); viewer.lines() }, vec!["xy", "z"]);
        { viewer.set_window(2, 3); viewer.walk(-2) };
        assert_eq!({ viewer.set_window(2, 3); viewer.lines() }, vec!["def", "gh"]);
        { viewer.set_window(2, 3); viewer.walk(-5) };
        assert_eq!({ viewer.set_window(1, 3); viewer.lines() }, vec!["abc"]);
    }

    #[test]
    fn кінець_рядка_ієрогліфів() {
        // 100 ієрогліфів — 200 знакомісць; Ctl-e у вікні на 80 лишає
        // кінець рядка біля правого краю (codeReview261009 #24).
        let line: String = "界".repeat(99) + "端";
        let (_dir, path) = file_with(&format!("{line}\n"));
        let mut viewer = load(&path);
        viewer.set_window(1, 80);
        viewer.line_end();
        let shown = viewer.lines().remove(0);
        assert!(shown.ends_with('端'), "{shown}");
        assert_eq!(shown.chars().count(), 40);
        // Непарна ширина: край посеред ієрогліфа — пробіл на його місці, і
        // кінець рядка й далі біля правого краю (R-182).
        viewer.set_window(1, 81);
        viewer.line_end();
        let shown = viewer.lines().remove(0);
        assert!(shown.starts_with(' ') && shown.ends_with('端'), "{shown}");
        assert_eq!(1 + 2 * (shown.chars().count() - 1), 81);
    }

    #[test]
    fn показує_рядки_і_прокручує() {
        let (_dir, path) = file_with("один\nдва\nтри\nчотири\n");
        let mut viewer = load(&path);
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["один", "два"]);
        { viewer.set_window(2, 80); viewer.walk(2) };
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["три", "чотири"]);
        { viewer.set_window(2, 80); viewer.walk(-1) };
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["два"]);
    }

    #[test]
    fn hex_показує_зміщення_і_ascii() {
        let (_dir, path) = file_with("AB");
        let mut viewer = load(&path);
        viewer.toggle_mode();
        let lines = { viewer.set_window(1, 80); viewer.lines() };
        assert!(lines[0].starts_with("00000000  41 42"), "{}", lines[0]);
        assert!(lines[0].ends_with("AB"), "{}", lines[0]);
    }

    /// Місце знахідки — початок її рядка (`line_start_of`, OP-9.1).
    #[test]
    fn знахідка_стає_на_початок_рядка() {
        let (_dir, path) = file_with("перший\nдругий\nтретій\n");
        let mut viewer = load(&path);
        let found = "перший\nдругий\nтре".len() as u64;
        let top = viewer.line_start_of(found);
        viewer.goto_offset(top);
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["третій"]);
    }

    /// Файл сторінками з «хоста», як у робочому шляху: крок, якому бракує
    /// сторінок, просить їх і повторюється, коли вони прийшли.
    fn paged(bytes: &[u8]) -> Viewer {
        Viewer::new(PathBuf::from("x"), bytes.len() as u64, bytes[..(PAGE as usize).min(bytes.len())].to_vec(), false)
    }

    fn step(viewer: &mut Viewer, bytes: &[u8], step: &dyn Fn(&mut Viewer)) {
        for _ in 0..64 {
            if viewer.attempt(step) {
                return;
            }
            for index in viewer.take_wanted() {
                let start = (index * PAGE) as usize;
                let end = (start + PAGE as usize).min(bytes.len());
                viewer.put_page(index, bytes[start..end].to_vec());
            }
        }
        panic!("крок не вдався");
    }

    /// OP-9.2: Up без переносу над рядком 100 КБ — верх на початку рядка.
    #[test]
    fn up_над_довгим_рядком_без_переносу() {
        let long = "x".repeat(100_000);
        let text = format!("перший\n{long}\nостанній\n");
        let bytes = text.into_bytes();
        let mut viewer = paged(&bytes);
        let last = bytes.len() as u64 - "останній\n".len() as u64;
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.goto_offset(last) });
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(-1) });
        assert_eq!(viewer.top, "перший\n".len() as u64, "верх — на початку довгого рядка");
        // З середини рядка (перехід за зміщенням) Up — на початок свого
        // рядка, а не через рядок (codeReview261011 R-10).
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.goto_offset(50_000) });
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(-1) });
        assert_eq!(viewer.top, "перший\n".len() as u64, "з середини — початок свого рядка");
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(-1) });
        assert_eq!(viewer.top, 0, "далі — попередній рядок");
    }

    /// End над рядком на 1,4 МБ (без переносу): остання сторінка — від
    /// початку довгого рядка, а не верх файла.
    #[test]
    fn end_над_дуже_довгим_рядком() {
        let long = "z".repeat(1_400_000);
        let text = format!("перший\n{long}\nостанній\n");
        let bytes = text.into_bytes();
        let mut viewer = paged(&bytes);
        step(&mut viewer, &bytes, &|v| { v.set_window(24, 80); v.to_last_page() });
        assert_eq!(viewer.top, 0, "усе вміщається на екрані — верх файла");
        let mut viewer = paged(&bytes);
        step(&mut viewer, &bytes, &|v| { v.set_window(1, 80); v.to_last_page() });
        assert_eq!(viewer.top, bytes.len() as u64 - "останній\n".len() as u64);
        step(&mut viewer, &bytes, &|v| { v.set_window(1, 80); v.walk(-1) });
        assert_eq!(viewer.top, "перший\n".len() as u64);
    }

    /// OP-9.2: Up з переносом над рядком 90 000 байтів — так само.
    #[test]
    fn up_над_довгим_рядком_з_переносом() {
        let long = "y".repeat(90_000);
        let text = format!("перший\n{long}\nостанній\n");
        let bytes = text.into_bytes();
        let mut viewer = paged(&bytes);
        viewer.wrap = true;
        let last = bytes.len() as u64 - "останній\n".len() as u64;
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.goto_offset(last) });
        // Один Up — останній видимий рядок довгого абзацу: вікно пошуку
        // назад має сягнути початку абзацу на 90 000 байтів, а не на кілька
        // кілобайтів (codeReview261011 R-13).
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(-1) });
        // Рядки екрана — з усіма сторінками: тут перевіряється верх, а не
        // довантаження.
        for index in 0..=(bytes.len() as u64 / PAGE) {
            let start = (index * PAGE) as usize;
            viewer.put_page(index, bytes[start..(start + PAGE as usize).min(bytes.len())].to_vec());
        }
        let lines = { viewer.set_window(5, 80); viewer.lines() };
        assert!(lines.len() >= 2 && lines[0].chars().all(|c| c == 'y') && lines[1] == "останній", "видимий верх — останній рядок абзацу: {lines:?}");
        // Ще стільки Up, скільки рядків в абзаці, — його початок.
        let rows = 90_000usize.div_ceil(80);
        step(&mut viewer, &bytes, &move |v| { v.set_window(5, 80); v.walk(-(rows as isize - 1)) });
        assert_eq!(viewer.top, "перший\n".len() as u64, "верх — на початку довгого рядка");
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["y".repeat(80)]);
        // Униз посеред абзацу — повні рядки, а не обрізок вікна читання.
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(600) });
        assert_eq!({ viewer.set_window(2, 80); viewer.lines() }, vec!["y".repeat(80), "y".repeat(80)]);
    }

    /// R-92: без переносу Ctl-e на рядку, довшому за вікно показу, ставить
    /// кінець рядка біля правого краю, і його видно.
    #[test]
    fn кінець_довгого_рядка_без_переносу() {
        let text = format!("{}END\nдалі\n", "z".repeat(20_000));
        let bytes = text.into_bytes();
        let mut viewer = paged(&bytes);
        step(&mut viewer, &bytes, &|v| { v.set_window(24, 80); v.line_end() });
        let mut lines = Vec::new();
        for _ in 0..4 {
            lines = { viewer.set_window(24, 80); viewer.lines() };
            for index in viewer.take_wanted() {
                let start = (index * PAGE) as usize;
                viewer.put_page(index, bytes[start..(start + PAGE as usize).min(bytes.len())].to_vec());
            }
        }
        assert!(lines[0].ends_with("END"), "верхній рядок: {:?}", lines[0]);
    }

    /// codeReview261011 R-01 (друге коло): з переносом глибше мегабайта в
    /// одному рядку показ читає вікно сталого розміру — сторінок просить
    /// скінченну кількість і показує повні рядки; Up і End там же.
    #[test]
    fn перенос_глибоко_в_рядку_на_мегабайти() {
        let long = "y".repeat(3 << 20);
        let text = format!("перший\n{long}\nостанній\n");
        let bytes = text.into_bytes();
        let mut viewer = paged(&bytes);
        viewer.wrap = true;
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(25_000) });
        assert!(viewer.row_start() > 1 << 20, "глибше мегабайта");
        // Кадр за кадром: показ просить сторінок, вони приходять — і за
        // кілька кадрів просити більше нічого.
        let mut rounds = 0;
        loop {
            let lines = { viewer.set_window(5, 80); viewer.lines() };
            let wanted = viewer.take_wanted();
            if wanted.is_empty() {
                assert_eq!(lines, vec!["y".repeat(80); 5]);
                break;
            }
            rounds += 1;
            assert!(rounds < 4, "показ просить сторінки без кінця");
            for index in wanted {
                let start = (index * PAGE) as usize;
                viewer.put_page(index, bytes[start..(start + PAGE as usize).min(bytes.len())].to_vec());
            }
        }
        let deep = viewer.row_start();
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.walk(-1) });
        assert_eq!(viewer.row_start(), deep - 80, "Up — на екранний рядок вище");
        step(&mut viewer, &bytes, &|v| { v.set_window(5, 80); v.to_last_page() });
        for index in 0..=(bytes.len() as u64 / PAGE) {
            let start = (index * PAGE) as usize;
            viewer.put_page(index, bytes[start..(start + PAGE as usize).min(bytes.len())].to_vec());
        }
        let mut last = vec!["y".repeat(80); 4];
        last.push("останній".into());
        assert_eq!({ viewer.set_window(5, 80); viewer.lines() }, last, "End — чотири рядки довгого рядка й останній");
    }

    #[test]
    fn перехід_за_номером_рядка() {
        let (_dir, path) = file_with("a\nb\nc\nd\n");
        let mut viewer = load(&path);
        viewer.goto_line(3);
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }, vec!["c"]);
    }

    #[test]
    fn зміна_кодування_міняє_показ() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("файл");
        // «Привіт» у windows-1251.
        let bytes = [0xCF, 0xF0, 0xE8, 0xE2, 0xB3, 0xF2];
        std::fs::write(&path, bytes).unwrap();
        let mut viewer = load(&path);
        assert_ne!({ viewer.set_window(1, 80); viewer.lines() }[0], "Привіт", "у UTF-8 це не читається");
        assert!(viewer.set_codepage(Some(5)), "Windows 1251");
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }[0], "Привіт");
        assert!(viewer.set_codepage(Some(6)), "CP 437 через iconv");
        assert!(viewer.set_codepage(None));
    }

    #[test]
    fn невідоме_кодування_не_приймається() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("файл");
        std::fs::write(&path, "x").unwrap();
        let mut viewer = load(&path);
        assert!(!viewer.set_codepage(Some(99)));
    }

    #[test]
    fn перенос_рядків_ріже_довгий_рядок() {
        let (_dir, path) = file_with("абвгдежзик\n");
        let mut viewer = load(&path);
        viewer.toggle_wrap();
        assert_eq!({ viewer.set_window(3, 4); viewer.lines() }, vec!["абвг", "дежз", "ик"]);
    }

    #[test]
    fn nroff_жирний_і_підкреслений() {
        let (_dir, path) = file_with("N\x08NA\x08AME _\x08x _\x08b\x08b\n");
        let mut viewer = load(&path);
        assert_eq!({ viewer.set_window(1, 80); viewer.lines() }[0], "N.NA.AME _.x _.b.b");
        viewer.toggle_nroff();
        let line = { viewer.set_window(1, 80); viewer.marked_lines() }.remove(0);
        assert_eq!(line.text, "NAME x b");
        use Attr::*;
        assert_eq!(line.attrs, vec![Bold, Bold, Normal, Normal, Normal, Underline, Normal, BoldUnderline]);
    }

    #[test]
    fn кольори_sgr() {
        let (_dir, path) = file_with("a\x1b[31mb\x1b[0mc \x1b[1;38;2;1;2;3md\n");
        let mut viewer = load(&path);
        viewer.ansi = true;
        let line = { viewer.set_window(1, 80); viewer.marked_lines() }.remove(0);
        assert_eq!(line.text, "abc d");
        assert_eq!(line.colors, vec![None, Some(1 << 8), None, None, Some(0x010203ff)]);
        assert_eq!(line.attrs[4], Attr::Bold);
    }

    const PACE: Pace = Pace { start: 0., fade: 40. };

    /// Прокрутка: місце — одразу, показане відстало рівно на стільки екранних
    /// рядків, на скільки місце зсунулося; кінець показаного — від місця.
    #[test]
    fn показане_відстає_на_пройдені_рядки() {
        let text: String = (0..60).map(|i| format!("{i:02} {}\n", "x".repeat(i % 25))).collect();
        let (_dir, path) = file_with(&text);
        for (mode, wrap) in [(Mode::Ascii, false), (Mode::Ascii, true), (Mode::Hex, false)] {
            let mut viewer = load(&path);
            (viewer.mode, viewer.wrap) = (mode, wrap);
            viewer.set_window(10, 12);
            let start = viewer.lines();
            assert!(viewer.attempt(&|v| v.scroll(7, PACE)));
            assert_eq!(viewer.glide.rest(), 7.);
            let place = viewer.lines();
            let end = viewer.dpy_end;
            let shown: Vec<_> = viewer.shown_lines(7).into_iter().map(|line| line.text).collect();
            assert_eq!(shown[..10], start[..], "{mode:?} {wrap}: показане ще там, де було");
            assert_eq!(shown[7..17], place[..]);
            assert_eq!(viewer.dpy_end, end, "кінець — від місця");
            // Показане нижче за місце — рух угору.
            let below: Vec<_> = viewer.shown_lines(-3).into_iter().map(|line| line.text).collect();
            assert_eq!(below[..7], place[3..]);
            assert_eq!(viewer.dpy_end, end);
            // До кінця файла лишилося менше, ніж просили: лишок — пройдене.
            viewer.glide.stop();
            assert!(viewer.attempt(&|v| v.scroll(1000, PACE)));
            let there = viewer.glide.rest();
            viewer.lines();
            assert!(viewer.attempt(&|v| v.scroll(-(there as isize), PACE)));
            assert_eq!(viewer.glide.rest(), 0.);
            assert_eq!(viewer.lines(), place);
            // Перехід на назване місце показується одразу.
            assert!(viewer.attempt(&|v| v.scroll(5, PACE)));
            assert!(viewer.attempt(&|v| v.goto_offset(0)));
            assert!(!viewer.glide.is_moving());
        }
    }

    #[test]
    fn пальці_не_ведуть_показане_за_край() {
        let text: String = (0..60).map(|i| format!("{i}\n")).collect();
        let (_dir, path) = file_with(&text);
        let mut viewer = load(&path);
        viewer.set_window(10, 12);
        viewer.lines();
        viewer.attempt(&|v| v.follow(-0.3, PACE));
        assert_eq!((viewer.top, viewer.glide.rest()), (0, 0.));
        viewer.attempt(&|v| v.follow(1.3, PACE));
        assert_eq!((viewer.top, (viewer.glide.rest() * 10.).round()), (2, -3.));
        viewer.attempt(&|v| v.to_last_page());
        viewer.lines();
        viewer.attempt(&|v| v.follow(0.3, PACE));
        assert_eq!(viewer.glide.rest(), 0.);
        // Одна подія проходить до кінця більше, ніж лишилося.
        let last = viewer.top;
        viewer.attempt(&|v| v.scroll(-3, PACE));
        viewer.glide.stop();
        viewer.lines();
        viewer.attempt(&|v| v.follow(7., PACE));
        assert_eq!((viewer.top, viewer.glide.rest()), (last, 0.));
    }

    /// Кольори не залежать від того, чи аркуш їде.
    #[test]
    fn кольори_в_русі_ті_самі() {
        let text: String = (0..3000).map(|i| format!("{i:04} слово\n")).collect();
        let (_dir, path) = file_with(&text);
        let runs = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = runs.clone();
        let mut viewer = load(&path);
        viewer.set_highlighter(Some(Box::new(move |text: &str| {
            seen.set(seen.get() + 1);
            // Колір — від тексту самого рядка.
            let mut at = 0;
            text.split_inclusive('\n')
                .map(|line| {
                    let range = at..at + line.len();
                    at += line.len();
                    (range, line.trim().chars().take(4).filter_map(|c| c.to_digit(10)).sum::<u32>() + 1)
                })
                .collect()
        })));
        viewer.set_window(10, 20);
        viewer.goto_offset(1500 * 16);
        viewer.lines();
        for up in -20..20 {
            for line in viewer.shown_lines(up) {
                let sum: u32 = line.text.chars().take(4).filter_map(|c| c.to_digit(10)).sum();
                assert_eq!(line.colors.first().copied().flatten(), Some(sum + 1), "{up}: {}", line.text);
            }
        }
        assert_eq!(runs.get(), 1, "у русі кольорів не перелічують");
    }
}
