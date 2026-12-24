//! Адресат фонової відповіді (SPEC §36.2, DR-151).
//!
//! Запит, чия відповідь прийде пізніше, бере адресата до старту: екран,
//! вміст панелі, модалку чи зв'язок, для яких він робиться. Перед застосуванням
//! відповідь звіряє, чи адресат ще той самий (`still`): екран ще відкритий,
//! панель не перейшла далі, модалка не знята, зв'язок не перепідключено. Застаріла відповідь
//! відкидається, а не лягає в те, що активне в мить приходу.

use super::*;

impl Target {
    /// Той самий екран, але лише поки він активний.
    pub(crate) fn when_active(&self) -> Target {
        match self {
            Target::Screen(id) => Target::ActiveScreen(*id),
            other => other.clone(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    /// Екран за номером (`Screens`).
    Screen(u64),
    /// Екран за номером, поки він відкритий і активний: відповідь лягає в
    /// активний екран (SO-1.11).
    ActiveScreen(u64),
    /// «Панель без нового переходу» (EN-13, AO-1.1): вміст за номером і
    /// покоління його переходів, хоч би на якому боці він тепер стояв.
    /// Покоління збільшує лише перехід, а не перечитування.
    Nav(u64, u64),
    /// «Панель у каталозі»: перечитування того самого каталогу адресата
    /// не міняє (розміри каталогів, курсор на щойно створений, позначки
    /// операції).
    PanelIn(u64, mc_vfs::VfsPath),
    /// Зв'язок із сесією: покоління.
    Link(u64),
    /// Модалка за квитком: її ще не знято.
    Modal(crate::modals::Ticket),
    /// Екран Shell layer: Main log — поки та сама сесія, Run screen — поки
    /// він є (SPEC dialog-continuation §2).
    Shell(crate::runs::ShellScreen, u64),
    /// Саме вікно: відповідь, яку не можна загубити (злите в копію, що
    /// інакше пропала б), лягає завжди.
    Window,
}

impl McShell {
    pub(crate) fn screen_target(&self) -> Target {
        Target::Screen(self.active_screen())
    }

    /// Адресат — активний екран, поки він активний.
    pub(crate) fn active_screen_target(&self) -> Target {
        Target::ActiveScreen(self.active_screen())
    }

    /// Адресат — панель `side`, як вона йде зараз: поки на ній не почався
    /// інший перехід (AO-1.1). Перечитування його не міняє.
    pub(crate) fn nav_target(&self, side: Side) -> Target {
        let content = self.content(side);
        Target::Nav(content.id, content.nav)
    }

    /// Адресат — вміст панелі `side`, поки він у тому самому каталозі.
    pub(crate) fn panel_in_target(&self, side: Side) -> Target {
        Target::PanelIn(self.content(side).id, self.list(side).cwd.clone())
    }

    /// Бік, на якому стоїть вміст-адресат, якщо адресат ще той самий.
    pub(crate) fn target_side(&self, target: &Target) -> Option<Side> {
        match target {
            Target::Nav(id, _) | Target::PanelIn(id, _) if self.still(target) => self.side_of(*id),
            _ => None,
        }
    }

    pub(crate) fn link_target(&self) -> Target {
        Target::Link(self.link.generation())
    }

    pub(crate) fn shell_target(&self, screen: crate::runs::ShellScreen) -> Target {
        Target::Shell(screen, self.link.generation())
    }

    /// Чи адресат ще той самий.
    pub(crate) fn still(&self, target: &Target) -> bool {
        match target {
            Target::Screen(id) => self.screen_open(*id),
            Target::ActiveScreen(id) => self.screen_open(*id) && self.active_screen() == *id,
            Target::PanelIn(id, dir) => self.side_of(*id).is_some_and(|side| self.list(side).cwd == *dir),
            Target::Nav(id, generation) => self.side_of(*id).is_some_and(|side| self.content(side).nav == *generation),
            Target::Link(generation) => self.link.generation() == *generation,
            Target::Modal(ticket) => self.modals.is_open(*ticket),
            Target::Window => true,
            Target::Shell(screen, generation) => {
                self.link.generation() == *generation
                    && match *screen {
                        // Runs закрито — адресата вже нема (R-260).
                        crate::runs::ShellScreen::Runs => self.session.shell.runs_open(),
                        crate::runs::ShellScreen::Run(id) => self.session.shell.run_screen(id),
                        crate::runs::ShellScreen::Shell(id) => self.session.shell.shells.get(id).is_some(),
                    }
            }
        }
    }
}
