//! Підсвітка синтаксису: граматики tree-sitter і запити підсвітки з крейта
//! `grammars` Zed, без мовних серверів. Крейт `languages` Zed тягне забагато
//! зайвого (`project`, а через нього `client`), тож узято лише граматики;
//! мовні сервери підключаться окремо, без `project` (PRD §1.2b).
//! Кольори — синтаксична тема з `mc_theme::syntax_theme`.
//!
//! Мова «готується» (компілюються її запити) один раз за сеанс і лишається в
//! реєстрі. Мови з `preload_languages` готуються у фоні після старту
//! (`preload`), решта — коли вперше знадобились (DR-048).

use std::path::Path;
use std::sync::Arc;

use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, AsyncApp, Entity, Global, WeakEntity};
use language::{Buffer, LanguageRegistry, LoadedLanguage, ParseStatus};

/// Мови з `grammars/src/*` (крім службової `zed-keybind-context`).
/// `markdown-inline` і `jsdoc` — лише для вкладень у markdown і JS.
const LANGUAGES: &[&str] = &[
    "bash",
    "c",
    "cpp",
    "css",
    "diff",
    "gitcommit",
    "go",
    "gomod",
    "gowork",
    "javascript",
    "jsdoc",
    "json",
    "jsonc",
    "markdown",
    "markdown-inline",
    "python",
    "regex",
    "rust",
    "tsx",
    "typescript",
    "yaml",
];

struct Languages {
    registry: Arc<LanguageRegistry>,
    /// Ім'я мови й шаблон першого рядка (`#!/bin/bash`) — для файлів без
    /// розширення, як шаблони `syntax/Syntax` у MC.
    first_lines: Vec<(String, regex::Regex)>,
    /// Ім'я мови в реєстрі → каталог у `grammars` (там її `injections.scm`).
    dirs: Vec<(String, &'static str)>,
    /// Відкриті буфери: коли мова вкладення довантажилась, їх треба
    /// перерозібрати — у Zed це робить `Project`.
    buffers: Vec<WeakEntity<Buffer>>,
    /// Текст, довший за стільки байтів, повного розбору не має (B-039,
    /// SPEC instant-open FO-10.4): мова в нього — лише для шматка.
    size_limit: Option<usize>,
    /// Буфери понад поріг і їхня мова: кольори — розбором шматка навколо
    /// видимого (`chunk_colors`), а не деревом усього тексту.
    chunk_only: Vec<(WeakEntity<Buffer>, Arc<language::Language>)>,
    /// Репліки, що не чекали повного розбору (FO-7.3): поки перший розбір
    /// не скінчився, кольори — шматком. Буфер вікна сюди не потрапляє: він
    /// малий і розібраний до показу, а під час перерозбору Zed тримає старі
    /// кольори.
    unparsed: Vec<WeakEntity<Buffer>>,
}

impl Global for Languages {}

fn languages(cx: &mut App) -> &mut Languages {
    if !cx.has_global::<Languages>() {
        let registry = Arc::new(LanguageRegistry::new(cx.background_executor().clone()));
        registry.register_native_grammars(grammars::native_grammars());
        let mut first_lines = Vec::new();
        let mut dirs = Vec::new();
        for &name in LANGUAGES {
            let config = grammars::load_config(name);
            dirs.push((config.name.to_string(), name));
            if let Some(pattern) = &config.matcher.first_line_pattern {
                first_lines.push((config.name.to_string(), pattern.clone()));
            }
            registry.register_language(
                config.name.clone(),
                config.grammar.clone(),
                config.matcher.clone(),
                config.hidden,
                None,
                Arc::new(move || {
                    let config = config.clone();
                    async move {
                        Ok(LoadedLanguage {
                            config,
                            queries: queries(name),
                            context_provider: None,
                            toolchain_provider: None,
                            manifest_name: None,
                        })
                    }
                    .boxed()
                }),
            );
        }
        // Мови з розширень Zed (B-036): вшиті мають перевагу.
        let taken: Vec<String> = dirs.iter().map(|(name, _)| name.clone()).collect();
        for extension in crate::extensions::installed() {
            for (name, first_line) in crate::extensions::register(&registry, &extension, &taken) {
                if let Some(pattern) = first_line {
                    first_lines.push((name, pattern));
                }
            }
        }
        reparse_on_new_languages(&registry, cx);
        cx.set_global(Languages {
            registry,
            first_lines,
            dirs,
            buffers: Vec::new(),
            size_limit: None,
            chunk_only: Vec::new(),
            unparsed: Vec::new(),
        });
    }
    cx.global_mut::<Languages>()
}

/// Мови щойно встановленого розширення — у реєстр, без перезапуску (B-036).
/// Повертає назви зареєстрованих мов.
pub fn register_extension(extension: &crate::extensions::Installed, cx: &mut App) -> Vec<String> {
    let languages = languages(cx);
    let taken: Vec<String> = languages.dirs.iter().map(|(name, _)| name.clone()).collect();
    let registered = crate::extensions::register(&languages.registry, extension, &taken);
    let names = registered.iter().map(|(name, _)| name.clone()).collect();
    for (name, first_line) in registered {
        if let Some(pattern) = first_line {
            languages.first_lines.push((name, pattern));
        }
    }
    names
}

/// Запити мови з `grammars` плюс наші доповнення: у markdown-inline Zed
/// фарбує весь `**жирний**` фрагмент, а MC (`markdown.syntax`) — лише
/// маркери: `**` / `__` білі, `*` / `_` жовті, текст між ними звичайний.
fn queries(name: &str) -> language::LanguageQueries {
    let mut queries = grammars::load_queries(name);
    if name == "markdown-inline" {
        let extra = "\n(strong_emphasis (emphasis_delimiter) @punctuation.markup.strong)\n\
                     (emphasis (emphasis_delimiter) @punctuation.markup.emphasis)\n";
        let highlights = queries.highlights.take().unwrap_or_default();
        queries.highlights = Some(format!("{highlights}{extra}").into());
    }
    queries
}

/// Щойно в реєстрі з'явилась нова мова, відкриті буфери з вкладеннями
/// невідомих досі мов перерозбираються — блок ```` ```python ````,
/// дописаний під час редагування, підсвітиться, коли python буде готовий.
fn reparse_on_new_languages(registry: &Arc<LanguageRegistry>, cx: &mut App) {
    let mut changes = registry.subscribe();
    cx.spawn(async move |cx| {
        while changes.next().await.is_some() {
            cx.update(|cx| {
                crate::indent::languages_changed(cx);
                let buffers = &mut cx.global_mut::<Languages>().buffers;
                buffers.retain(|buffer| buffer.upgrade().is_some());
                let open: Vec<_> = buffers.iter().filter_map(WeakEntity::upgrade).collect();
                for buffer in open {
                    buffer.update(cx, |buffer, cx| {
                        if buffer.contains_unknown_injections() {
                            buffer.reparse(cx, false);
                        }
                    });
                }
            });
        }
    })
    .detach();
}

/// Таблиці підсвітки мов будуються за темою реєстру, а реєстр бере її
/// лише при відкритті файла: без цього після Ctl-s «вимкнути, увімкнути»
/// мови лишались би з порожньою темою, доки не відкриється ще щось.
pub fn theme_changed(cx: &mut App) {
    let languages = languages(cx);
    let registry = languages.registry.clone();
    let open: Vec<_> = languages.buffers.iter().filter_map(WeakEntity::upgrade).collect();
    registry.set_theme(theme::ActiveTheme::theme(cx).clone());
    for buffer in open {
        buffer.update(cx, |_, cx| cx.notify());
    }
}

/// Поріг розміру тексту для мови: великий файл відкривається без розбору.
pub fn set_size_limit(limit: Option<usize>, cx: &mut App) {
    languages(cx).size_limit = limit;
}

/// Репліка ще не мала повного розбору (FO-7.5): кольори — шматком. Перший
/// розбір скінчився — більше ніколи: наступні перерозбори наростають і
/// тримають старі кольори.
pub fn awaits_parse(buffer: &Entity<Buffer>, cx: &mut App) -> bool {
    let parsed = is_parsed(buffer, cx);
    let languages = languages(cx);
    languages.unparsed.retain(|known| known.upgrade().is_some_and(|known| !(parsed && known.entity_id() == buffer.entity_id())));
    !parsed && languages.unparsed.iter().any(|known| known.entity_id() == buffer.entity_id())
}

/// Мова буфера понад поріг — для розбору шматка (FO-10.4).
pub fn chunk_language(buffer: &Entity<Buffer>, cx: &mut App) -> Option<Arc<language::Language>> {
    let languages = languages(cx);
    languages.chunk_only.retain(|(known, _)| known.upgrade().is_some());
    languages.chunk_only.iter().find(|(known, _)| known.entity_id() == buffer.entity_id()).map(|(_, language)| language.clone())
}

/// Реєстр мов редактора — і для підсвітки коду в Markdown переглядача.
pub fn registry(cx: &mut App) -> Arc<LanguageRegistry> {
    let registry = languages(cx).registry.clone();
    registry.set_theme(theme::ActiveTheme::theme(cx).clone());
    registry
}

/// Готує у фоні мови зі списку `preload_languages` — разом із мовами, які
/// вони вкладають за своїми запитами (markdown → markdown-inline, rust →
/// regex): інакше файл «підготовленої» мови однаково чекав би на них.
/// Ім'я — назва мови без огляду на регістр (`markdown`, `JavaScript`) або
/// розширення (`cpp`, `md`). Результат — імена, яких серед доступних мов нема.
pub fn preload(names: &[String], cx: &mut App) -> gpui::Task<Vec<String>> {
    let languages = languages(cx);
    let (registry, dirs) = (languages.registry.clone(), languages.dirs.clone());
    let names = names.to_vec();
    let warm_registry = registry.clone();
    let done = cx.background_spawn(async move {
        let loads = names.iter().map(|name| {
            let registry = registry.clone();
            async move { registry.language_for_name_or_extension(name).await.ok() }
        });
        let loaded = futures::future::join_all(loads).await;
        let missing = names
            .iter()
            .zip(&loaded)
            .filter(|(_, language)| language.is_none())
            .map(|(name, _)| name.clone())
            .collect();
        let injected: Vec<_> = loaded.iter().flatten().flat_map(|language| {
            injection_names(&dirs, language.name().as_ref(), None).into_iter().map(|name| {
                let registry = registry.clone();
                async move { registry.language_for_name_or_extension(&name).await.ok() }
            })
        }).collect();
        let mut ready: Vec<_> = loaded.into_iter().flatten().collect();
        ready.extend(futures::future::join_all(injected).await.into_iter().flatten());
        (missing, ready)
    });
    // Перший розбір мови в процесі дорогий (у debug ~120 мс на мову) —
    // робимо його тут, у фоні, на порожньому тексті: інакше він дістанеться
    // першому відкритому файлу цієї мови.
    cx.spawn(async move |cx| {
        let (missing, ready) = done.await;
        for language in ready {
            let snapshot = cx.update(|cx| {
                Buffer::build_snapshot(String::new().into(), Some(language), Some(warm_registry.clone()), None, cx)
            });
            cx.background_spawn(snapshot).await;
        }
        missing
    })
}

/// Призначає буферу мову (за іменем файла, без збігу — за першим рядком) і
/// чекає, поки буфер розібрано разом із вкладеннями: редактор показується
/// лише з готовою підсвіткою, без миготіння.
pub async fn prepare(buffer: Entity<Buffer>, path: &Path, text: &str, cx: &mut AsyncApp) {
    prepare_as(buffer, path, text, None, cx).await;
}

/// Те саме, але мова — названа (`SyntaxChoose`, B-038), а не впізнана за
/// файлом. Назви, якої в реєстрі нема, — без підсвітки.
pub async fn prepare_as(buffer: Entity<Buffer>, path: &Path, text: &str, forced: Option<String>, cx: &mut AsyncApp) {
    let first_line = text.lines().next().unwrap_or_default().to_string();
    prepare_inner(buffer.clone(), path, &first_line, text, text.len(), forced, cx).await;
    parsed(&buffer, cx).await;
}

/// Репліка F4 (SPEC instant-open FO-7.3): мова призначена, а повного розбору
/// не чекають — правити можна, щойно текст у Pult (PRD FO-5). Пробний розбір
/// (прогрів мови) — на тексті вікна `trial`, а не всього файла (FO-7.4);
/// поріг — за розміром усього тексту `size` (FO-10.4).
pub async fn prepare_unparsed(buffer: Entity<Buffer>, path: &Path, first_line: &str, trial: &str, size: usize, cx: &mut AsyncApp) {
    cx.update(|cx| languages(cx).unparsed.push(buffer.downgrade()));
    prepare_inner(buffer, path, first_line, trial, size, None, cx).await;
}

/// Чи скінчився фоновий розбір буфера.
pub fn is_parsed(buffer: &Entity<Buffer>, cx: &gpui::App) -> bool {
    *buffer.read(cx).parse_status().borrow() == ParseStatus::Idle
}

/// Буфер вікна файла (SPEC instant-open FO-4.1): мова — за іменем і першим
/// рядком **файла**, а не вікна; пробний розбір і вкладення — з тексту вікна.
pub async fn prepare_window(buffer: Entity<Buffer>, path: &Path, first_line: &str, text: &str, cx: &mut AsyncApp) {
    prepare_inner(buffer.clone(), path, first_line, text, text.len(), None, cx).await;
    parsed(&buffer, cx).await;
}

async fn prepare_inner(buffer: Entity<Buffer>, path: &Path, first_line: &str, text: &str, size: usize, forced: Option<String>, cx: &mut AsyncApp) {
    let Some((registry, load, chunk_only)) = cx.update(|cx| {
        let languages = languages(cx);
        // Кожен виклик (`< Auto >`, вибір мови) — той самий буфер; у списку
        // він один, мертві — геть (codeReview260929 WGF #84).
        languages.buffers.retain(|known| known.upgrade().is_some());
        if !languages.buffers.iter().any(|known| known.entity_id() == buffer.entity_id()) {
            languages.buffers.push(buffer.downgrade());
        }
        let registry = languages.registry.clone();
        let by_first_line = languages
            .first_lines
            .iter()
            .find(|(_, pattern)| pattern.is_match(first_line))
            .map(|(name, _)| name.clone());
        let too_big = languages.size_limit.is_some_and(|limit| size > limit);
        // Вкладені мови (код у markdown) беруться з того самого реєстру.
        buffer.read(cx).set_language_registry(registry.clone());
        // Вибрана вручну мова понад поріг — теж лише для шматка: повного
        // розбору там нема назавжди (FO-10.4, R-88).
        if let Some(name) = forced {
            if too_big {
                buffer.update(cx, |buffer, cx| buffer.set_language(None, cx));
            }
            return Some((registry.clone(), registry.language_for_name(&name).map(Result::ok).boxed(), too_big));
        }
        // Мови за файлом нема (чи файл завеликий) — і вибрана раніше вручну
        // знімається: «автоматично» тут означає «без мови» (codeReview260929
        // WGF #84, 261006-1100 WGF #36).
        let none = |cx: &mut App| {
            buffer.update(cx, |buffer, cx| buffer.set_language(None, cx));
            None
        };
        // Понад поріг повного розбору нема: мова — лише для шматка (FO-10.4).
        if too_big {
            buffer.update(cx, |buffer, cx| buffer.set_language(None, cx));
        }
        let load = match (registry.language_for_file_path(path), by_first_line) {
            (Some(id), _) => registry
                .load_language(id)
                .map(|result| result.ok().and_then(Result::ok))
                .boxed(),
            (None, Some(name)) => registry.language_for_name(&name).map(Result::ok).boxed(),
            (None, None) => return none(cx),
        };
        Some((registry, load, too_big))
    }) else {
        return;
    };
    let Some(language) = load.await else {
        cx.update(|cx| buffer.update(cx, |buffer, cx| buffer.set_language(None, cx)));
        return;
    };
    if chunk_only {
        cx.update(|cx| {
            registry.set_theme(theme::ActiveTheme::theme(cx).clone());
            languages(cx).chunk_only.push((buffer.downgrade(), language));
        });
        return;
    }

    // Мови вкладень готуються до розбору: тоді перший же розбір — з ними, і
    // редактор з'являється з повною підсвіткою. Беруться лише ті, що є серед
    // доступних: `comment`, `sql` та інші мови розширень, яких у реєстрі нема,
    // просто пропускаються — на них ніхто не чекає.
    let dirs = cx.update(|cx| languages(cx).dirs.clone());
    let mut seen = vec![language.name().to_string()];
    let mut level = injection_names(&dirs, &seen[0], Some(text));
    while !level.is_empty() {
        let loads = level
            .drain(..)
            .filter(|name| !seen.iter().any(|s| s.eq_ignore_ascii_case(name)))
            .map(|name| {
                let registry = registry.clone();
                async move { registry.language_for_name_or_extension(&name).await.ok() }
            });
        for injected in futures::future::join_all(loads).await.into_iter().flatten() {
            let name = injected.name().to_string();
            if !seen.contains(&name) {
                level.extend(injection_names(&dirs, &name, None));
                seen.push(name);
            }
        }
    }

    // Перший розбір мови в процесі дорогий (у debug ~120 мс) — пробний
    // розбір у фоні, щоб `set_language` нижче не замикав головний потік.
    let trial = cx.update(|cx| {
        Buffer::build_snapshot(text.into(), Some(language.clone()), Some(registry.clone()), None, cx)
    });
    cx.background_spawn(trial).await;
    cx.update(|cx| {
        // Кольори — з поточної теми Zed, куди `mc_theme` поклав свої.
        registry.set_theme(theme::ActiveTheme::theme(cx).clone());
        buffer.update(cx, |buffer, cx| buffer.set_language(Some(language), cx));
    });
}

/// Назви мов реєстру за абеткою — для «Choose syntax highlighting».
pub fn language_names(cx: &mut gpui::App) -> Vec<String> {
    let mut names: Vec<String> = languages(cx).registry.language_names().into_iter().map(|n| n.to_string()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// Мова файла для підсвітки поза буфером (простий переглядач, B-021): за
/// іменем, без збігу — за першим рядком; запити підсвітки — з кольорами
/// поточної теми.
pub async fn language_for(path: &Path, first_line: &str, cx: &mut AsyncApp) -> Option<Arc<language::Language>> {
    let (registry, load) = cx.update(|cx| {
        let languages = languages(cx);
        let registry = languages.registry.clone();
        let by_first_line = languages
            .first_lines
            .iter()
            .find(|(_, pattern)| pattern.is_match(first_line))
            .map(|(name, _)| name.clone());
        let load = match (registry.language_for_file_path(path), by_first_line) {
            (Some(id), _) => registry
                .load_language(id)
                .map(|result| result.ok().and_then(Result::ok))
                .boxed(),
            (None, Some(name)) => registry.language_for_name(&name).map(Result::ok).boxed(),
            (None, None) => return None,
        };
        Some((registry, load))
    })?;
    let language = load.await?;
    cx.update(|cx| registry.set_theme(theme::ActiveTheme::theme(cx).clone()));
    Some(language)
}

/// Мови, які може вкласти мова `name`: із `#set! injection.language "…"` її
/// `injections.scm`, а для markdown — ще й з рядків ```` ```python ```` у
/// тексті (там мову називає сам документ).
fn injection_names(dirs: &[(String, &'static str)], name: &str, text: Option<&str>) -> Vec<String> {
    let Some(&(_, dir)) = dirs.iter().find(|(language, _)| language == name) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    if let Some(file) = grammars::get_file(&format!("{dir}/injections.scm")) {
        let query = String::from_utf8_lossy(&file.data);
        let pattern = regex::Regex::new(r#"injection\.language\s+"([^"]+)""#).expect("шаблон");
        names.extend(pattern.captures_iter(&query).map(|c| c[1].to_string()));
    }
    if dir == "markdown"
        && let Some(text) = text
    {
        for line in text.lines() {
            let line = line.trim_start();
            let info = line
                .strip_prefix("```")
                .or_else(|| line.strip_prefix("~~~"))
                .map(|rest| rest.trim_start_matches(['`', '~']).trim());
            if let Some(word) = info.and_then(|info| info.split_whitespace().next()) {
                names.push(word.to_string());
            }
        }
    }
    names
}

/// Чекає, поки фоновий розбір буфера закінчиться.
async fn parsed(buffer: &Entity<Buffer>, cx: &mut AsyncApp) {
    let mut status = cx.update(|cx| buffer.read(cx).parse_status());
    while *status.borrow() != ParseStatus::Idle {
        if status.changed().await.is_err() {
            return;
        }
    }
}
