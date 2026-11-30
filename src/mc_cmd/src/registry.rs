//! Реєстр команд (CMD-SPEC §2): ім'я, аргументи, результат, опис. Клавіші,
//! меню і протокол звертаються до тих самих імен; дію за ім'ям дає бінарник
//! (`action_for`), а команди з аргументами виконує `mc_shell`.

/// Тип аргументу (CI-2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {
    String,
    Path,
    Location,
    Int,
    /// Решта елементів запиту — рядки.
    List,
    /// Решта елементів запиту — абсолютні шляхи.
    Paths,
    Data,
}

impl ArgType {
    pub fn name(self) -> &'static str {
        match self {
            ArgType::String => "string",
            ArgType::Path => "path",
            ArgType::Location => "location",
            ArgType::Int => "int",
            ArgType::List => "list",
            ArgType::Paths => "paths",
            ArgType::Data => "data",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arg {
    pub name: String,
    pub ty: ArgType,
    pub optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    None,
    Lines,
}

/// Запис реєстру (CI-2.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub name: String,
    pub args: Vec<Arg>,
    pub output: Output,
    pub description: String,
    /// Виклик без аргументів — те саме, що клавіша, включно з діалогом
    /// (CM-1.4). `false` — аргументи обов'язкові.
    pub bare: bool,
}

impl Spec {
    /// Рядок самоопису (CI-3.12): `ім'я TAB аргументи TAB результат TAB опис`.
    pub fn describe(&self) -> String {
        let args: Vec<String> = self
            .args
            .iter()
            .map(|a| format!("{}:{}{}", a.name, a.ty.name(), if a.optional { "?" } else { "" }))
            .collect();
        let output = match self.output {
            Output::None => "none",
            Output::Lines => "lines",
        };
        format!("{}\t{}\t{output}\t{}", self.name, args.join(","), self.description)
    }

    pub fn takes_data(&self) -> bool {
        self.args.last().is_some_and(|a| a.ty == ArgType::Data)
    }

    /// Перевірка аргументів запиту (CI-2.4, CI-2.2): кількість, числа,
    /// абсолютні шляхи. Без аргументів — дозволено, якщо команда має форму
    /// клавіші.
    pub fn check(&self, args: &[String], has_data: bool) -> Result<(), String> {
        let plain: Vec<&Arg> = self.args.iter().filter(|a| a.ty != ArgType::Data).collect();
        if args.is_empty() && !has_data && self.bare {
            return Ok(());
        }
        let list = plain.last().is_some_and(|a| matches!(a.ty, ArgType::List | ArgType::Paths));
        let fixed = if list { plain.len() - 1 } else { plain.len() };
        let required = plain.iter().take(fixed).filter(|a| !a.optional).count();
        if args.len() < required {
            return Err(format!("{}: missing argument {}", self.name, plain[args.len()].name));
        }
        if !list && args.len() > fixed {
            return Err(format!("{}: too many arguments", self.name));
        }
        if list
            && plain.last().is_some_and(|a| a.ty == ArgType::Paths)
            && args.iter().skip(fixed).any(|a| !a.starts_with('/') && !a.contains("://"))
        {
            return Err(format!("{}: paths must be absolute", self.name));
        }
        for (value, arg) in args.iter().zip(plain.iter().take(fixed)) {
            match arg.ty {
                ArgType::Int if value.parse::<i64>().is_err() => {
                    return Err(format!("{}: {} is not a number", self.name, arg.name));
                }
                // Адреса місця (`sftp://…`, `ops://…`) — теж повний шлях
                // (codeReview261009 #20).
                ArgType::Path | ArgType::Location if !value.starts_with('/') && !value.contains("://") => {
                    return Err(format!("{}: {} is not an absolute path", self.name, arg.name));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn arg(name: &str, ty: ArgType) -> Arg {
    Arg {
        name: name.into(),
        ty,
        optional: false,
    }
}

fn optional(name: &str, ty: ArgType) -> Arg {
    Arg {
        optional: true,
        ..arg(name, ty)
    }
}

/// Команди з аргументами (CI-2.8) і команди лише для протоколу.
fn with_args() -> Vec<Spec> {
    use ArgType::*;
    let spec = |name: &str, args: Vec<Arg>, output, bare, description: &str| Spec {
        name: name.into(),
        args,
        output,
        description: description.into(),
        bare,
    };
    vec![
        spec("CdQuick", vec![arg("dir", Path)], Output::None, true, "Change the active panel to a directory"),
        spec("Edit", vec![arg("target", Location)], Output::None, true, "Edit a file, optionally at file:line[:column]"),
        spec("View", vec![arg("file", Path)], Output::None, true, "View a file"),
        spec("Reindex", vec![optional("files", List)], Output::None, true, "Index the project for lscode: [project] [changed files]"),
        spec("ViewData", vec![arg("text", Data)], Output::None, false, "View the passed text"),
        spec("Select", vec![arg("mask", String)], Output::None, true, "Tag files matching a mask"),
        spec("Unselect", vec![arg("mask", String)], Output::None, true, "Untag files matching a mask"),
        spec("Copy", vec![arg("dest", Path)], Output::None, true, "Copy the selected files"),
        spec("Move", vec![arg("dest", Path)], Output::None, true, "Move the selected files"),
        spec("MakeDir", vec![arg("name", String)], Output::None, true, "Create a directory in the active panel"),
        spec("Panelize", vec![arg("paths", Paths)], Output::None, false, "Show a list of paths in the active panel"),
        spec(
            "Get",
            vec![arg("key", String), optional("mode", String)],
            Output::Lines,
            false,
            "Query context: file, dir, tagged, selected, other-*, edit-*, screen",
        ),
        spec("CommandList", vec![], Output::Lines, false, "List commands"),
        spec(
            "Input",
            vec![arg("prompt", String), optional("default", String)],
            Output::Lines,
            false,
            "Ask the user for a line of text",
        ),
    ]
}

/// Команди файлового менеджера без аргументів: ім'я з keymap MC і опис.
const PLAIN: &[(&str, &str)] = &[
    ("Up", "Move the cursor up"),
    ("Down", "Move the cursor down"),
    ("Left", "Move to the previous column or command line cursor left"),
    ("Right", "Move to the next column or command line cursor right"),
    ("PageUp", "Page up"),
    ("PageDown", "Page down"),
    ("Top", "Move to the first entry"),
    ("Bottom", "Move to the last entry"),
    ("TopOnScreen", "Move to the first entry on screen"),
    ("MiddleOnScreen", "Move to the middle entry on screen"),
    ("BottomOnScreen", "Move to the last entry on screen"),
    ("Enter", "Enter a directory or run the file action"),
    ("CdParent", "Go to the parent directory"),
    ("CdChild", "Enter the directory under the cursor"),
    ("ChangePanel", "Switch the active panel"),
    ("Swap", "Swap the panels"),
    ("Mark", "Tag the entry under the cursor"),
    ("MarkUp", "Tag and move up"),
    ("MarkDown", "Tag and move down"),
    ("SelectInvert", "Invert tagging"),
    ("Search", "Quick search"),
    ("Filter", "Filter the panel by a mask"),
    ("ShowHidden", "Show or hide hidden files"),
    ("CycleListingFormat", "Next listing format"),
    ("SetupListingFormat", "Listing format dialog"),
    ("PanelListing", "Show the file list in the other panel"),
    ("PanelInfo", "Show information in the other panel"),
    ("PanelQuickView", "Show quick view in the other panel"),
    ("SplitVertHoriz", "Toggle vertical and horizontal split"),
    ("SplitEqual", "Split the panels equally"),
    ("SplitMore", "Widen the left panel"),
    ("SplitLess", "Narrow the left panel"),
    ("DirSize", "Compute directory sizes"),
    ("Reread", "Reread the directories"),
    ("Sort", "Sort order dialog"),
    ("SortNext", "Next sort order"),
    ("SortPrev", "Previous sort order"),
    ("SortReverse", "Reverse the sort order"),
    ("SortByName", "Sort by name"),
    ("SortByExt", "Sort by extension"),
    ("SortBySize", "Sort by size"),
    ("SortByMTime", "Sort by modification time"),
    ("SortByVersion", "Sort by version"),
    ("History", "Directory history"),
    ("HistoryPrev", "Previous directory in history"),
    ("HistoryNext", "Next directory in history"),
    ("HotList", "Directory hotlist"),
    ("VfsList", "Active VFS list"),
    ("ValiseList", "Valises"),
    ("ValiseSave", "Save the valise to its origin"),
    ("AgentNew", "Claude Code chats of the current project"),
    ("ProjectList", "Claude Code projects"),
    ("ClaudeMention", "Mention the marked files in the Claude Code chat of the current project"),
    ("MoveCamp", "Move the window to the camp of another host"),
    ("SessionList", "Sessions of the camp: pick up one left without a window"),
    ("LanguageExtensions", "Languages from Zed extensions: install, list, remove"),
    ("CodeIndex", "Describe the project for lscode: what to index"),
    ("HotListAdd", "Add the current directory to the hotlist"),
    ("PanelOtherCd", "Change the other panel to the directory under the cursor"),
    ("PanelOtherCdLink", "Change the other panel to the link target"),
    ("PanelOtherSync", "Change the other panel to the active directory"),
    ("ScrollLeft", "Scroll long file names left"),
    ("ScrollRight", "Scroll long file names right"),
    ("ScrollHome", "Show long file names from the beginning"),
    ("ScrollEnd", "Scroll long file names to the end"),
    ("Find", "Find files"),
    ("ExternalPanelize", "External panelize"),
    ("ConnectSftp", "Connect to an SFTP server"),
    ("RunToPanels", "Back to the panels; the Run goes on"),
    ("TerminalPageUp", "Scroll the terminal screen one page back"),
    ("TerminalPageDown", "Scroll the terminal screen one page forward"),
    ("FreshPrompt", "Open a new shell in the current directory"),
    ("SuperFreshPrompt", "Open Runs and give the prompt to the parent shell"),
    ("RunsPrev", "Mark the previous command in Runs"),
    ("RunsNext", "Mark the next command in Runs"),
    ("RunsView", "Output of the marked command in the viewer"),
    ("RunsSearch", "Search the output of all commands"),
    ("AnswerQuestion", "Answer the question of a command"),
    ("DismissQuestion", "Put off the question of a command"),
    ("QuestionLeft", "Move left in the answer to a question"),
    ("QuestionRight", "Move right in the answer to a question"),
    ("QuestionHome", "Move to the start of the answer to a question"),
    ("QuestionEnd", "Move to the end of the answer to a question"),
    ("CompareDirs", "Compare directories"),
    ("BackupFile", "Backup copy of the file next to it"),
    ("CompareFiles", "Compare files"),
    ("ViewFile", "View a file by name"),
    ("ViewRaw", "View the file without filters"),
    ("ViewFiltered", "View the output of a command"),
    ("EditNew", "Edit a new file"),
    ("EditorViewerHistory", "Viewed and edited files history"),
    ("CopySingle", "Copy the file under the cursor"),
    ("MoveSingle", "Move the file under the cursor"),
    ("Delete", "Delete the selected files"),
    ("DeleteSingle", "Delete the file under the cursor"),
    ("Link", "Create a hard link"),
    ("LinkSymbolic", "Create a symbolic link"),
    ("LinkSymbolicRelative", "Create a relative symbolic link"),
    ("LinkSymbolicEdit", "Edit a symbolic link"),
    ("ChangeMode", "Change permissions"),
    ("ChangeOwn", "Change owner"),
    ("ChangeOwnAdvanced", "Advanced chown"),
    ("UserMenu", "User menu"),
    ("EditUserMenu", "Edit the user menu file"),
    ("EditExtensionsFile", "Edit the file actions file"),
    ("EditFileHighlightFile", "Edit the file highlighting file"),
    ("Options", "Configuration options"),
    ("OptionsLayout", "Layout options"),
    ("OptionsPanel", "Panel options"),
    ("OptionsConfirm", "Confirmation options"),
    ("OptionsAppearance", "Appearance"),
    ("Jobs", "Background jobs"),
    ("Shell", "Switch between the Code layer and the Shell layer"),
    ("ShowPanels", "Panels"),
    ("ShowShell", "The shell you worked in last"),
    ("ViewLast", "The file you worked with last, in the viewer"),
    ("EditLast", "The file you worked with last, in the editor"),
    ("ScreenNext", "Next screen"),
    ("ScreenPrev", "Previous screen"),
    ("ScreenList", "Screen list"),
    ("ShowMenu", "Show the menu bar"),
    ("MenuLastSelected", "Open the last used menu"),
    ("Complete", "Complete the command line"),
    ("PromptKillLine", "Command line: delete to the start (Ctrl+U)"),
    ("PromptHistorySearch", "Command line: search the history backwards (Ctrl+R)"),
    ("PromptTransposeChars", "Command line: swap two characters (Ctrl+T)"),
    ("PromptTransposeWords", "Command line: swap two words (Alt+T)"),
    ("PromptUpcaseWord", "Command line: uppercase the word (Alt+U)"),
    ("PromptDowncaseWord", "Command line: lowercase the word (Alt+L)"),
    ("PromptCapitalizeWord", "Command line: capitalize the word (Alt+C)"),
    ("PromptYankLastArg", "Command line: insert the last word of the previous command (Alt+.)"),
    ("PromptLeft", "Command line: move left"),
    ("PromptRight", "Command line: move right"),
    ("PromptHome", "Command line: move to the start"),
    ("PromptEnd", "Command line: move to the end"),
    ("CommandHistory", "Command history"),
    ("CommandHistoryPrev", "Previous command in history"),
    ("CommandHistoryNext", "Next command in history"),
    ("PutCurrentSelected", "Put the file name into the command line"),
    ("PutCurrentFullSelected", "Put the full path into the command line"),
    ("PutCurrentPath", "Put the active directory into the command line"),
    ("PutOtherPath", "Put the other directory into the command line"),
    ("PutCurrentTagged", "Put the tagged files into the command line"),
    ("PutOtherTagged", "Put the other panel's tagged files into the command line"),
    ("PutCurrentLink", "Put the link target into the command line"),
    ("PutOtherLink", "Put the other panel's link target into the command line"),
    ("ClipboardCopy", "Copy the selected files to the clipboard"),
    ("ClipboardCut", "Cut the selected files to the clipboard"),
    ("ClipboardPaste", "Paste files or text from the clipboard"),
    ("About", "About ZMC"),
    ("FullScreen", "Toggle full screen"),
    ("Quit", "Quit"),
    ("QuitQuiet", "Quit without asking"),
];

/// Вбудовані команди реєстру.
pub fn builtin() -> Vec<Spec> {
    let mut specs = with_args();
    for (name, description) in PLAIN {
        if specs.iter().any(|s| s.name == *name) {
            continue;
        }
        specs.push(Spec {
            name: (*name).into(),
            args: Vec::new(),
            output: Output::None,
            description: (*description).into(),
            bare: true,
        });
    }
    specs
}

/// Чи має вбудована команда аргумент `data` — сервер читає дані до розбору
/// реєстру.
pub fn takes_data(command: &str) -> bool {
    with_args().iter().any(|s| s.name == command && s.takes_data())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(name: &str) -> Spec {
        builtin().into_iter().find(|s| s.name == name).unwrap()
    }

    #[test]
    fn самоопис() {
        assert_eq!(
            find("Get").describe(),
            "Get\tkey:string,mode:string?\tlines\tQuery context: file, dir, tagged, selected, other-*, edit-*, screen"
        );
        assert_eq!(find("Reread").describe(), "Reread\t\tnone\tReread the directories");
    }

    #[test]
    fn перевірка_аргументів() {
        let cd = find("CdQuick");
        assert!(cd.check(&[], false).is_ok());
        assert!(cd.check(&["/tmp".into()], false).is_ok());
        assert!(cd.check(&["tmp".into()], false).is_err());
        assert!(cd.check(&["/a".into(), "/b".into()], false).is_err());
        let get = find("Get");
        assert!(get.check(&[], false).is_err());
        assert!(get.check(&["dir".into(), "local".into()], false).is_ok());
        let panelize = find("Panelize");
        assert!(panelize.check(&["/a".into(), "/b".into(), "/c".into()], false).is_ok());
        assert!(panelize.check(&["/a".into(), "b".into()], false).is_err());
        assert!(find("ViewData").check(&[], true).is_ok());
        assert!(takes_data("ViewData") && !takes_data("View"));
    }

    #[test]
    fn імена_унікальні() {
        let specs = builtin();
        let mut names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), specs.len());
    }
}
