//! Редактор у Pult як репліка документа Opsbox (P-6.3): основна копія
//! буфера — там. Свої правки буфер Zed віддає подіями `Operation` — вони
//! йдуть у документ; правки інших реплік приходять подіями документа й
//! застосовуються до буфера. Запис і чернетки робить Opsbox.

use futures::StreamExt as _;
use mc_session::document::{DocMirror, Event, LineBreaks, Opened, ReplicaState};

use super::*;
use crate::views::{FileScreen, FileView};

/// Репліка документа Opsbox, якою володіє екран (bigjob entities EN-9.4):
/// застосовує стан і знімок. Підключення на новому з'єднанні й досилання
/// невідісланого веде саме дзеркало (SPEC transitions TS-13.1); екран дає
/// йому постачальника — свій буфер. Пункт закриває ключ екрана (`EntryKey`), `Drop`
/// лише від'єднує.
pub(crate) struct DocLink {
    /// Номер зв'язку: події документа шукають за ним свій екран.
    pub id: u64,
    pub mirror: DocMirror,
    /// Місце дає запис (SPEC §45.4): F2 на ньому одразу веде в Save As.
    pub writable: bool,
    /// Буфер стоїть ще в інших пунктах списків сесій (bigjob screen-cache
    /// EK-3.4): закриття екрана не питає про незбережене — буфер лишається
    /// тим пунктам.
    pub shared: bool,
    /// Нечитна зміна на диску, про яку вже сказано (EN-9.2): повідомлення —
    /// лише на переході до неї чи на зміні причини.
    unreadable: Option<String>,
    /// Збережена версія, яку вже застосовано.
    saved: Option<clock::Global>,
    /// «Не звіряти час зміни» наступним записом (`Save anyway?` → Yes, файл
    /// щойно записало злиття): стан документа, а не редактора, що його
    /// показує, — запис іде з будь-якого тіла екрана (screen-state SS-2.1,
    /// R-10).
    pub skip_mtime_check: bool,
    _edits: gpui::Subscription,
    _events: gpui::Task<()>,
}

/// Постачальник дзеркала (TS-13.1): буфер екрана документа `link`. Кличе
/// його дзеркало з майбутнього, не з `update` вікна.
struct BufferSource {
    shell: gpui::WeakEntity<McShell>,
    cx: gpui::AsyncApp,
    link: u64,
}

impl BufferSource {
    fn with_buffer<R>(&self, read: impl FnOnce(&text::Buffer) -> R) -> Option<R> {
        let mut cx = self.cx.clone();
        self.shell
            .update(&mut cx, |shell, cx| {
                let file = shell.file_by_doc_mut(self.link)?;
                let buffer = file.zed_editors_mut().next().and_then(|editor| editor.buffer_entity(cx))?;
                Some(read(buffer.read(cx)))
            })
            .ok()
            .flatten()
    }
}

impl mc_session::document::DocSource for BufferSource {
    fn version(&self) -> Option<clock::Global> {
        self.with_buffer(|buffer| buffer.version())
    }

    fn unsent(&self, seen: &clock::Global) -> Vec<text::Operation> {
        self.with_buffer(|buffer| {
            buffer
                .operations()
                .values()
                .filter(|op| {
                    let timestamp = match op {
                        text::Operation::Edit(edit) => edit.timestamp,
                        text::Operation::Undo(undo) => undo.timestamp,
                    };
                    !seen.observed(timestamp)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
    }
}

impl DocLink {
    /// Місце документа на хості Opsbox.
    pub(crate) fn path(&self) -> mc_vfs::DocPlace {
        self.mirror.path()
    }
}

/// Готовий до показу редактор документа.
/// Документ Opsbox без буфера: дзеркало, відкриття й події — для
/// `link_document`, коли редактор стане на екран (SPEC instant-open FO-7.3).
pub(crate) struct DocParts {
    pub mirror: DocMirror,
    pub opened: Opened,
    pub events: futures::channel::mpsc::UnboundedReceiver<Event>,
}

pub(crate) struct LoadedDoc {
    pub loaded: mc_editor::Loaded,
    pub mirror: DocMirror,
    pub opened: Opened,
    pub events: futures::channel::mpsc::UnboundedReceiver<Event>,
}

impl McShell {
    /// Відкриває буфер пункту ключа `key` списку сесії в Opsbox і збирає з
    /// нього буфер редактора (bigjob screen-cache EK-2.2); `file` — ім'я для
    /// редактора. `fallback` — сторінка для файла не в UTF-8 ("" — такий файл
    /// не відкривається); `size_limit` — поріг «File is too large» (0 — без
    /// межі, PT-5.9).
    pub(crate) fn load_document(
        &self,
        file: &mc_vfs::DocPlace,
        key: Option<&mc_session::document::EntryKey>,
        fallback: &str,
        size_limit: u64,
        cx: &mut Context<Self>,
    ) -> gpui::Task<anyhow::Result<LoadedDoc>> {
        let (Some(host), Some(key)) = (self.quiet(), key) else {
            return gpui::Task::ready(Err(anyhow::anyhow!(self.link.absent_text())));
        };
        let open = host.open_document(key, fallback, size_limit);
        Self::load_opened(file, open, cx)
    }

    /// Те саме, але без очікування повного розбору: репліка, що стає на місце
    /// вікна (SPEC instant-open FO-7.3, FO-8.3); кольори до розбору — шматком
    /// (FO-7.5).
    pub(crate) fn load_document_unparsed(
        &self,
        file: &mc_vfs::DocPlace,
        key: Option<&mc_session::document::EntryKey>,
        fallback: &str,
        size_limit: u64,
        cx: &mut Context<Self>,
    ) -> gpui::Task<anyhow::Result<LoadedDoc>> {
        let (Some(host), Some(key)) = (self.quiet(), key) else {
            return gpui::Task::ready(Err(anyhow::anyhow!(self.link.absent_text())));
        };
        let open = host.open_document(key, fallback, size_limit);
        Self::load_opened_as(file, open, true, cx)
    }

    /// Буфер редактора з відкриття документа `open` (`Entry.open`).
    pub(crate) fn load_opened(
        file: &mc_vfs::DocPlace,
        open: impl std::future::Future<Output = mc_vfs::VfsResult<mc_session::OpenedDocument>> + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Task<anyhow::Result<LoadedDoc>> {
        Self::load_opened_as(file, open, false, cx)
    }

    /// Те саме, але `unparsed` — репліка F4 без очікування повного розбору
    /// (SPEC instant-open FO-7.3).
    pub(crate) fn load_opened_as(
        file: &mc_vfs::DocPlace,
        open: impl std::future::Future<Output = mc_vfs::VfsResult<mc_session::OpenedDocument>> + 'static,
        unparsed: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Task<anyhow::Result<LoadedDoc>> {
        // Ім'я для редактора (мова, рядок стану), не шлях на машину.
        let path = crate::views::name_of_place(file);
        cx.spawn(async move |this, cx| {
            let (mirror, mut opened, events) = open.await?;
            let state = &opened.state;
            let replica = mc_editor::Replica {
                replica: opened.replica,
                buffer_id: opened.buffer_id,
                text: std::mem::take(&mut opened.text),
                ops: std::mem::take(&mut opened.ops),
                line_ending: match state.line_breaks {
                    LineBreaks::Windows => language::LineEnding::Windows,
                    LineBreaks::Unix | LineBreaks::Mac => language::LineEnding::Unix,
                },
                cr_breaks: state.line_breaks == LineBreaks::Mac,
                charset: state.charset.as_deref().and_then(|name| mc_editor::Charset::named(name).ok().flatten()),
                saved: state.saved.clone(),
            };
            let load = this.update(cx, |_, cx| {
                if unparsed {
                    mc_editor::McEditor::load_replica_unparsed(&path, replica, cx)
                } else {
                    mc_editor::McEditor::load_replica(&path, replica, cx)
                }
            })?;
            let loaded = load.await?;
            Ok(LoadedDoc { loaded, mirror, opened, events })
        })
    }

    /// Зв'язує екран файла з документом: правки його буфера — в Opsbox,
    /// події документа — у буфер. Екран — за номером (OP-5.2): файл законно
    /// буває на двох екранах, а файл без імені за шляхом не знайти (B-116).
    pub(crate) fn link_document(
        &mut self,
        screen: u64,
        mirror: DocMirror,
        opened: Opened,
        events: futures::channel::mpsc::UnboundedReceiver<Event>,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.file_by_id(screen) else {
            return;
        };
        let editor = file.editor().or(match file.shown_view() {
            Some(FileView::Whole(state)) => Some(state.as_ref()),
            _ => None,
        });
        if editor.is_none() {
            return;
        }
        let Some(id) = self.bind_document(screen, mirror, opened.state.writable, events, cx) else {
            return;
        };
        // Документ уже відкритий в іншому вікні, і зміну на диску не
        // прочитано: ця репліка отримує старий текст — і причину
        // (codeReview261011 R-07).
        self.document_state(id, opened.state, cx);
    }

    /// Буфер екрана `screen` ↔ репліка: правки буфера — туди, події документа
    /// — сюди. Канал подій слухається один раз: на новому з'єднанні сесія
    /// шле в нього «потрібне підключення» (EN-9.4).
    fn bind_document(
        &mut self,
        screen: u64,
        mirror: DocMirror,
        writable: bool,
        events: futures::channel::mpsc::UnboundedReceiver<Event>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let file = self.file_by_id(screen)?;
        let editor = file.editor().or(match file.shown_view() {
            Some(FileView::Whole(state)) => Some(state.as_ref()),
            _ => None,
        });
        let buffer = editor.and_then(|editor| editor.buffer_entity(cx))?;
        self.next_doc_link += 1;
        let id = self.next_doc_link;
        // Правка йде через дзеркало: ворота зачинено — лишається
        // невідісланою й піде на відкритті (TS-13.1).
        let sender = mirror.clone();
        let edits = cx.subscribe(&buffer, move |_, buffer, event: &language::BufferEvent, cx| {
            if let language::BufferEvent::Operation { operation: language::Operation::Buffer(op), is_local: true } = event {
                // Мітка кроку — верхній запис історії Zed (DJ-2.1): подія
                // доходить після кінця дії, тож групування вже зроблено.
                let step = buffer.read(cx).peek_undo_stack().map_or(0, |entry| entry.transaction_id().value);
                // Запит іде одразу, у порядку правок; відповідь чекати нема чого.
                let sent = sender.edit(std::slice::from_ref(op), step);
                cx.spawn(async move |_, _| sent.await).detach();
            }
        });
        let mut events = events;
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| this.document_event(id, event, cx));
                if alive.is_err() {
                    break;
                }
            }
        });
        mirror.set_source(std::rc::Rc::new(BufferSource { shell: cx.entity().downgrade(), cx: cx.to_async(), link: id }));
        let link = DocLink { id, mirror, writable, shared: false, unreadable: None, saved: None, skip_mtime_check: false, _edits: edits, _events: task };
        // Пункт екрана тримає `open` (SO-4.2): нова репліка того самого
        // пункту стару в Opsbox уже замінила.
        if let Some(file) = self.file_by_id_mut(screen) {
            file.replace_doc(link);
        }
        Some(id)
    }

    /// Ctl-z (`EditUndo`): Undo історії документа активного редактора
    /// (DJ-3.1). Редактор без документа (переглядач різниць тощо) — своя
    /// історія Zed.
    pub(crate) fn edit_undo(&mut self, _: &EditUndo, window: &mut Window, cx: &mut Context<Self>) {
        self.undo_step(false, window, cx);
    }

    /// Ctl-Z (`EditRedo`).
    pub(crate) fn edit_redo(&mut self, _: &EditRedo, window: &mut Window, cx: &mut Context<Self>) {
        self.undo_step(true, window, cx);
    }

    fn undo_step(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let doc = self.file().filter(|file| file.mode() == crate::views::FileMode::Edit).and_then(|file| file.doc());
        let Some(doc) = doc else {
            let action: Box<dyn gpui::Action> = if redo { Box::new(editor::actions::Redo) } else { Box::new(editor::actions::Undo) };
            window.dispatch_action(action, cx);
            return;
        };
        let (id, undo) = (doc.id, doc.mirror.undo(redo));
        cx.spawn_in(window, async move |this, cx| {
            let result = undo.await;
            this.update_in(cx, |this, window, cx| this.undone(id, redo, result, window, cx)).ok();
        })
        .detach();
    }

    /// Відповідь Opsbox на Undo чи Redo (DJ-3.3): правки — у буфер, курсор
    /// цього редактора — на місце; з'єднання нема — повідомлення (DJ-3.5).
    fn undone(&mut self, id: u64, redo: bool, result: mc_vfs::VfsResult<Option<mc_session::document::Undone>>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Err(err) => {
                self.modals.message(if redo { "Redo" } else { "Undo" }, err.to_string());
            }
            Ok(None) => {}
            Ok(Some(undone)) => {
                self.document_ops(id, undone.ops, cx);
                if let Some(file) = self.doc_screen(id)
                    && let Some(editor) = file.editor_mut()
                {
                    editor.goto_offset(undone.cursor, window, cx);
                }
                self.editor_observed(cx);
            }
        }
        cx.notify();
    }

    /// Екран файла документа `id`.
    fn doc_screen(&mut self, id: u64) -> Option<&mut FileScreen> {
        self.file_by_doc_mut(id)
    }

    fn document_event(&mut self, id: u64, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Ops(ops) => self.document_ops(id, ops, cx),
            // Знімок після підключення: правки інших — у буфер; свої, яких
            // основна копія ще не бачила, дзеркало вже дослало (TS-13.1).
            Event::Snapshot { state, ops, .. } => {
                let Some(file) = self.doc_screen(id) else { return };
                let dirty = file.modified(cx);
                self.document_ops(id, ops, cx);
                // Змінений буфер не стає збереженим від знімка.
                if dirty && let Some(file) = self.doc_screen(id) && let Some(doc) = file.doc_mut() {
                    doc.saved = Some(state.saved.clone());
                }
                self.document_state(id, state, cx);
            }
            Event::State(state) => self.document_state(id, state, cx),
            // Репліки на новому з'єднанні нема: буфер лишається без документа.
            Event::Gone => {
                if let Some(file) = self.doc_screen(id) {
                    let _ = file.drop_doc();
                }
            }
        }
        cx.notify();
    }

    fn document_ops(&mut self, id: u64, ops: Vec<text::Operation>, cx: &mut Context<Self>) {
        let Some(file) = self.doc_screen(id) else { return };
        if ops.is_empty() {
            return;
        }
        let buffer = file.zed_editors_mut().next().and_then(|editor| editor.buffer_entity(cx));
        if let Some(buffer) = buffer {
            buffer.update(cx, |buffer, cx| buffer.apply_ops(ops.into_iter().map(language::Operation::Buffer), cx));
        }
    }

    /// Стан репліки (EN-9.1): місце (Save As, що завершився під час обриву,
    /// OP-3.7), запис (OP-3.4), формат (archReview261011 §9.6), збережена
    /// версія й нечитна зміна на диску — одним шляхом для відкриття, знімка
    /// й події.
    fn document_state(&mut self, id: u64, state: ReplicaState, cx: &mut Context<Self>) {
        let Some(file) = self.doc_screen(id) else { return };
        if file.key() != state.path
            && let mc_vfs::DocPlace::Path(path) = &state.path
        {
            file.set_key(path.clone());
        }
        let Some(doc) = file.doc_mut() else { return };
        doc.writable = state.writable;
        doc.shared = state.shared;
        let saved_changed = doc.saved.as_ref() != Some(&state.saved);
        doc.saved = Some(state.saved.clone());
        let told = std::mem::replace(&mut doc.unreadable, state.unreadable.clone());
        if saved_changed {
            for editor in file.zed_editors_mut() {
                editor.mark_saved_at(state.saved.clone());
            }
        }
        self.document_format(id, state.line_breaks, state.charset.clone(), cx);
        if let Some(reason) = &state.unreadable
            && told.as_ref() != Some(reason)
        {
            self.document_unreadable(&state.path, reason);
        }
    }

    /// Формат документа `id` поставила інша репліка: редактор екрана бере
    /// сторінку й переноси, не перекодовуючи тексту.
    fn document_format(&mut self, id: u64, line_breaks: mc_session::document::LineBreaks, charset: Option<String>, cx: &mut Context<Self>) {
        use mc_session::document::LineBreaks;
        let lb = match line_breaks {
            LineBreaks::Unix => 1,
            LineBreaks::Windows => 2,
            LineBreaks::Mac => 3,
        };
        let charset = charset.as_deref().and_then(|name| mc_editor::Charset::named(name).ok().flatten());
        let Some(file) = self.doc_screen(id) else { return };
        if let Some(editor) = file.editor() {
            editor.take_format(charset.clone(), lb, cx);
        }
        if let Some(FileView::Whole(state)) = file.view() {
            state.take_format(charset, lb, cx);
        }
    }

    /// Зміна файла на диску не читається текстом документа: подією, станом
    /// відкриття чи знімком підключення — одне повідомлення (OP-3.2).
    fn document_unreadable(&mut self, path: &mc_vfs::DocPlace, reason: &str) {
        let path = path.path().map(mc_session::document::path_text).unwrap_or_default();
        self.modals.error(format!("The file has been changed on disk\n{path}\n{reason}\nThe buffer is not reloaded"));
    }

    /// Документ активного екрана файла.
    pub(crate) fn active_document(&self) -> Option<&DocLink> {
        self.file().and_then(|file| file.doc())
    }

}

