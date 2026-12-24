//! Діалог Copy / Move (`file_mask_dialog`, `filegui.c`; bigjob entities
//! EN-12): маска джерела, ціль, п'ять прапорців, OK / Background / Cancel.

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

/// Віджети в порядку `filegui.c`: маска, «Using shell patterns», ціль, решта
/// прапорців, кнопки.
const CM_MASK: WidgetId = 0;
const CM_SHELL: WidgetId = 1;
const CM_TARGET: WidgetId = 2;
const CM_FOLLOW: WidgetId = 3;
const CM_PRESERVE: WidgetId = 4;
const CM_DIVE: WidgetId = 5;
const CM_STABLE: WidgetId = 6;
const CM_OK: WidgetId = 7;
const CM_BACKGROUND: WidgetId = 8;
const CM_CANCEL: WidgetId = 9;

pub(crate) struct CopyMoveDialog {
    pub mode: mc_fileops::Mode,
    pub sources: Vec<crate::operations::Target>,
    /// Sht-F5 / Sht-F6: лише запис під курсором, позначки не чіпаються.
    pub single: bool,
    /// Маска джерела (F-3.4).
    pub source_mask: Input,
    /// Каталог призначення, можливо з маскою імені.
    pub input: Input,
    /// Опції операції (F-3.7).
    pub options: mc_fileops::Options,
    /// Кнопка «Background» (`B_USER`): операція — у фон.
    pub background: bool,
    /// Ціль, перевірена на OK.
    target: Option<(mc_vfs::VfsPath, String)>,
}

impl CopyMoveDialog {
    pub(crate) fn new(mode: mc_fileops::Mode, sources: Vec<crate::operations::Target>, single: bool, source_mask: Input, input: Input, options: mc_fileops::Options) -> Self {
        Self { mode, sources, single, source_mask, input, options, background: false, target: None }
    }

    fn verb(&self) -> &'static str {
        match self.mode {
            mc_fileops::Mode::Copy => "Copy",
            mc_fileops::Mode::Move => "Move",
        }
    }

    /// OK: порожня ціль чи адреса, що не розбирається, — діалог лишається
    /// (codeReview260929 WGF #82); так само хибна маска джерела — «Invalid
    /// source pattern», як MC (`filegui.c:1461–1467`, R-11).
    fn ok(&mut self, background: bool, cx: &mut DialogCx) -> DialogKey {
        let raw = self.input.value().trim().to_string();
        if raw.is_empty() {
            return DialogKey::Taken;
        }
        let mask = self.source_mask.value().trim().to_string();
        if !mc_fileops::valid_source(&mask, self.options.shell_patterns) {
            cx.after(move |shell, _, _| {
                shell.modals.error(format!("Invalid source pattern '{mask}'"));
            });
            return DialogKey::Taken;
        }
        match cx.shell.resolve_copy_target(&raw, cx.shell.active) {
            Ok(path) => {
                self.background = background;
                self.target = Some((path, raw));
                DialogKey::Done
            }
            Err(_) => {
                cx.after(move |shell, _, _| {
                    shell.modals.error(format!("Cannot change directory to\n{raw}"));
                });
                DialogKey::Taken
            }
        }
    }

}

impl Dialog for CopyMoveDialog {
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::field(CM_MASK),
            Widget::check(CM_SHELL, "&Using shell patterns"),
            Widget::field(CM_TARGET),
            Widget::check(CM_FOLLOW, "Follow &links"),
            Widget::check(CM_PRESERVE, "Preserve &attributes"),
            Widget::check(CM_DIVE, "Di&ve into subdir if exists"),
            Widget::check(CM_STABLE, "&Stable symlinks"),
            Widget::button(CM_OK, "&OK").default(),
            Widget::button(CM_BACKGROUND, "&Background"),
            Widget::button(CM_CANCEL, "&Cancel").cancel(),
        ]
    }

    /// Фокус — на полі призначення, як у MC.
    fn initial_focus(&self) -> Option<WidgetId> {
        Some(CM_TARGET)
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            CM_MASK => Some(&mut self.source_mask),
            CM_TARGET => Some(&mut self.input),
            _ => None,
        }
    }

    fn toggled(&mut self, id: WidgetId, _: &mut DialogCx) {
        let options = &mut self.options;
        let flag = match id {
            CM_SHELL => &mut options.shell_patterns,
            CM_FOLLOW => &mut options.follow_links,
            CM_PRESERVE => &mut options.preserve,
            CM_DIVE => &mut options.dive_into_existing,
            CM_STABLE => &mut options.stable_symlinks,
            _ => return,
        };
        *flag = !*flag;
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        match id {
            CM_OK => self.ok(false, cx),
            CM_BACKGROUND => self.ok(true, cx),
            _ => DialogKey::Pass,
        }
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.source_mask, &self.input]
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let columns = rcx.columns;
        // `fmd_xlen` (`filegui.c:1350`): для одного запису — підпис + 6, не
        // менше 68 і не більше `COLS - 2`; для кількох — `max (COLS*2/3,
        // 68)`. Вміст на 6 вужчий за діалог.
        let prompt = crate::operations::operate_prompt(self.verb(), &self.sources, false);
        let width = if self.sources.len() == 1 {
            (mc_text::display_width(&prompt) + 8).max(68).min(columns.saturating_sub(2)) - 6
        } else {
            (columns * 2 / 3).max(68) - 6
        }
        .min(columns.saturating_sub(6))
        .max(20);
        // Порядок віджетів — дослівно з `filegui.c`: підпис над полем маски,
        // `[x] Using shell patterns` праворуч, підпис `to:` над полем
        // призначення, лінія, дві колонки прапорців, лінія і кнопки.
        let label = |text: String| rcx.text(pad_right(&text, width), theme.dialog, Some(width));
        let flag = |id: WidgetId, on: bool| rcx.checkbox(id, on, &theme);
        // Друга колонка quick-діалогу: `x2 = x1 + (cols - 7) / 2 + 1`.
        let half = (width + 6 - 7) / 2 + 1;
        let options = &self.options;
        let body = div()
            .flex()
            .flex_col()
            .child(label(mc_text::truncate_middle(&prompt, width)))
            .child(rcx.field(CM_MASK, &self.source_mask, width, &theme))
            .child(div().flex().child(div().flex_none().w(m.width_of(half))).child(flag(CM_SHELL, options.shell_patterns)))
            .child(label("to:".into()))
            .child(rcx.field(CM_TARGET, &self.input, width, &theme))
            .child(separator(width, theme.dialog, m))
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(m.width_of(half))
                            .child(flag(CM_FOLLOW, options.follow_links))
                            .child(flag(CM_PRESERVE, options.preserve)),
                    )
                    .child(div().flex().flex_col().child(flag(CM_DIVE, options.dive_into_existing)).child(flag(CM_STABLE, options.stable_symlinks))),
            )
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[CM_OK, CM_BACKGROUND, CM_CANCEL], width, &theme))
            .into_any_element();
        DialogView::new(self.verb(), width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        let CopyMoveDialog { mode, sources, single, source_mask, options, background, target, .. } = *self;
        let (DialogEnd::Done, Some((path, raw))) = (end, target) else { return };
        // Ціль, куди писати не можна (архів), — відмова до операції, а не
        // помилка на першому ж файлі (SO-5.2, R-61).
        let command = if mode == mc_fileops::Mode::Move { crate::fsop::FsCommand::MoveTo } else { crate::fsop::FsCommand::CopyTo };
        if !shell.fs_allowed(command, Some(&path), cx) {
            return;
        }
        // Останній сегмент шляху з маскою — маска призначення, як у MC
        // (`/tmp/dst/*.bak`); ціль вирішується до запуску задачі — у фоні,
        // щоб обрив з'єднання не заморозив вікно.
        let source_mask = source_mask.value().trim().to_string();
        let probe = path.clone();
        // Звідки почали — до відповіді (SO-5.4).
        let origin = shell.fs_origin(&sources, single);
        // Адресат — сама заглушка (SO-1.8): поки людина чекає, відповідь
        // лягає, хоч би зв'язок за цей час перепідключився; інакше після OK
        // чи Background операція тихо не стартувала б. Шляхи джерел і цілі
        // від покоління зв'язку не залежать.
        // `zmc-cmd Copy x` чекає кінця операції, що стартує вже після
        // перевірки цілі: частину відповіді несе продовження (AO-3.3, PT-7.6).
        let part = shell.command_part();
        shell.call_result(crate::targets::Target::Window, crate::call::Call::action().wait(),
            // Ціль, якої нема, — ім'я; ціль, що не відповіла, — не «нема»:
            // операція не стартує наосліп (archReview261124 Н6).
            move |host| async move { mc_vfs::FoundOr::found(host.files().metadata(&probe, true).await).map(|meta| meta.is_some_and(|m| m.is_dir())) },
            move |this, is_dir, cx| {
                let mut shown = None;
                let is_dir = is_dir.or(|err| {
                    let text = format!("Cannot stat target\n{}\n{err}", path.display());
                    this.modals.message(if mode == mc_fileops::Mode::Move { "Move" } else { "Copy" }, text.clone());
                    shown = Some(text);
                    cx.notify();
                    crate::call::Handled::Shown
                });
                match is_dir {
                    Some(is_dir) => this.within_command(part, |this| this.copy_to_target(mode, sources, path, &raw, is_dir, source_mask, options, background, origin, cx)),
                    None => {
                        if let Some(part) = part {
                            part.fail(shown.unwrap_or_else(|| "the operation did not start".to_string()));
                        }
                    }
                }
            },
            cx,
        );
    }

    dialog_any!();
}
