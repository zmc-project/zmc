//! Командний інтерфейс ZMC (`doc/SPEC-zmc-cmd.md`): протокол
//! сокета, реєстр команд із аргументами, користувацькі команди й меню з них.
//! Без GPUI: сторону ZMC (сервер, виконання) веде `mc_shell`.

mod address;
pub use address::is_address;
pub mod menu;
pub mod protocol;
pub mod registry;
pub mod usercmd;

/// Каталог вшитих команд у сирцях: запуск без пакета (`target/`) бере
/// його замість `/usr/share/zmc/commands`.
pub const SOURCE_COMMANDS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/commands");

/// Змінні оточення інтерфейсу (CI-4.4): їхні імена — частина контракту.
pub mod env {
    pub const SOCKET: &str = "ZMC_SOCKET";
    pub const FILE: &str = "ZMC_FILE";
    pub const DIR: &str = "ZMC_DIR";
    pub const TAGGED: &str = "ZMC_TAGGED";
    pub const OTHER_FILE: &str = "ZMC_OTHER_FILE";
    pub const OTHER_DIR: &str = "ZMC_OTHER_DIR";
    pub const OTHER_TAGGED: &str = "ZMC_OTHER_TAGGED";
    pub const EDIT_LINE: &str = "ZMC_EDIT_LINE";
    pub const EDIT_COL: &str = "ZMC_EDIT_COL";
    pub const EDIT_BLOCK: &str = "ZMC_EDIT_BLOCK";
    /// Список, довший за це, у змінну не кладеться (CI-4.5).
    pub const LIST_LIMIT: usize = 64 * 1024;
}
