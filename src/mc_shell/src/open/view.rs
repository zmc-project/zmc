//! Перегляд: F3, View raw, простий переглядач, вигляди файла.

use std::path::PathBuf;
use std::sync::Arc;

use mc_vfs::VfsPath;

use mc_markdown::{Answer, At as DocAt};
use mc_session::document::EntryHow;
use mc_session::{Found, ViewFile};

use super::*;
use crate::markdown::{AROUND, MarkdownView, is_markdown};
use crate::views::{IMAGE_MAX, image_format, is_image, is_text, name_of};

/// Куди стає новий вигляд файла: новий екран чи замість вигляду активного.
/// `false` — вигляд нікуди не став (екран, що його просив, уже не згори).
/// Повертає номер екрана, на який вигляд став. Простий переглядач лягає
/// разом із файлом, відкритим для нього в Opsbox (`ViewFile`, PT-6.23).
pub(super) type Place = Box<dyn FnOnce(&mut McShell, FileView, Option<ViewFile>, &mut Window, &mut Context<McShell>) -> Option<u64>>;

/// Файл переглядача — у джерело простого переглядача: воно живе в ньому
/// й зникає з ним (SB-1.1).
fn with_source(this: &mut McShell, mut view: FileView, file: Option<ViewFile>) -> FileView {
    if let (FileView::Text { viewer, source, .. }, Some(file)) = (&mut view, file) {
        *source = Some(this.view_source(viewer.id, file));
    }
    view
}

/// Продовження й пункт списку сесії запиту, що їдуть до екрана, якого ще
/// нема. Не доїхали (відкриття впало) — щойно доданий пункт закривається
/// разом із ними.
pub(super) struct After {
    pub(super) then: Option<Then>,
    pub(super) claim: Option<EntryClaim>,
    pub(super) reply: Option<OpenReply>,
    /// Де файл покинули востаннє — позиція пункту (`Entry.view`, PT-5.11).
    pub(super) pos: Option<mc_textfile::FilePos>,
    /// Набір наперед відкриття: їде до екрана разом із пунктом.
    pub(super) typeahead: Option<TypeaheadHold>,
    /// Рядок із запиту (з нуля) — важить більше за позицію пункту: F3 у
    /// результатах Find стає на рядок збігу, як `view_file_at_line` MC
    /// (R-157).
    pub(super) line: Option<u64>,
    /// Позицію вже взяв показ (вікно стає на зміщення саме, FO-4.7):
    /// екранові лишаються закладки (screen-state SS-1.1, R-08).
    pub(super) placed: bool,
}

/// Текст сирого показу: вигляд не текст, сирці з буфера редактора чи
/// документ, що читається.
enum RawSource {
    Text,
    Twin(Box<mc_editor::McEditor>),
    /// Вигляд вікна файла (SPEC instant-open розділ 4).
    Window,
}

fn push_place(path: &VfsPath, after: After) -> Place {
    let path = mc_vfs::DocPlace::Path(path.clone());
    Box::new(move |this, view, file, window, cx| {
        let After { then, claim, reply, pos, typeahead, placed, .. } = after;
        // Esc до першого кадру скасував відкриття (FO-6.2).
        if !typeahead.is_none_or(|hold| hold.place(window)) {
            return None;
        }
        let view = with_source(this, view, file);
        let mut screen = FileScreen::viewing(&path, view);
        // Екран — кеш пункту (EK-3.2): і вигляд без буфера (Markdown,
        // картинка, двійковий файл) теж.
        screen.key = claim.and_then(EntryClaim::take);
        // Закладки `filepos` — екрану за будь-якого показу (SS-1.1, R-08).
        if let Some(pos) = &pos {
            screen.saved_bookmarks = pos.bookmarks.clone();
        }
        let id = this.push_file(screen, pos.filter(|_| !placed), window, cx);
        this.opened(id, then, reply, window, cx);
        Some(id)
    })
}

/// Замість вигляду екрана `target`, з якого вигляд просили. Новий вигляд
/// ставиться, лише поки цей екран згори: далі з ним працюють кроки
/// активного переглядача (`viewer_step`) і фокус. Пішли на інший екран —
/// вигляд, що довантажився, відкидається, а не лягає в чужий файл.
pub(super) fn set_place(target: crate::targets::Target) -> Place {
    Box::new(move |this, view, file, window, cx| {
        if !this.still(&target) {
            return None;
        }
        let view = with_source(this, view, file);
        this.set_view(view, window, cx);
        Some(this.active_screen())
    })
}

impl McShell {
    /// View (F3) з панелей, пошуку, історії: файл у режимі перегляду. Уже
    /// відкритий — його екран у перегляд. Raw — завжди текстом (ViewRaw,
    /// Sht-F3): без Markdown, картинок і `mc.ext.ini`.
    pub(super) fn open_view(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.target_screen(&request);
        if let Some(id) = screen {
            let OpenRequest { then, reply, at, .. } = request;
            let line = line_of(at);
            let then = match line {
                Some(line) => Some(view_line_then(then, line)),
                None => then,
            };
            self.activate_screen(id);
            self.switch_to_view(line, window, cx);
            self.opened(id, then, reply, window, cx);
            return;
        }
        // Перегляд — лише файла з іменем: дані без файла показує `Output`.
        let mc_vfs::DocPlace::Path(path) = request.path.clone() else { return };
        // Файл пункту для перегляду відкриває Opsbox (P-6.2, PT-5.10,
        // PT-6.23): розмір, початок і позиція — у відповіді; за ними — режим.
        // Без пункту — файл за шляхом.
        let found = request.claim.as_ref().and_then(EntryClaim::key).and_then(mc_session::document::EntryKey::view);
        self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
            move |host| async move {
                let Found { object, reply } = found.unwrap_or_else(|| {
                    let Found { object, reply } = host.viewer().open(&path);
                    Found { object, reply: reply.map(|reply| reply.map(|probe| mc_session::document::Viewed { probe, pos: None, buffered: false, modified: false, codepage: String::new() })) }
                });
                reply.await.map(|viewed| (object, viewed))
            },
            move |this, opened, window, cx| this.view_opened(request, opened.passed_on(), window, cx),
            window,
            cx,
        );
    }

    /// Файл пункту для перегляду відкрито (`Entry.view` після `add` чи на
    /// ключі, PT-5.10): режим за розміром і початком, позиція — з пункту.
    pub(super) fn view_opened(&mut self, mut request: OpenRequest, opened: mc_vfs::VfsResult<(ViewFile, mc_session::document::Viewed)>, window: &mut Window, cx: &mut Context<Self>) {
        let raw = matches!(request.how, Open::Raw);
        // Екран пункту вже є — запит лягає на нього: екран став, і Esc до
        // відповіді скасовує й це відкриття (FO-6.2).
        if let Some(id) = self.target_screen(&request) {
            if !request.typeahead_placed(window) {
                return;
            }
            let OpenRequest { then, reply, at, .. } = request;
            let line = line_of(at);
            let then = match line {
                Some(line) => Some(view_line_then(then, line)),
                None => then,
            };
            self.activate_screen(id);
            self.switch_to_view(line, window, cx);
            self.opened(id, then, reply, window, cx);
            return;
        }
        let OpenRequest { path, then, claim, reply, typeahead, at, .. } = request;
        let line = line_of(at);
        let mc_vfs::DocPlace::Path(path) = path else { return };
        match opened {
            // Файла нема: показувати нічого (F4 на ньому — новий файл).
            Ok((_, viewed)) if viewed.probe.missing => self.view_open_error(&path, mc_vfs::VfsError::NotFound, cx),
            Ok((file, viewed)) => {
                // Файл має буфер у таборі: перший кадр — над знімком, а вигляд
                // над реплікою стає на місце на дію людини (FO-8.3).
                let then = if viewed.buffered { Some(view_replica_then(then)) } else { then };
                // Рядок із запиту — після показу, переходом вікна.
                let then = match line {
                    Some(line) => Some(view_line_then(then, line)),
                    None => then,
                };
                // Знімок буфера — зі сторінкою документа, файл з диска — зі
                // знаходженням наново (FO-2.3, PT-6.24).
                let page = self.fallback_codepage();
                let entry = claim.as_ref().and_then(EntryClaim::key).map(mc_session::document::EntryKey::viewer);
                let text = WinText::viewed(file.clone(), &path, &viewed, &page).of_entry(entry, &path, &page);
                let pos = if line.is_some() { None } else { viewed.pos };
                let after = After { then, claim, reply, pos, typeahead, line, placed: false };
                self.open_view_probed(path, raw, file, text, viewed.probe, after, window, cx);
            }
            // `mcview_load`: не звичайний файл не показується.
            Err(err) => self.view_open_error(&path, err, cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_view_probed(&mut self, path: VfsPath, raw: bool, file: ViewFile, text: WinText, probe: mc_session::Probe, mut after: After, window: &mut Window, cx: &mut Context<Self>) {
        if !raw && is_markdown(&name_of(&path)) && !probe.whole {
            // Тема — з файла: змінений файл теми видно з наступного F3.
            self.reload_markdown_theme(cx);
            // Рядок із запиту, а без нього — де файл покинули (`filepos`:
            // зміщення верху; нема — рядок каретки).
            let at = match (after.line, &after.pos) {
                (Some(line), _) => DocAt::Line(line),
                (None, Some(pos)) if pos.offset > 0 => DocAt::Offset(pos.offset),
                (None, Some(pos)) => DocAt::Line((pos.line - 1).max(0) as u64),
                (None, None) => DocAt::Line(0),
            };
            after.placed = true;
            let place = push_place(&path, after);
            self.open_markdown(path, text, probe, at, place, window, cx);
            return;
        }
        // Буфер у таборі — вище за дію View з `mc.ext.ini` і картинку (FO-5.1):
        // показ над знімком буфера, а не з диска (R-226).
        if !raw && !text.buffered() {
            if let Some(format) = image_format(&name_of(&path))
                && probe.size <= IMAGE_MAX
                && !probe.whole
            {
                let place = push_place(&path, after);
                self.open_image(path, file, probe, format, place, window, cx);
                return;
            }
            // `view_file_at_line`: дія View за типом — вивід команди. Тип
            // файла, якого ще нема, — `file` у фоні, і F3 ще раз.
            let retry_path = path.clone();
            // Відповідь `zmc-cmd` і набір наперед (те саме F3, FO-6.1) їдуть
            // з повтором (PT-7.7), а без повтору лишаються цьому запиту.
            let retry_rides = Rc::new(RefCell::new((after.reply.take(), after.typeahead.take())));
            let rides = retry_rides.clone();
            // Розмір і час — з відповіді Opsbox на відкриття (R-71).
            let facts = mc_ext::ext_ini::FileFacts { is_dir: false, size: probe.size, mtime: probe.mtime };
            let Some(found) = self.ext_action(&path, facts, mc_ext::Action::View, window, cx, move |this, window, cx| {
                // Esc поки `file` визначав тип — повтору нема (OP-2.2).
                if rides.borrow().1.as_ref().is_some_and(TypeaheadHold::cancelled) {
                    return;
                }
                let mut request = OpenRequest::new(retry_path, Open::View);
                (request.reply, request.typeahead) = std::mem::take(&mut *rides.borrow_mut());
                this.open_file(request, window, cx)
            }) else {
                return;
            };
            (after.reply, after.typeahead) = std::mem::take(&mut *retry_rides.borrow_mut());
            if let Some(value) = found {
                // Esc до відповіді скасував і дію `mc.ext.ini` (FO-6.2).
                if !after.typeahead.take().is_none_or(TypeaheadHold::release) {
                    return;
                }
                // `%f` — повний шлях (`exec_get_file_name`): файл із результатів
                // Find, історії чи архіву лежить не в каталозі панелі.
                self.run_ext_value(&path, &path.display(), value, window, cx);
                // Перегляд — дією `mc.ext.ini`: файл показано так, як велить
                // правило (PT-7.7).
                if let Some(reply) = after.reply {
                    reply.shown();
                }
                return;
            }
        }
        // Знімок буфера — текст документа зі своєю сторінкою: вікно з «M» і
        // реплікою, хоч би його перша сторінка була не в UTF-8 (FO-2.3,
        // FO-8.3, B-180).
        let source = match text.page() {
            Some(_) => RawSource::Window,
            None => self.raw_source(&path, &probe, None, after.claim.as_ref().and_then(EntryClaim::key), 0, window, cx),
        };
        // Вікно стає на позицію саме (FO-4.7, F3 бере позицію зміщенням).
        let offset = match source {
            RawSource::Window => {
                after.placed = true;
                after.pos.as_ref().map_or(0, |pos| pos.offset)
            }
            _ => 0,
        };
        let place = push_place(&path, after);
        let _ = file;
        self.open_raw(path, text, probe, source, 0, offset, place, window, cx);
    }

    /// Уміст файла для Markdown чи картинки: перша сторінка, якщо файл у неї
    /// вліз, інакше — потоком з файла, відкритого для перегляду (PT-6.23).
    fn file_bytes(file: &ViewFile, probe: &mc_session::Probe) -> impl std::future::Future<Output = anyhow::Result<(Vec<u8>, Option<std::time::SystemTime>)>> + 'static {
        let mtime = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(probe.mtime.max(0) as u64));
        let head = (probe.head.len() as u64 >= probe.size).then(|| probe.head.clone());
        let read = head.is_none().then(|| file.read(0, 0));
        async move {
            match (head, read) {
                (Some(head), _) => Ok((head, mtime)),
                (None, Some(read)) => Ok((read.await?, mtime)),
                (None, None) => Ok((Vec::new(), mtime)),
            }
        }
    }

    /// `raw_source` з ключем пункту екрана `id`.
    fn raw_source_of(&mut self, id: u64, path: &VfsPath, probe: &mc_session::Probe, top: u32, window: &mut Window, cx: &mut Context<Self>) -> RawSource {
        // Ключ лишається в екрані: на час читання він береться звідти.
        let key = self.file_by_id_mut(id).and_then(|file| file.key.take());
        let source = self.raw_source(path, probe, Some(id), key.as_ref(), top, window, cx);
        if let (Some(key), Some(file)) = (key, self.file_by_id_mut(id)) {
            file.key = Some(key);
        }
        source
    }

    /// Звідки сирий показ бере текст (`open_raw`): ключ пункту потрібен
    /// лише тут, до того як екран його забере. `screen` — екран, з якого
    /// показ просили: його редактор дає сирці.
    #[allow(clippy::too_many_arguments)]
    fn raw_source(&mut self, path: &VfsPath, probe: &mc_session::Probe, screen: Option<u64>, key: Option<&mc_session::document::EntryKey>, top: u32, window: &mut Window, cx: &mut Context<Self>) -> RawSource {
        if !is_text(probe) {
            return RawSource::Text;
        }
        // Файл уже в редакторі цього екрана — сирці з його буфера, з
        // незбереженим. Номер екрана, а не пункту: ключ на час читання
        // вийнято з екрана (codeReview261018 R-05).
        // Лише редактор над реплікою: буфер першого етапу — шматок файла.
        let editor = screen.and_then(|id| self.file_by_id(id)).and_then(FileScreen::doc_body).and_then(|doc| match doc {
            Doc::Editor(editor) => Some(editor),
            Doc::Stage { .. } => None,
        });
        let twin = editor.and_then(|editor| editor.twin(true, window, cx));
        if let Some(mut state) = twin {
            self.make_source(&mut state, self.conf.config().editor.wrap, cx);
            if top > 0 {
                state.show_line_at_top(top, window, cx);
                state.view_search_start = state.line_offset(top, cx);
            }
            return RawSource::Twin(Box::new(state));
        }
        // Текст за будь-якого розміру — вигляд вікна файла (FO-5.1): читає
        // лише потрібне для показу.
        let _ = (key, path);
        RawSource::Window
    }

    /// Сирий показ файла: сирці — документ пункту з рядка `top`, інакше —
    /// простий переглядач зі зміщення `offset`.
    #[allow(clippy::too_many_arguments)]
    fn open_raw(&mut self, path: VfsPath, text: WinText, probe: mc_session::Probe, source: RawSource, top: u32, offset: u64, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let _ = top;
        match source {
            RawSource::Text => {
                let Some(file) = text.view_file().cloned() else { return };
                let _ = self.place_text_view(path, file, probe, offset, place, window, cx);
            }
            RawSource::Twin(state) => {
                place(self, FileView::Whole(state), None, window, cx);
            }
            RawSource::Window => self.open_window(path, text, probe, offset, None, place, None, window, cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_text_view(&mut self, path: VfsPath, file: ViewFile, probe: mc_session::Probe, offset: u64, place: Place, window: &mut Window, cx: &mut Context<Self>) -> Option<u64> {
        let mut viewer = mc_viewer::Viewer::new(name_of(&path), probe.size, probe.head, probe.whole);
        let highlight = self.text_view_highlight(&mut viewer);
        let id = place(self, FileView::text(viewer), Some(file), window, cx)?;
        if let Some((path, first_line)) = highlight {
            self.highlight_text_view(path, first_line, cx);
        }
        if offset > 0 {
            self.viewer_step(move |viewer| viewer.goto_offset(offset), cx);
        }
        self.viewer_fetch(cx);
        Some(id)
    }

    /// Відрендерений Markdown з місця `at` згори (MR-7.2): екран стає, коли
    /// частини документа навколо нього прийшли, розібрані й розкладені.
    #[allow(clippy::too_many_arguments)]
    fn open_markdown(&mut self, path: VfsPath, mut text: WinText, probe: mc_session::Probe, at: DocAt, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let asker = self.win_asker(cx);
        let asked = text.markdown(&asker, at.clone(), AROUND, AROUND, 0, false);
        cx.spawn_in(window, async move |this, cx| {
            let (answer, refound) = asked.await;
            if let Some((file, _)) = refound {
                text.refound(file);
            }
            match answer {
                Ok(Answer::Parts(parts)) => {
                    let Ok((view, ready)) = this.update_in(cx, |this, window, cx| this.new_markdown(path, text, parts, window, cx)) else { return };
                    ready.await;
                    this.update_in(cx, |this, window, cx| {
                        place(this, FileView::Markdown(view), None, window, cx);
                    })
                    .ok();
                }
                // Не UTF-8 чи рядок на мегабайти: файл — простим переглядачем,
                // буфер — виглядом вікна, як Sht-F3 (MR-7.2).
                Ok(Answer::Plain | Answer::NoSuchPlace) => {
                    let offset = match at {
                        DocAt::Offset(offset) => offset,
                        DocAt::Line(line) if line > 0 => text.line_offset(&asker, line + 1).await.0.unwrap_or(0),
                        _ => 0,
                    };
                    this.update_in(cx, |this, window, cx| {
                        if text.buffered() {
                            this.open_window(path, text, probe, offset, None, place, None, window, cx);
                        } else if let Some(file) = text.view_file().cloned() {
                            this.place_text_view(path, file, probe, offset, place, window, cx);
                        }
                    })
                    .ok();
                }
                Err(err) => {
                    this.update(cx, |this, cx| this.view_open_error(&path, err, cx)).ok();
                }
            }
        })
        .detach();
    }

    /// Екран документа з перших частин і чекання кольорів коду, що на ньому
    /// (MR-5.6).
    fn new_markdown(&mut self, path: VfsPath, text: WinText, parts: mc_markdown::Parts, window: &mut Window, cx: &mut Context<Self>) -> (gpui::Entity<MarkdownView>, impl Future<Output = ()> + use<>) {
        let (shell, look, body) = (cx.entity().downgrade(), Rc::new(self.markdown_look()), self.markdown_body(window));
        let view = cx.new(|cx| MarkdownView::new(shell, path, text, parts, look, body, window, cx));
        let ready = view.update(cx, |view, cx| view.ready(cx));
        (view, ready)
    }

    /// View (F3) у редакторі Markdown (MR-7.3): текст — знімок буфера з
    /// пункту екрана, тож із незбереженим. Вигляд, що чекав F3, лишається тим
    /// самим, коли текст не змінився.
    #[allow(clippy::too_many_arguments)]
    fn markdown_from_editor(&mut self, id: u64, path: VfsPath, entry: mc_session::document::EntryView, found: Found<ViewFile, mc_session::document::Viewed>, top: u32, window: &mut Window, cx: &mut Context<Self>) {
        let kept = self.file_by_id(id).and_then(FileScreen::view).and_then(FileView::markdown).cloned();
        let known = kept.as_ref().map_or(0, |view| view.read(cx).version());
        let (asker, fallback) = (self.win_asker(cx), self.fallback_codepage());
        let target = self.active_screen_target();
        let work = move |_| async move {
            let Found { object, reply } = found;
            let viewed = reply.await?;
            let mut text = WinText::viewed(object, &path, &viewed, &fallback).of_entry(Some(entry), &path, &fallback);
            let (answer, refound) = text.markdown(&asker, DocAt::Line(top.into()), AROUND, AROUND, known, false).await;
            if let Some((file, _)) = refound {
                text.refound(file);
            }
            Ok::<_, mc_vfs::VfsError>((answer?, text, path))
        };
        self.call_result_in(target.clone(), crate::call::Call::action().wait(), work, move |this, opened, window, cx| {
            let editing = this.still(&target) && this.file_by_id(id).is_some_and(|file| file.mode() == FileMode::Edit);
            let Some((answer, text, path)) = opened.or_report(this, cx).filter(|_| editing) else { return };
            let Answer::Parts(parts) = answer else {
                // Не UTF-8 — сирці з буфера.
                this.view_twin(id, top, window, cx);
                return;
            };
            if let Some(view) = kept {
                view.update(cx, |view, cx| view.rejoin(path, text, parts, window, cx));
                if let Some(file) = this.file_by_id_mut(id) {
                    file.view_kept();
                }
                this.note_entry_how(id, EntryHow::View, cx);
                this.focus_active(window, cx);
                this.editor_observed(cx);
                cx.notify();
                return;
            }
            let (view, ready) = this.new_markdown(path, text, parts, window, cx);
            cx.spawn_in(window, async move |this, cx| {
                ready.await;
                this.update_in(cx, |this, window, cx| {
                    if this.file_by_id(id).is_some_and(|file| file.mode() == FileMode::Edit) {
                        this.show_view(id, FileView::Markdown(view), window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }, window, cx);
    }

    /// Картинка — байтами з Opsbox (P-6.2).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_image(&mut self, _path: VfsPath, file: ViewFile, probe: mc_session::Probe, format: gpui::ImageFormat, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let bytes = Self::file_bytes(&file, &probe);
        cx.spawn_in(window, async move |this, cx| {
            let bytes = bytes.await;
            this.update_in(cx, |this, window, cx| match bytes {
                Ok((bytes, _)) => {
                    let image = Arc::new(gpui::Image::from_bytes(format, bytes));
                    place(this, FileView::Image(image), None, window, cx);
                }
                Err(err) => this.view_error(err, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Вивід команди чи файл у `mc_viewer` — екран файла в перегляді; файл
    /// екрана — `path` (B-123): вигляд файла з сервера чи архіву лежить під
    /// своєю адресою, а не під іменем; дані без файла — без імені.
    fn push_text_view_at(&mut self, path: mc_vfs::DocPlace, mut viewer: mc_viewer::Viewer, file: Option<ViewFile>, filter: Option<mc_session::launch::FilterMirror>, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let highlight = self.text_view_highlight(&mut viewer);
        let view = with_source(self, FileView::text(viewer), file);
        let mut screen = FileScreen::viewing(&path, view);
        screen.filter = filter;
        let id = self.push_file(screen, None, window, cx);
        if let Some((path, first_line)) = highlight {
            self.highlight_text_view(path, first_line, cx);
        }
        self.viewer_fetch(cx);
        id
    }

    /// Тема чи Ctl-s змінились: підсвітка відкритих простих переглядачів —
    /// наново, з новою темою, чи геть, коли її вимкнено (I-19.6c, R-225).
    pub(crate) fn rehighlight_text_views(&mut self, cx: &mut Context<Self>) {
        let mut wanted = Vec::new();
        let mut screens: Vec<&mut Screen> = self.all_screens_mut().collect();
        for screen in screens.iter_mut() {
            if let Screen::File(file) = screen
                && let Some(viewer) = file.view_mut().and_then(FileView::viewer_mut)
            {
                viewer.set_highlighter(None);
                if viewer.command.is_none() && !viewer.binary {
                    let head = viewer.read_at(0, 256);
                    wanted.push((viewer.path.clone(), String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_string()));
                }
            }
        }
        for (path, first_line) in wanted {
            self.highlight_text_view(path, first_line, cx);
        }
        cx.notify();
    }

    /// Чи фарбувати текст у простому переглядачі: шлях і перший рядок для
    /// вибору мови. Вивід команди й двійковий файл — ні.
    pub(super) fn text_view_highlight(&self, viewer: &mut mc_viewer::Viewer) -> Option<(PathBuf, String)> {
        if viewer.command.is_some() || viewer.binary {
            return None;
        }
        let head = viewer.read_at(0, 256);
        let first_line = String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_string();
        Some((viewer.path.clone(), first_line))
    }

    /// Підсвітка синтаксису в простому переглядачі (B-021): текст, що
    /// показується ним (не UTF-8, поламаний далі першої сторінки, вивід,
    /// SPEC FO-5.3), фарбується вікном навколо видимого — tree-sitter
    /// розбирає лише його, файл цілком не читається.
    pub(super) fn highlight_text_view(&mut self, path: PathBuf, first_line: String, cx: &mut Context<Self>) {
        // Ctl-s редактора вимкнув підсвітку — і тут без кольорів.
        if !self.conf.config().editor.syntax_highlighting {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Some(language) = mc_editor::language_for(&path, &first_line, cx).await else {
                return;
            };
            this.update(cx, |this, cx| {
                use theme::ActiveTheme as _;
                let syntax = cx.theme().syntax().clone();
                let highlighter: mc_viewer::Highlighter = Box::new(move |text: &str| {
                    let rope = language::Rope::from(text);
                    language
                        .highlight_text(&rope, 0..text.len())
                        .into_iter()
                        .filter_map(|(range, id)| {
                            let color = syntax.get(id)?.color?;
                            Some((range, u32::from(gpui::Rgba::from(color))))
                        })
                        .collect()
                });
                for screen in this.all_screens_mut() {
                    if let Screen::File(file) = screen
                        && let Some(viewer) = file.view_mut().and_then(FileView::viewer_mut)
                        && viewer.path == path
                        && viewer.highlighter.is_none()
                    {
                        viewer.highlighter = Some(highlighter);
                        break;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn view_error(&mut self, err: impl std::fmt::Display, cx: &mut Context<Self>) {
        self.modals.message("View", format!("{err}"));
        cx.notify();
    }

    /// Редактор read-only як вигляд сирців: перенос по словах (DR-061),
    /// рядок стану — наш, тож кожна зміна редактора перемальовує й нас.
    pub(super) fn make_source(&self, state: &mut mc_editor::McEditor, wrap: bool, cx: &mut Context<Self>) {
        state.set_read_only(cx);
        state.set_reader_wrap(cx);
        state.set_wrap(wrap, cx);
        state.view_wrap = wrap;
        cx.observe(&state.editor, |this, _, cx| this.editor_observed(cx)).detach();
    }

    /// Новий екран файла згори; перегляд — з позиції `pos`, де файл
    /// покинули (`load_file_position`, PT-5.11).
    pub(super) fn push_file(&mut self, file: FileScreen, pos: Option<mc_textfile::FilePos>, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let viewing = file.mode() == FileMode::View;
        let mut file = file;
        if let Some(pos) = &pos {
            file.saved_bookmarks = pos.bookmarks.clone();
        }
        let id = self.push_screen(Screen::File(Box::new(file)));
        if viewing && let Some(pos) = pos {
            self.apply_view_position(pos, window, cx);
        }
        self.focus_active(window, cx);
        self.editor_observed(cx);
        id
    }

    /// View (F3) у редакторі: той самий файл — у перегляд, з того самого
    /// рядка; видно й незбережене. Markdown — відрендерений.
    ///
    /// `line` — рядок (з нуля) із запиту на відкриття: згори стає він, а не
    /// верх редактора.
    fn switch_to_view(&mut self, line: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = self.conf.config().editor.wrap;
        let id = self.active_screen();
        let Some(file) = self.file() else {
            return;
        };
        if file.mode() == FileMode::View {
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let Some(editor) = file.editor() else {
            return;
        };
        // Позиція показу — файловий рядок згори (екранні рядки в режимах
        // різні, файлові — ні).
        let top = line.map_or_else(|| editor.top_line(window, cx), |line| line.min(u64::from(u32::MAX)) as u32);
        let name = crate::views::name_of_place(&file.path);
        let buffer = editor.buffer_entity(cx);
        // Вигляд, що чекав F3 (SB-2.3): двійник над тим самим буфером лише
        // прокручується (FO-8.2); вигляд вікна, для якого готується повний
        // вигляд, — той самий, поки буфер не змінився (FO-8.2); вигляд вікна
        // першого етапу росте з ним (FO-8.4). Решта будується наново.
        enum Kept {
            Scroll,
            Show,
            Rebuild,
        }
        let kept = match file.view() {
            Some(FileView::Whole(twin)) if buffer.is_some() && twin.buffer_entity(cx) == buffer => Kept::Scroll,
            Some(FileView::StageWindow(_)) => Kept::Show,
            Some(FileView::Window { coming: Some(coming), .. }) => {
                let outdated = coming.version.as_ref().is_some_and(|version| buffer.as_ref().is_some_and(|buffer| buffer.read(cx).version() != *version));
                if outdated { Kept::Rebuild } else { Kept::Show }
            }
            _ => Kept::Rebuild,
        };
        match kept {
            Kept::Scroll | Kept::Show => {
                if let Some(file) = self.file_mut() {
                    if let (Kept::Scroll, Some(twin)) = (&kept, file.view_mut().and_then(FileView::source_mut)) {
                        twin.show_line_at_top(top, window, cx);
                        twin.view_search_start = twin.line_offset(top, cx);
                    }
                    file.view_kept();
                }
                self.note_entry_how(id, EntryHow::View, cx);
                self.focus_active(window, cx);
                self.editor_observed(cx);
                return;
            }
            Kept::Rebuild => {}
        }
        // Markdown — відрендерений, зі знімка буфера в Opsbox: уже в першому
        // етапі F4, крім правок у черзі, яких там ще нема.
        if is_markdown(&name)
            && !file.stage_edits()
            && let (Some(path), Some(entry)) = (file.named().cloned(), file.entry_key().map(mc_session::document::EntryKey::viewer))
            && let Some(found) = entry.view()
        {
            self.markdown_from_editor(id, path, entry, found, top, window, cx);
            return;
        }
        let windowed = matches!(file.doc_body(), Some(Doc::Stage { .. }));
        // Великий буфер: двійник переносить увесь файл, тож перший кадр — вікно
        // з тексту репліки, а двійник стає на його місце на дію людини (FO-8.2).
        let big = buffer.as_ref().is_some_and(|buffer| buffer.read(cx).len() > (512 << 10));
        if big && !windowed {
            self.view_from_replica(top, wrap, window, cx);
            return;
        }
        self.view_twin(id, top, window, cx);
    }

    /// Сирці з буфера редактора екрана `id` — двійником над ним (FO-8.2),
    /// з рядком `top` згори.
    fn view_twin(&mut self, id: u64, top: u32, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = self.conf.config().editor.wrap;
        let Some(file) = self.file_by_id(id) else { return };
        let Some(editor) = file.editor() else { return };
        let windowed = matches!(file.doc_body(), Some(Doc::Stage { .. }));
        let Some(mut twin) = editor.twin(true, window, cx) else { return };
        // Над вікном першого етапу F4 — вигляд вікна, що росте разом із ним
        // (FO-8.4).
        if windowed {
            self.make_window_view(&mut twin, wrap, cx);
        } else {
            self.make_source(&mut twin, wrap, cx);
        }
        // Двійник — на екран лише перенесеним (FO-9.2): доти лишається
        // редактор.
        twin.prepare(window.viewport_size().width, self.file_rows(window), window, cx);
        let wait = twin.wrap_done(cx);
        cx.spawn_in(window, async move |this, cx| {
            wait.await;
            this.update_in(cx, |this, window, cx| {
                // Людина тим часом пішла з редактора чи перший етап став
                // реплікою — двійник не потрібен.
                let same = this.file_by_id(id).is_some_and(|file| file.mode() == FileMode::Edit && matches!(file.doc_body(), Some(Doc::Stage { .. })) == windowed);
                if !same {
                    return;
                }
                twin.show_line_at_top(top, window, cx);
                // Пошук — від першого видимого рядка (`mcview_load`).
                twin.view_search_start = twin.line_offset(top, cx);
                let view = if windowed { FileView::StageWindow(Box::new(twin)) } else { FileView::Whole(Box::new(twin)) };
                this.show_view(id, view, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Вигляд `view` — на екран файла `id` у режимі перегляду.
    fn show_view(&mut self, id: u64, view: FileView, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = self.file_by_id_mut(id) {
            file.show_view(view);
        }
        self.note_entry_how(id, EntryHow::View, cx);
        self.focus_active(window, cx);
        self.editor_observed(cx);
        cx.notify();
    }

    /// ViewRaw (Sht-F3) у перегляді: відрендерене (Markdown, картинка) ↔
    /// сирий файл, з того самого файлового рядка згори. Сирий — як Sht-F3 з
    /// панелі: сирці в редакторі read-only або простий переглядач.
    pub(crate) fn toggle_raw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file() else {
            return;
        };
        let Some(path) = file.named().cloned() else {
            return;
        };
        let formatted = is_markdown(&name_of(&path)) || is_image(&name_of(&path));
        match file.shown_view() {
            // Відрендерене — у сирий.
            Some(FileView::Markdown(_)) | Some(FileView::Image(_)) => {
                let (top, offset) = match file.shown_view() {
                    Some(FileView::Markdown(view)) => {
                        let view = view.read(cx);
                        (view.top_line(), view.top_offset())
                    }
                    _ => (0, 0),
                };
                let open_path = path.clone();
                // Файл пункту екрана, а не диск за шляхом: файл з буфером у
                // таборі показується з буфера (FO-2.7, R-86).
                let viewed = file.entry_key().and_then(mc_session::document::EntryKey::view);
                let target = self.active_screen_target();
                self.call_result_in(target.clone(), crate::call::Call::action().wait(),
                    move |host| open_entry_viewed(viewed, host, open_path),
                    move |this, opened, window, cx| {
                        let Some((file, viewed)) = opened.or(|err| {
                            this.view_open_error(&path, err, cx);
                            crate::call::Handled::Shown
                        }) else {
                            return;
                        };
                        // Пункт — той самий: вигляд лягає на свій екран.
                        let id = this.active_screen();
                        let text = WinText::viewed(file, &path, &viewed, &this.fallback_codepage());
                        let probe = viewed.probe;
                        let source = match text.page() {
                            Some(_) => RawSource::Window,
                            None => this.raw_source_of(id, &path, &probe, top, window, cx),
                        };
                        this.open_raw(path, text, probe, source, top, offset, set_place(target), window, cx);
                    },
                    window,
                    cx,
                );
            }
            // Сирий файл, що має відрендерений вигляд, — назад.
            Some(FileView::Window { .. } | FileView::StageWindow(_) | FileView::Whole(_) | FileView::Text { .. }) if formatted => {
                // Верх — рядком буфера або зміщенням у файлі: вигляд вікна
                // починається не з початку файла (FO-3.5), а простий переглядач
                // рядків не лічить (PT-6.24, R-75).
                let target = self.active_screen_target();
                let at = match (file.window_editor(), file.win(), file.shown_view()) {
                    (Some(state), Some(win), _) => DocAt::Offset(win.offset_of(state.top_line(window, cx), 0)),
                    (_, _, Some(FileView::Whole(state))) => DocAt::Line(state.top_line(window, cx).into()),
                    (_, _, Some(FileView::Text { viewer, .. })) => DocAt::Offset(viewer.top),
                    _ => DocAt::Line(0),
                };
                // Файл пункту екрана: файл з буфером у таборі — зі знімка
                // буфера (FO-2.7, R-86).
                let viewed = file.entry_key().and_then(mc_session::document::EntryKey::view);
                let place = path.clone();
                self.call_result_in(target.clone(), crate::call::Call::action().wait(), move |host| open_entry_viewed(viewed, host, place), move |this, opened, window, cx| {
                    let Some((file, viewed)) = opened.or(|err| {
                        this.view_open_error(&path, err, cx);
                        crate::call::Handled::Shown
                    }) else {
                        return;
                    };
                    // Ті самі межі, що й у F3 (R-222): понад них Sht-F3 нічого
                    // не робить — файл лишається сирим.
                    if viewed.probe.whole {
                        return;
                    }
                    match image_format(&name_of(&path)) {
                        Some(_) if viewed.probe.size > IMAGE_MAX => {}
                        Some(format) => this.open_image(path, file, viewed.probe, format, set_place(target), window, cx),
                        None => {
                            let page = this.fallback_codepage();
                            let entry = this.file().and_then(FileScreen::entry_key).map(mc_session::document::EntryKey::viewer);
                            let text = WinText::viewed(file, &path, &viewed, &page).of_entry(entry, &path, &page);
                            this.open_markdown(path, text, viewed.probe, at, set_place(target), window, cx);
                        }
                    }
                }, window, cx);
            }
            _ => {}
        }
    }

    /// Новий вигляд екрана файла в перегляді.
    fn set_view(&mut self, view: FileView, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = self.file_mut() {
            file.show_view(view);
        }
        self.focus_active(window, cx);
        self.editor_observed(cx);
        cx.notify();
    }

    /// `load_file_position` для перегляду: верхній рядок — з запису `filepos`
    /// (зміщення; нема — рядок каретки).
    fn apply_view_position(&mut self, pos: mc_textfile::FilePos, window: &mut Window, cx: &mut Context<Self>) {
        if pos.offset == 0 && pos.line <= 1 {
            return;
        }
        let line_of = |text: &str| -> u32 {
            if pos.offset > 0 {
                let at = (pos.offset as usize).min(text.len());
                text.as_bytes()[..at].iter().filter(|b| **b == b'\n').count() as u32
            } else {
                (pos.line - 1).max(0) as u32
            }
        };
        match self.active_view_mut() {
            Some(FileView::Text { .. }) => {
                let offset = pos.offset;
                self.viewer_step(
                    move |viewer| {
                        let at = viewer.line_start_of(offset);
                        viewer.goto_offset(at);
                    },
                    cx,
                );
            }
            Some(FileView::Window { editor: state, .. } | FileView::StageWindow(state) | FileView::Whole(state)) => {
                // Зміщення у файлі — у байт буфера (FO-3.5).
                let line = if pos.offset > 0 { state.line_of_offset(state.buffer_offset_of(pos.offset, cx), cx) } else { line_of(&state.text(cx)) };
                state.show_line_at_top(line, window, cx);
                state.view_search_start = state.line_offset(line, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Простий переглядач (Runs, `%view`, View file) чи
    /// вивід, уже прочитаний (`zmc-cmd ViewData`, Filtered view): розмір і
    /// першу сторінку файла дає Opsbox, режими — до показу.
    pub(super) fn open_text(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let OpenRequest { path, how, then, reply, .. } = request;
        let setup = match how {
            Open::Output(viewer, output) => {
                let (file, filter) = output.map(|output| (output.file, output.mirror)).unzip();
                let id = self.push_text_view_at(path, *viewer, file, filter, window, cx);
                self.opened(id, then, reply, window, cx);
                return;
            }
            Open::Text(setup) => setup,
            _ => return,
        };
        let mc_vfs::DocPlace::Path(path) = path else { return };
        let open_path = path.clone();
        self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
            move |host| open_file(host, open_path),
            move |this, opened, window, cx| {
                let Some((file, probe)) = opened.or(|err| {
                    this.view_open_error(&path, err, cx);
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                let mut viewer = mc_viewer::Viewer::new(crate::views::name_of(&path), probe.size, probe.head, probe.whole);
                setup(&mut viewer);
                let id = this.push_text_view_at(mc_vfs::DocPlace::Path(path), viewer, Some(file), None, window, cx);
                this.viewer_fetch(cx);
                this.opened(id, then, reply, window, cx);
            },
            window,
            cx,
        );
    }
}

/// Файл пункту для перегляду з відповіддю `Entry.view` (знімок буфера, його
/// сторінка); без пункту — файл з диска за шляхом.
pub(super) async fn open_entry_viewed(viewed: Option<Found<ViewFile, mc_session::document::Viewed>>, host: mc_session::Session, path: VfsPath) -> mc_vfs::VfsResult<(ViewFile, mc_session::document::Viewed)> {
    match viewed {
        Some(Found { object, reply }) => reply.await.map(|viewed| (object, viewed)),
        None => open_file(host, path).await.map(|(file, probe)| (file, mc_session::document::Viewed { probe, pos: None, buffered: false, modified: false, codepage: String::new() })),
    }
}

/// Файл для перегляду (PT-6.23): відкритий файл і його розмір з першою
/// сторінкою.
async fn open_file(host: mc_session::Session, path: VfsPath) -> mc_vfs::VfsResult<(ViewFile, mc_session::Probe)> {
    let Found { object, reply } = host.viewer().open(&path);
    reply.await.map(|probe| (object, probe))
}

/// Рядок (з нуля), на який запит просить стати.
fn line_of(at: Option<At>) -> Option<u64> {
    match at {
        Some(At::Caret(place)) => Some(place.line),
        Some(At::Top(Top::Line(line))) => Some(u64::from(line)),
        _ => None,
    }
}

/// Продовження показу: вигляд стає на рядок `line` (з нуля).
fn view_line_then(then: Option<Then>, line: u64) -> Then {
    Box::new(move |this, id, window, cx| {
        // Вікно файла стає в екран після `place`, тобто після цього виклику.
        cx.defer_in(window, move |this, window, cx| {
            // З редактора вигляд стає на рядок сам (`switch_to_view`): екран
            // тут ще в редакторі.
            if this.active_screen() == id && this.is_viewing() {
                this.viewer_goto(crate::goto::Goto::Line(line + 1), window, cx);
            }
        });
        if let Some(then) = then {
            then(this, id, window, cx);
        }
    })
}

/// Продовження показу файла з буфером у таборі (FO-8.3): репліка — за
/// першим кадром, далі — продовження запиту.
fn view_replica_then(then: Option<Then>) -> Then {
    Box::new(move |this, id, window, cx| {
        // Вікно файла стає в екран після `place`, тобто після цього виклику.
        cx.defer_in(window, move |this, window, cx| {
            this.view_replica(id, window, cx);
        });
        if let Some(then) = then {
            then(this, id, window, cx);
        }
    })
}
