//! Протокол Pult ↔ Opsbox: схема Cap'n Proto, згенерований з неї код
//! (doc/SPEC-zmc.md §30, розділ 5) і перетворення між типами
//! `mc_vfs` та структурами схеми. Код перегенеровує `script/gen-capnp.sh`.

/// Відбиток збірки для рукостискання Pult ↔ Opsbox (DR-201): версія пакета
/// й хеш схеми, вшиті компілятором. Обидва боки компілюють цей крейт, тож
/// несуть ту саму константу; інший рядок — інша збірка, сесії нема. Стоїть
/// на тому, що всі крейти мають одну версію — версію пакета.
pub const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), "-", env!("ZMC_SCHEMA"));

include!("limit.rs");

#[allow(clippy::all, unused, unsafe_op_in_unsafe_fn)]
pub mod opsbox_capnp {
    include!("opsbox_capnp.rs");
}

pub mod convert;
pub mod fileops;
pub mod find;
pub mod textops;
