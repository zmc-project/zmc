//! Валіза на боці табору (P-10.4, P-11.1, doc/SPEC-zmc.md §30.17 розділ 5):
//! робочі копії історії bash і `shellrc`, приймач подій валізи сесії.

use std::path::PathBuf;

use mc_proto::opsbox_capnp::valise_listener;

/// Робочі копії валізи в таборі: `$XDG_STATE_HOME/zmc/valises/<uuid>/`.
#[derive(Clone, Debug)]
pub struct Files {
    pub histfile: PathBuf,
    pub shellrc: PathBuf,
}

impl Files {
    pub fn new(valise: &str) -> std::io::Result<Self> {
        let dir = crate::paths::valise_dir(valise)?;
        Ok(Self { histfile: dir.join("bash_history"), shellrc: dir.join("shellrc") })
    }
}

/// Приймач подій валізи Pult сесії (P-11.1): зміни файлів валізи від інших
/// сесій цієї валізи в таборі. Історія bash до Pult не йде — вона злиттям при
/// розпакуванні й закритті (doc/SPEC-zmc.md §30.17 розділ 5).
/// Приймач — слот (SPEC §40.1): знімка нема, події — лише зміни
/// інших сесій; невдалий виклик знімає приймач, як скрізь.
#[derive(Default)]
pub struct Outbox {
    pub listener: crate::slot::Slot<valise_listener::Client>,
}

impl Outbox {
    /// Новий приймач (перше підключення чи повторне).
    pub fn set_listener(&self, listener: valise_listener::Client) {
        self.listener.attach(None, listener, &crate::slot::Nothing);
    }
}

/// Робоча копія історії bash після розпакування (VL-5.2): нема — `history`
/// валізи, є — злиття: валізна, далі робоча копія. Повертає те, що записано.
pub fn unpack_history(files: &Files, history: &[u8]) -> std::io::Result<Vec<u8>> {
    let merged = match std::fs::read(&files.histfile) {
        Ok(working) => mc_valise::merge_history(history, &working),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => history.to_vec(),
        Err(err) => return Err(err),
    };
    mc_paths::atomic::write_atomic(&files.histfile, &merged)?;
    Ok(merged)
}
