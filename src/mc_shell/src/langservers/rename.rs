//! Перейменування символу (doc/SPEC-zmc.md §33, LC-5.9, DR-555): місця дає
//! lscode з індексу, який є, людина знімає зайве зі списку, міняє ZMC.
//! Свіжого індексу не вимагаємо: кожне місце звіряється з теперішнім
//! текстом, і без старої назви на ньому нічого не міняється.

use std::collections::{BTreeMap, HashMap, HashSet};

use mc_editor::is_word_char;

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

const TITLE: &str = "Rename";
/// На скільки рядків від місця з індексу шукати назву, коли рядок посунувся.
const NEAR: u32 = 5;

/// Нова назва — одне слово, як його розуміє й пошук слова під курсором.
fn valid_name(name: &str) -> bool {
    name.chars().all(is_word_char) && name.chars().next().is_some_and(|c| !c.is_numeric())
}

/// Чи стоїть у рядку назва `name` цілим словом від байта `column`.
fn name_at(line: &str, column: usize, name: &str) -> bool {
    let (Some(before), Some(after)) = (line.get(..column), line.get(column..).and_then(|rest| rest.strip_prefix(name))) else {
        return false;
    };
    !before.chars().next_back().is_some_and(is_word_char) && !after.chars().next().is_some_and(is_word_char)
}

/// Місце символу в тексті, яким той є зараз.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Occurrence {
    path: PathBuf,
    /// Рядок з індексу, з 0.
    was: u32,
    /// Рядок, де назва стоїть зараз; `None` — поруч її нема.
    row: Option<u32>,
    column: usize,
    line: String,
    on: bool,
}

/// Рядок, де назва стоїть зараз: свій, інакше найближчий вільний у тій самій
/// колонці — рядок, що посунувся, її не міняє.
fn find_row(lines: &[&str], (row, column): (u32, usize), name: &str, taken: &HashSet<(u32, usize)>) -> Option<u32> {
    let near = (1..=NEAR).flat_map(|step| [row.checked_add(step), row.checked_sub(step)]).flatten();
    std::iter::once(row)
        .chain(near)
        .find(|row| !taken.contains(&(*row, column)) && lines.get(*row as usize).is_some_and(|line| name_at(line, column, name)))
}

/// Місця `spots` (без повторів, за шляхом і рядком) у теперішніх текстах.
fn occurrences(spots: &[Spot], texts: &HashMap<PathBuf, String>, name: &str) -> Vec<Occurrence> {
    let mut files: BTreeMap<&Path, std::collections::BTreeSet<(u32, usize)>> = BTreeMap::new();
    for spot in spots {
        files.entry(&spot.path).or_default().insert((spot.row, spot.column));
    }
    let mut found = Vec::new();
    for (path, places) in files {
        let lines: Vec<&str> = texts.get(path).map(|text| text.split('\n').collect()).unwrap_or_default();
        let mut taken = HashSet::new();
        for (was, column) in places {
            let row = find_row(&lines, (was, column), name, &taken);
            if let Some(row) = row {
                taken.insert((row, column));
            }
            let line = lines.get(row.unwrap_or(was) as usize).map(|line| line.trim().to_string()).unwrap_or_default();
            found.push(Occurrence { path: path.to_path_buf(), was, row, column, line, on: row.is_some() });
        }
    }
    found
}

/// Правки тексту: діапазони байтів старої назви на місцях `places`.
fn ranges(text: &str, places: &[(u32, usize)], name: &str) -> Vec<std::ops::Range<usize>> {
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let mut ranges: Vec<_> = places
        .iter()
        .filter_map(|(row, column)| starts.get(*row as usize).map(|start| start + column..start + column + name.len()))
        .collect();
    ranges.sort_by_key(|range| range.start);
    ranges
}

fn replaced(text: &str, ranges: &[std::ops::Range<usize>], new: &str) -> String {
    let mut out = text.to_string();
    // З кінця: заміна не зсуває діапазонів, що перед нею.
    for range in ranges.iter().rev() {
        out.replace_range(range.clone(), new);
    }
    out
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Що перейменувати й тексти, за якими складено список: перед правкою файл
/// має бути тим самим.
struct Plan {
    old: String,
    new: String,
    places: Vec<Occurrence>,
    texts: HashMap<PathBuf, String>,
}

/// Файл плану: текст, який бачила людина, і діапазони старої назви.
struct FileEdit {
    path: PathBuf,
    text: String,
    ranges: Vec<std::ops::Range<usize>>,
}

impl Plan {
    fn files(&mut self) -> Vec<FileEdit> {
        let mut files: BTreeMap<PathBuf, Vec<(u32, usize)>> = BTreeMap::new();
        for place in self.places.iter().filter(|place| place.on) {
            if let Some(row) = place.row {
                files.entry(place.path.clone()).or_default().push((row, place.column));
            }
        }
        files
            .into_iter()
            .filter_map(|(path, places)| {
                let text = self.texts.remove(&path)?;
                let ranges = ranges(&text, &places, &self.old);
                Some(FileEdit { path, text, ranges })
            })
            .collect()
    }
}

const W_LIST: WidgetId = 0;
const W_RENAME: WidgetId = 1;
const W_CANCEL: WidgetId = 2;

/// Список місць із позначками.
struct RenameDialog {
    plan: Plan,
    /// Час індексу: чого після нього дописали, у списку нема.
    index: String,
    /// Файл у списку — відносно кореня проєкту.
    root: PathBuf,
    selected: usize,
    top: usize,
    rows: usize,
    width: usize,
    renamed: bool,
}

impl RenameDialog {
    fn row(&self, place: &Occurrence) -> String {
        let file = place.path.strip_prefix(&self.root).unwrap_or(&place.path).display();
        let was = place.was + 1;
        match place.row.map(|row| row + 1) {
            Some(row) if row == was => format!("[{}] {file}:{row}: {}", if place.on { 'x' } else { ' ' }, place.line),
            Some(row) => format!("[{}] {file}:{was}->{row}: {}", if place.on { 'x' } else { ' ' }, place.line),
            None => format!("[-] {file}:{was}: the name is not here any more"),
        }
    }

    fn select(&mut self, selected: usize) {
        self.selected = selected.min(self.plan.places.len().saturating_sub(1));
        self.top = self.top.clamp((self.selected + 1).saturating_sub(self.rows), self.selected);
    }

    fn toggle(&mut self, index: usize) {
        if let Some(place) = self.plan.places.get_mut(index) {
            place.on = place.row.is_some() && !place.on;
        }
    }

    fn summary(&self) -> String {
        let on: Vec<&Occurrence> = self.plan.places.iter().filter(|place| place.on).collect();
        let files: HashSet<&Path> = on.iter().map(|place| place.path.as_path()).collect();
        format!("{} of {} in {}; {}", on.len(), count(self.plan.places.len(), "place"), count(files.len(), "file"), self.index)
    }
}

impl Dialog for RenameDialog {
    fn context(&self) -> &'static str {
        "rename"
    }

    fn widgets(&self) -> Vec<Widget> {
        let any = self.plan.places.iter().any(|place| place.on);
        vec![Widget::list(W_LIST), Widget::button(W_RENAME, "&Rename").default().enabled(any), Widget::button(W_CANCEL, "&Cancel").cancel()]
    }

    fn list_key(&mut self, _: WidgetId, key: &gpui::Keystroke, _: &mut DialogCx) -> DialogKey {
        if key.modifiers != gpui::Modifiers::none() {
            return DialogKey::Pass;
        }
        match crate::dialog_base::list_motion(&key.key, self.selected, self.plan.places.len(), self.rows, false) {
            Some(row) => {
                self.select(row);
                DialogKey::Taken
            }
            None => DialogKey::Pass,
        }
    }

    /// `Mark` і Space — як у панелі: позначка й рядок нижче; `SelectInvert` —
    /// усі.
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        let action = action.as_any();
        if action.is::<Mark>() || action.is::<DialogToggle>() {
            // Далі діалогу `Mark` не пускати: він позначив би файл панелі.
            if cx.focus() == Some(W_LIST) {
                self.toggle(self.selected);
                self.select(self.selected + 1);
            }
        } else if action.is::<SelectInvert>() {
            (0..self.plan.places.len()).for_each(|index| self.toggle(index));
        } else {
            return DialogKey::Pass;
        }
        DialogKey::Taken
    }

    fn click_row(&mut self, index: usize, clicks: usize, cx: &mut DialogCx) -> DialogKey {
        cx.set_focus(W_LIST);
        if index < self.plan.places.len() {
            self.select(index);
            if clicks >= 2 {
                self.toggle(index);
            }
        }
        DialogKey::Taken
    }

    fn wheel(&mut self, _: usize, up: bool, _: &mut DialogCx) -> DialogKey {
        self.select(if up { self.selected.saturating_sub(1) } else { self.selected + 1 });
        DialogKey::Taken
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        self.renamed = id == W_RENAME;
        DialogKey::Pass
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = self.width;
        let items: Vec<String> = self.plan.places.iter().map(|place| mc_text::truncate_right(&self.row(place), width)).collect();
        let bar = if rcx.focused(W_LIST) { theme.listbox_focus } else { theme.dialog_focus };
        let list = mc_widget::listbox_rows(&items, self.top, self.selected, self.rows, width + 2, theme.dialog, bar, m);
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right(&mc_text::truncate_right(&self.summary(), width), width), theme.dialog, Some(width)))
            .child(separator(width, theme.dialog, m))
            .child(rcx.wheel(div().ml(-m.cell_width).child(list), 0))
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[W_RENAME, W_CANCEL], width, &theme))
            .into_any_element();
        let title = mc_text::truncate_right(&format!("{TITLE} \"{}\" to \"{}\"", self.plan.old, self.plan.new), width);
        DialogView::new(title, width, body).at(Place::Center)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done && self.renamed {
            shell.rename_apply(self.plan, self.root, window, cx);
        }
    }

    dialog_any!();
}

/// Місця символу під `at` і тексти їхніх файлів. Перевизначення методу —
/// окремі символи індексу з тією самою назвою, тож до них — ще й їхні
/// використання; решта відповіді `implementation` (`impl` типу, похідні
/// класи) назви на своєму місці не має.
async fn gather(client: &Client, host: &mc_session::Session, mut texts: HashMap<PathBuf, String>, at: lsp::TextDocumentPositionParams, name: &str) -> anyhow::Result<(Vec<Spot>, HashMap<PathBuf, String>)> {
    let references = |at: lsp::TextDocumentPositionParams| {
        client.server.request::<lsp::request::References>(
            lsp::ReferenceParams {
                text_document_position: at,
                context: lsp::ReferenceContext { include_declaration: true },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            },
            REQUEST_TIMEOUT,
        )
    };
    let mut spots: Vec<Spot> = references(at.clone()).await.into_response()?.unwrap_or_default().iter().filter_map(spot).collect();
    let implementations = client
        .server
        .request::<lsp::request::GotoImplementation>(
            lsp::GotoDefinitionParams { text_document_position_params: at, work_done_progress_params: Default::default(), partial_result_params: Default::default() },
            REQUEST_TIMEOUT,
        )
        .await
        .into_response()?
        .map(locations)
        .unwrap_or_default();
    read_texts(host, spots.iter().chain(&implementations), &mut texts).await;
    for place in implementations {
        let named = texts.get(&place.path).is_some_and(|text| {
            let lines: Vec<&str> = text.split('\n').collect();
            find_row(&lines, (place.row, place.column), name, &HashSet::new()).is_some()
        });
        let Some(document) = uri(&place.path).filter(|_| named) else { continue };
        let at = lsp::TextDocumentPositionParams {
            text_document: lsp::TextDocumentIdentifier { uri: document },
            position: lsp::Position { line: place.row, character: place.column as u32 },
        };
        spots.extend(references(at).await.into_response()?.unwrap_or_default().iter().filter_map(spot));
    }
    read_texts(host, spots.iter(), &mut texts).await;
    Ok((spots, texts))
}

/// Тексти файлів, яких у `texts` ще нема. Не в UTF-8 чи не читається — тексту
/// нема, і його місця людина бачить як втрачені.
async fn read_texts(host: &mc_session::Session, spots: impl Iterator<Item = &Spot>, texts: &mut HashMap<PathBuf, String>) {
    let missing: std::collections::BTreeSet<PathBuf> = spots.map(|spot| spot.path.clone()).filter(|path| !texts.contains_key(path)).collect();
    let reads = missing.into_iter().map(|path| {
        let read = host.files().read_all(&mc_vfs::VfsPath::Local(path.clone()));
        async move { (path, read.await) }
    });
    for (path, read) in futures::future::join_all(reads).await {
        if let Some(text) = read.ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
            texts.insert(path, text);
        }
    }
}

impl McShell {
    pub(crate) fn lsp_rename(&mut self, _: &LspRename, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_call(Call::Rename, window, cx);
    }

    /// Нова назва символу під курсором.
    pub(super) fn rename_ask(&mut self, client: Arc<Client>, root: PathBuf, at: lsp::TextDocumentPositionParams, cx: &mut Context<Self>) {
        // Перший етап F4: буфер — шматок файла, і правити в ньому за місцями
        // цілого файла не можна.
        let whole = self.file().is_some_and(|file| file.whole_text(cx).is_some());
        let Some(editor) = self.active_editor().filter(|_| whole) else {
            return self.lsp_message("The file is still being opened", cx);
        };
        let text = editor.text(cx);
        let old = word_at(&text, editor.cursor_offset(cx).min(text.len()));
        if !valid_name(&old) {
            return self.lsp_message("There is no name under the cursor", cx);
        }
        let input = self.history_input(old.clone(), 40, "mc.zmc.rename");
        self.modals.show(
            crate::input_dialog::InputDialog::new(TITLE, format!("Rename \"{old}\" to:"), input, move |this, new, window, cx| {
                let new = new.trim().to_string();
                if !valid_name(&new) {
                    return this.lsp_message(format!("Not a name: \"{new}\""), cx);
                }
                if new != old {
                    this.rename_find(client, root, at, (old, new), window, cx);
                }
            })
            .boxed(),
        );
        cx.notify();
    }

    fn rename_find(&mut self, client: Arc<Client>, root: PathBuf, at: lsp::TextDocumentPositionParams, (old, new): (String, String), window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else { return };
        let open: HashMap<PathBuf, String> = self
            .all_screens()
            .filter_map(|screen| match screen {
                crate::screens::Screen::File(file) => Some((file.host_path()?.to_path_buf(), file.whole_text(cx)?)),
                _ => None,
            })
            .collect();
        let name = old.clone();
        let reply = async move { gather(&client, &host, open, at, &name).await };
        self.lsp_ask(root, reply, move |this, root, (spots, texts), window, cx| {
            let places = occurrences(&spots, &texts, &old);
            // Жодного місця з назвою: посунувся сам рядок курсора, і lscode
            // відповів про інше чи нічого.
            if !places.iter().any(|place| place.row.is_some()) {
                return this.lsp_nothing(&root, cx);
            }
            let index = this.lscode_index(&root).map(|index| index.shown()).unwrap_or_default();
            let width = (this.window_columns(window) * 4 / 5).max(40);
            let rows = places.len().min(this.screen_rows(window).saturating_sub(12)).max(1);
            this.show_dialog(RenameDialog { plan: Plan { old, new, places, texts }, index, root, selected: 0, top: 0, rows, width, renamed: false });
            cx.notify();
        }, window, cx);
    }

    /// Відкритий файл міняється в редакторі, одним кроком Undo, і пишеться,
    /// якщо незбереженого в ньому не було: чуже незбережене за людину не
    /// зберігаємо. Решта — на диску. Файл, що змінився, поки людина дивилась
    /// список, лишається як є.
    fn rename_apply(&mut self, mut plan: Plan, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else { return };
        let shown = |path: &Path| path.strip_prefix(&root).unwrap_or(path).display().to_string();
        let new = plan.new.clone();
        let (mut places, mut files) = (0, 0);
        let (mut failed, mut unsaved, mut saves, mut writes) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for edit in plan.files() {
            let name = shown(&edit.path);
            let Some(screen) = self.document_screen(&edit.path) else {
                let (host, new) = (host.clone(), new.clone());
                writes.push(async move {
                    let path = mc_vfs::VfsPath::Local(edit.path);
                    let now = host.files().read_all(&path).await.map_err(|err| err.to_string());
                    let written = match now {
                        Ok(bytes) if bytes == edit.text.as_bytes() => host.files().write_all(&path, replaced(&edit.text, &edit.ranges, &new).as_bytes()).await.map_err(|err| err.to_string()),
                        Ok(_) => Err("changed meanwhile".into()),
                        Err(err) => Err(err),
                    };
                    (name, edit.ranges.len(), written)
                });
                continue;
            };
            let Some(file) = self.file_by_id(screen) else { continue };
            if file.whole_text(cx).as_deref() != Some(edit.text.as_str()) {
                failed.push(format!("{name}: changed meanwhile"));
                continue;
            }
            if file.doc().is_some_and(|doc| !doc.writable) {
                failed.push(format!("{name}: read-only"));
                continue;
            }
            let was_modified = file.modified(cx);
            let Some(editor) = file.doc_editor() else { continue };
            places += edit.ranges.len();
            files += 1;
            editor.apply_edits(edit.ranges.into_iter().map(|range| (range, new.clone())).collect(), cx);
            if was_modified {
                unsaved.push(name);
            } else {
                saves.push(screen);
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            // Запис — наступним кроком: правка йде в Opsbox подією буфера, а
            // та приходить, коли скінчиться дія, що його змінила.
            this.update_in(cx, |this, window, cx| {
                for screen in saves {
                    this.write_screen(crate::screen_write::ScreenWrite { screen, to: crate::screen_write::WriteTo::Own }, window, cx);
                }
            })
            .ok();
            for (name, places_in, written) in futures::future::join_all(writes).await {
                match written {
                    Ok(()) => {
                        places += places_in;
                        files += 1;
                    }
                    Err(err) => failed.push(format!("{name}: {err}")),
                }
            }
            this.update_in(cx, |this, _, cx| {
                let mut text = format!("Renamed {} in {}", count(places, "place"), count(files, "file"));
                if failed.is_empty() && unsaved.is_empty() {
                    return this.notice(text, cx);
                }
                if !unsaved.is_empty() {
                    text.push_str(&format!("\nNot saved, there were other changes:\n{}", unsaved.join("\n")));
                }
                if !failed.is_empty() {
                    text.push_str(&format!("\nNot changed:\n{}", failed.join("\n")));
                }
                this.modals.message(TITLE, text);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(row: u32, column: usize) -> Spot {
        Spot { path: "/p/a.rs".into(), row, column }
    }

    fn found(text: &str, spots: &[Spot]) -> Vec<Option<u32>> {
        let texts = HashMap::from([(PathBuf::from("/p/a.rs"), text.to_string())]);
        occurrences(spots, &texts, "foo").into_iter().map(|place| place.row).collect()
    }

    #[test]
    fn назва_лише_цілим_словом() {
        assert!(name_at("let foo = 1;", 4, "foo"));
        assert!(!name_at("let foo2 = 1;", 4, "foo"));
        assert!(!name_at("let xfoo = 1;", 5, "foo"));
        assert!(!name_at("ї foo", 1, "foo"), "байт посеред знака — не назва");
        assert!(valid_name("нова_1") && !valid_name("1a") && !valid_name("a-b") && !valid_name(""));
    }

    #[test]
    fn рядок_що_посунувся_знаходиться_поруч() {
        // Індекс знав рядки 0 і 2; зверху дописано два рядки.
        assert_eq!(found("//\n//\nfoo\n\nfoo\n", &[spot(0, 0), spot(2, 0)]), [Some(2), Some(4)]);
        // Далі за кілька рядків не шукаємо; інша колонка — не те місце.
        assert_eq!(found(&format!("{}foo\n", "\n".repeat(9)), &[spot(0, 0)]), [None]);
        assert_eq!(found(" foo\n", &[spot(0, 0)]), [None]);
        // Повтори в відповіді — одне місце.
        assert_eq!(found("foo\n", &[spot(0, 0), spot(0, 0)]), [Some(0)]);
    }

    #[test]
    fn правка_міняє_лише_позначене() {
        let text = "fn foo() {}\r\nfoo(foo());\r\n// ї foo\r\n";
        let edits = ranges(text, &[(1, 4), (0, 3)], "foo");
        assert_eq!(replaced(text, &edits, "нова"), "fn нова() {}\r\nfoo(нова());\r\n// ї foo\r\n");
    }
}
