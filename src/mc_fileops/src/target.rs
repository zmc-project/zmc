//! Ціль пункту операції і те, що операція вже створила (bigjob item-target
//! IT-1, item-target-all TA-1, TA-2). У coreutils це стан одного виклику
//! `copy_internal` (`new_dst`, розв'язане ім'я, порядок «чи можна — прибрати
//! старе — створити», `copy.c:1960-1990`) і таблиця `dest_info` на весь виклик
//! `cp` чи `mv` (`copy.c:1900-1915`). Рушій не виводить цих властивостей з
//! імені поза типами й не прибирає ім'я цілі повз `ItemTarget`.

use std::collections::HashSet;

use mc_vfs::{FileType, Meta, TransferError, VfsError, VfsPath, VfsResult, WriteMode};

/// Що з'явиться на місці імені (TA-1.1): від цього залежить, чи провайдер
/// цілі взагалі вміє це створити.
#[derive(Clone, Copy)]
pub(crate) enum Made {
    /// Вміст файла: пишеться в наявну ціль (FL-2.6).
    Content,
    Symlink,
    /// FIFO, сокет чи пристрій: тип і номер.
    Special { file_type: FileType, rdev: u64 },
    /// Перейменування верхнього запису Move.
    Rename,
}

/// Чи за іменем лежить файл, який записав цей пункт (IT-1.3, TA-3.2).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Own {
    No,
    /// Файла до запису не було: його створила сама операція.
    Created,
    /// Наявний файл переписано.
    Overwritten,
}

/// Що лежить за іменем після невдалого пункту (TA-3.1).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Leftover {
    None,
    /// Свій недописаний файл: питання «Incomplete file was retrieved».
    Own,
    /// Дописано до наявного (Append, Reget): розмір цілі до дописування.
    Appended(u64),
}

pub(crate) struct ItemTarget {
    name: VfsPath,
    made: Made,
    /// Вирішено замінити ім'я (Move між ФС): ім'я геть перед записом цього
    /// пункту, а не наперед для всіх (IT-1.4, R-02).
    unlink: bool,
    /// Рішення пункту застало ім'я зайнятим.
    existing: bool,
    /// Розмір наявної цілі на рішенні: від нього рахується дописане (R-272).
    size_before: u64,
    own: Own,
    appended: Option<u64>,
}

impl ItemTarget {
    pub(crate) fn new(name: &VfsPath, made: Made, unlink: bool) -> Self {
        Self { name: name.clone(), made, unlink, existing: false, size_before: 0, own: Own::No, appended: None }
    }

    /// Здатність (TA-1.2): чи провайдер цілі вміє створити такий запис.
    /// Питається до рішення про наявну ціль; ціль в архіві чи документі
    /// відмовляє раніше (`prepare_target`, відмова Pult), тож решта видів —
    /// так.
    pub(crate) fn able(&self) -> VfsResult<()> {
        let Made::Special { file_type, rdev } = self.made else { return Ok(()) };
        if !mc_vfs::caps(&self.name).special {
            return Err(VfsError::Unsupported);
        }
        // Номер 0:0 — джерело номерів не знає (SFTP, R-441): `mknod` з нулями
        // дав би хибний вузол.
        if matches!(file_type, FileType::CharDev | FileType::BlockDev) && rdev == 0 {
            return Err(VfsError::Io("Unknown device number".into()));
        }
        Ok(())
    }

    /// Рішення пункту про наявну ціль: її метадані, якщо ім'я зайняте.
    pub(crate) fn decided(&mut self, existing: Option<&Meta>) {
        self.existing = existing.is_some();
        self.size_before = existing.map_or(0, |meta| meta.size);
    }

    /// Ім'я зайняте, хоч рішення його не бачило: бите посилання, за яким
    /// рішення дивилось (жорсткий лінк, IT-1.2).
    pub(crate) fn occupied(&mut self) {
        self.existing = true;
    }

    /// Ім'я геть перед створенням (TA-1.2) — єдиний спосіб прибрати ціль:
    /// позначка `unlink` чи зайняте ім'я під запис, що займає саме ім'я
    /// (`takes_name`: симлінк, спецфайл, жорсткий лінк, перейменування).
    /// Вміст файла пише в наявну ціль, тож для нього — лише `unlink`. Доки
    /// здатність не підтверджено, ім'я не зникає. Імені вже нема — готово.
    pub(crate) async fn make_room(&mut self, takes_name: bool) -> VfsResult<()> {
        if !(self.unlink || takes_name && self.existing) {
            return Ok(());
        }
        self.able()?;
        match mc_vfs::remove_file(&self.name).await {
            Ok(()) | Err(VfsError::NotFound) => {}
            Err(err) => return Err(err),
        }
        self.unlink = false;
        self.existing = false;
        Ok(())
    }

    /// Запис цього пункту скінчився помилкою: ціль, яку він відкрив способом
    /// `Create` чи `Replace`, — своя до кінця пункту, хоч би якою була
    /// наступна помилка (TA-3.1, R-26); дописування — запам'ятати, скільки
    /// було.
    pub(crate) fn failed(&mut self, how: WriteMode, err: &TransferError) {
        if err.target == mc_vfs::TargetState::Untouched {
            return;
        }
        match how {
            WriteMode::Create | WriteMode::Replace if self.own == Own::No => {
                self.own = if self.existing { Own::Overwritten } else { Own::Created };
            }
            WriteMode::Create | WriteMode::Replace => {}
            WriteMode::Append | WriteMode::Resume => self.appended = Some(err.appended.map_or(self.size_before, |anchor| anchor.size)),
        }
    }

    /// Дописаний шматок знято перед повтором Append (R-01).
    pub(crate) fn undone(&mut self) {
        self.appended = None;
    }

    /// Спосіб запису для повтору (TA-3.2). Свій створений файл — геть і
    /// наново тим самим способом: повтор не залежить від права писати в
    /// нього. Не видалився — `Replace` над ним, а не питання про зайняте
    /// ім'я (IT-1.3, R-06). Переписаний наявний — `Replace`.
    pub(crate) async fn retry(&mut self, how: WriteMode) -> WriteMode {
        match self.own {
            Own::Created if self.remove_written().await.is_ok() => {
                self.own = Own::No;
                how
            }
            Own::Created | Own::Overwritten if how == WriteMode::Create => WriteMode::Replace,
            _ => how,
        }
    }

    /// Що лежить за іменем після невдалого пункту (TA-3.1).
    pub(crate) fn leftover(&self) -> Leftover {
        match (self.own, self.appended) {
            (Own::Created | Own::Overwritten, _) => Leftover::Own,
            (Own::No, Some(before)) => Leftover::Appended(before),
            (Own::No, None) => Leftover::None,
        }
    }

    /// Недописаний файл геть (IT-3.1, R-21): файл, у який писали, — ім'я,
    /// розв'язане через посилання (IT-1.2), а посилання лишається
    /// посиланням. Файла нема — видаляти нічого; інший збій розв'язання —
    /// збій видалення, а не саме ім'я замість файла (TA-3.3, N-03).
    pub(crate) async fn remove_written(&self) -> VfsResult<()> {
        let written = match mc_vfs::canonicalize(&self.name).await {
            Ok(written) => written,
            Err(VfsError::NotFound) => return Ok(()),
            Err(err) => return Err(err),
        };
        match mc_vfs::remove_file(&written).await {
            Ok(()) | Err(VfsError::NotFound) => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// Що створила операція, на весь її час (TA-2.1).
#[derive(Default)]
pub(crate) struct Targets {
    /// Каталоги цілі, які створила ця операція (PT-6.18): їхні діти — нові
    /// цілі, як `new_dst` coreutils (`copy.c:1724`, `copy.c:420`).
    dirs: HashSet<VfsPath>,
    /// Цілі записів верхнього рівня, не каталоги, які створила операція:
    /// інший запис верхнього рівня їх не переписує (TA-2.2, R-25).
    tops: HashSet<VfsPath>,
}

impl Targets {
    /// Ціль лежить у каталозі, який створила ця операція (PT-6.18).
    pub(crate) fn fresh(&self, target: &VfsPath) -> bool {
        !self.dirs.is_empty() && target.parent().is_some_and(|dir| self.dirs.contains(&dir))
    }

    pub(crate) fn dir_created(&mut self, dir: &VfsPath) {
        self.dirs.insert(dir.clone());
    }

    /// Запис верхнього рівня створив ціль `target` (не каталог).
    pub(crate) fn top_created(&mut self, target: &VfsPath) {
        self.tops.insert(target.clone());
    }

    /// Ціль створила ця операція для запису верхнього рівня (TA-2.2).
    pub(crate) fn just_created(&self, target: &VfsPath) -> bool {
        self.tops.contains(target)
    }
}

#[cfg(test)]
mod tests {
    // Тест готує файли прямим записом (bigjob place-io OP-1.4).
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn local(path: &std::path::Path) -> VfsPath {
        VfsPath::Local(path.to_path_buf())
    }

    fn meta(path: &std::path::Path) -> Meta {
        futures::executor::block_on(mc_vfs::metadata(&local(path), false)).unwrap()
    }

    fn broke(target: mc_vfs::TargetState) -> TransferError {
        TransferError { step: mc_vfs::Step::WriteTarget, error: VfsError::Io("x".into()), target, appended: None }
    }

    #[test]
    fn спецфайл_на_провайдері_без_mknod_не_прибирає_імені() {
        let server = mc_vfs::Server::parse("u@h").unwrap();
        let sftp = VfsPath::Sftp { server, path: "/t/pipe".into() };
        let mut target = ItemTarget::new(&sftp, Made::Special { file_type: FileType::Fifo, rdev: 0 }, true);
        assert_eq!(target.able(), Err(VfsError::Unsupported));
        let made = futures::executor::block_on(target.make_room(true));
        assert_eq!(made, Err(VfsError::Unsupported), "здатність — перш ніж ім'я зникне");
    }

    #[test]
    fn пристрій_без_номера_не_створюється() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("dev"), b"old").unwrap();
        let mut target = ItemTarget::new(&local(&dir.path().join("dev")), Made::Special { file_type: FileType::CharDev, rdev: 0 }, false);
        assert!(target.able().is_err());
        target.decided(Some(&meta(&dir.path().join("dev"))));
        assert!(futures::executor::block_on(target.make_room(true)).is_err());
        assert_eq!(std::fs::read(dir.path().join("dev")).unwrap(), b"old", "ціль ціла");
        let fifo = ItemTarget::new(&local(&dir.path().join("p")), Made::Special { file_type: FileType::Fifo, rdev: 0 }, false);
        assert!(fifo.able().is_ok(), "FIFO номера не має");
    }

    #[test]
    fn своя_ціль_лишається_своєю_після_помилки_до_відкриття() {
        let dir = tempfile::tempdir().unwrap();
        let mut target = ItemTarget::new(&local(&dir.path().join("f")), Made::Content, false);
        target.decided(None);
        target.failed(WriteMode::Create, &broke(mc_vfs::TargetState::Incomplete));
        target.failed(WriteMode::Replace, &broke(mc_vfs::TargetState::Untouched));
        assert_eq!(target.leftover(), Leftover::Own);
        let mut fresh = ItemTarget::new(&local(&dir.path().join("g")), Made::Content, false);
        fresh.failed(WriteMode::Create, &broke(mc_vfs::TargetState::Untouched));
        assert_eq!(fresh.leftover(), Leftover::None, "ціль не відкривалась — питати нема про що");
    }

    #[test]
    fn повтор_над_своїм_файлом_лише_для_читання_створює_наново() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"half").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let mut target = ItemTarget::new(&local(&path), Made::Content, false);
        target.decided(None);
        target.failed(WriteMode::Create, &broke(mc_vfs::TargetState::Incomplete));
        let how = futures::executor::block_on(target.retry(WriteMode::Create));
        assert_eq!(how, WriteMode::Create);
        assert!(!path.exists(), "свій півфайл прибрано");
        assert_eq!(target.leftover(), Leftover::None);
    }

    #[test]
    fn переписаний_наявний_повторюється_заміною() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"half").unwrap();
        let mut target = ItemTarget::new(&local(&path), Made::Content, false);
        target.decided(Some(&meta(&path)));
        target.failed(WriteMode::Replace, &broke(mc_vfs::TargetState::Incomplete));
        assert_eq!(futures::executor::block_on(target.retry(WriteMode::Replace)), WriteMode::Replace);
        assert!(path.exists(), "чужий файл не видаляється");
    }

    #[test]
    fn видалення_недописаного_без_файла_не_чіпає_посилання() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("gone"), &link).unwrap();
        let target = ItemTarget::new(&local(&link), Made::Content, false);
        assert_eq!(futures::executor::block_on(target.remove_written()), Ok(()));
        assert!(std::fs::symlink_metadata(&link).is_ok(), "посилання лишилось");
    }

    #[test]
    fn вміст_файла_не_прибирає_наявної_цілі_без_unlink() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"old").unwrap();
        let mut target = ItemTarget::new(&local(&path), Made::Content, false);
        target.decided(Some(&meta(&path)));
        futures::executor::block_on(target.make_room(false)).unwrap();
        assert!(path.exists());
        futures::executor::block_on(target.make_room(true)).unwrap();
        assert!(!path.exists(), "жорсткий лінк займає ім'я");
    }

    #[test]
    fn таблиця_створеного() {
        let mut targets = Targets::default();
        let dir = local(std::path::Path::new("/t/d"));
        assert!(!targets.fresh(&dir.join("f")));
        targets.dir_created(&dir);
        assert!(targets.fresh(&dir.join("f")));
        let file = local(std::path::Path::new("/t/Example.md"));
        assert!(!targets.just_created(&file));
        targets.top_created(&file);
        assert!(targets.just_created(&file));
    }
}
