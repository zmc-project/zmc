//! Opsbox на іншому хості (doc/SPEC-zmc.md §30 розділ 9): системним `ssh`
//! (`mc_vfs::ssh`) Pult перевіряє й за потреби ставить на хост Opsbox своєї
//! версії (P-9.3), піднімає його і з'єднується з його сокетом, прокинутим
//! сюди (P-9.2).

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::LocalBoxFuture;
use mc_vfs::ssh::{Ran, Ssh};

use crate::socket::{self, Knock};
use crate::{Connection, Driver};

/// Хост вийшов з `uname -m` з кодом 0, але архітектури не назвав.
const NO_ARCH: &str = "The host did not report its architecture";
/// Установка Opsbox на хост не вдалась (PT-7.10).
const INSTALL_FAILED: &str = "Cannot install the host process";

/// Бінарник Opsbox для архітектури хоста: у пакеті —
/// `/usr/lib/zmc/opsbox/<арх>/` (Pult у `/usr/bin`), у дереві збірки —
/// статична збірка під musl (P-7.1).
fn opsbox_binary(arch: &str) -> Option<PathBuf> {
    let exe = mc_paths::install::exe()?;
    let dir = exe.parent()?;
    // Табір, поставлений на хост (`ops://`, P-14.2): бінарники — свої, того
    // самого каталогу версії, якщо архітектура та сама.
    if exe.file_name().is_some_and(|name| name == "zmc-opsbox") && arch == std::env::consts::ARCH && mc_paths::install::placed_dir().is_some() {
        return Some(exe);
    }
    let packaged = dir.parent()?.join("lib/zmc/opsbox").join(arch).join("zmc-opsbox");
    if packaged.is_file() {
        return Some(packaged);
    }
    let profile = dir.file_name()?;
    let target = dir.parent()?;
    let built = target.join(format!("{arch}-unknown-linux-musl")).join(profile).join("zmc-opsbox");
    built.is_file().then_some(built)
}

/// `zmc-cmd` тієї самої архітектури поруч з Opsbox: скрипти й команди
/// користувача на хості звертаються ним до сесії (P-6.7, DR-116).
fn cmd_binary(opsbox: &Path) -> Option<PathBuf> {
    let path = opsbox.with_file_name("zmc-cmd");
    path.is_file().then_some(path)
}

/// Скрипт переносу chats Claude Code (SPEC §31 CS-7.2): на
/// хості він лежить поруч з Opsbox. Тут — поруч із бінарником (табір у
/// каталозі версії на хості ставить на інший хост той самий набір, P-14.2),
/// з пакета (`../share/zmc/` від бінарника), без пакета — із сирців.
fn claude_move_script() -> Option<PathBuf> {
    let found = mc_paths::install::data("claude-move", concat!(env!("CARGO_MANIFEST_DIR"), "/../mc_agent/assets/claude-move"));
    found.is_file().then_some(found)
}

/// Помічники правил `mc.ext.ini` (`ext.d`): ставляться на хост поруч з
/// Opsbox, бо дії правил виконуються там (codeReview261006 #17). Тут —
/// поруч із бінарником (каталог версії на хості), з пакета, без пакета — із
/// сирців.
fn ext_helpers() -> Vec<(PathBuf, String)> {
    let dir = mc_paths::install::data("ext.d", concat!(env!("CARGO_MANIFEST_DIR"), "/../mc_ext/assets/ext.d"));
    let mut files: Vec<(PathBuf, String)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| (entry.path(), entry.file_name().to_string_lossy().into_owned()))
        .collect();
    files.sort();
    files
}

/// Версія на хості: версія пакета й відбиток бінарників — інша збірка ляже
/// поряд, а не поверх тієї, що працює (P-5.5). Відбиток — тих файлів, що
/// стоять на диску зараз: оновлення пакета міняє їх за тими самими шляхами,
/// поки вікно живе (R-32). Рахується він у пулі потоків, а не на потоці
/// вікна, і наново — лише коли файл інший (пристрій, inode, час зміни,
/// розмір).
async fn version(binaries: Vec<PathBuf>) -> std::io::Result<String> {
    type Key = Vec<(PathBuf, u64, u64, i64, u64)>;
    static KNOWN: std::sync::Mutex<Vec<(Key, String)>> = std::sync::Mutex::new(Vec::new());
    let key: Key = {
        use std::os::unix::fs::MetadataExt as _;
        binaries
            .iter()
            .map(|path| std::fs::metadata(path).map(|meta| (path.clone(), meta.dev(), meta.ino(), meta.mtime(), meta.len())))
            .collect::<std::io::Result<_>>()?
    };
    if let Some(known) = KNOWN.lock().ok().and_then(|known| known.iter().find(|(known, _)| *known == key).map(|(_, v)| v.clone())) {
        return Ok(known);
    }
    let version = smol::unblock(move || {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for binary in &binaries {
            for byte in &std::fs::read(binary)? {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        std::io::Result::Ok(format!("{}-{:08x}", mc_proto::BUILD, hash as u32))
    })
    .await?;
    if let Ok(mut known) = KNOWN.lock() {
        known.push((key, version.clone()));
    }
    Ok(version)
}

/// Команди на хості: `ssh`, а в тестах — готові відповіді чи `sh` цієї машини.
trait Exec {
    /// Команда цілком; `sent` — скільки байтів вводу ще взяв канал.
    fn run<'a>(&'a self, command: &'a str, input: Option<Vec<u8>>, sent: &'a dyn Fn(usize)) -> LocalBoxFuture<'a, std::io::Result<Ran>>;
}

impl Exec for Ssh {
    fn run<'a>(&'a self, command: &'a str, input: Option<Vec<u8>>, sent: &'a dyn Fn(usize)) -> LocalBoxFuture<'a, std::io::Result<Ran>> {
        Box::pin(Ssh::run(self, command, input, sent))
    }
}

/// Крок з'єднання з хостом, який видно людині (P-9.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Ставиться Opsbox: скільки відсотків уже пішло.
    Installing(usize),
    /// Стоїть: лишається підняти його.
    Installed,
}

/// Скільки чекати привітання Opsbox з іншого хоста: дорога — мережа.
const REMOTE_KNOCK: Duration = Duration::from_secs(20);

/// Opsbox на хості за відкритим з'єднанням `ssh` (P-9.2): установка, запуск,
/// прокинутий сокет, вхід по сесію `resume`. Помилка — текст для людини (з
/// stderr команди); `step` — хід для неї ж.
pub async fn connect(ssh: &Ssh, resume: Option<u64>, step: &dyn Fn(Step)) -> Result<(Connection, Driver), String> {
    let dir = placed(ssh, step).await?;
    let ensure = format!("exec \"{dir}/zmc-opsbox\" {}", socket::ensure_args(resume).join(" "));
    // Удруге — для Opsbox, що саме виходив без сесій, коли `ensure` його
    // застав.
    for _ in 0..2 {
        let out = ssh.run(&ensure, None, |_| {}).await.map_err(|err| err.to_string())?.output().map_err(|failure| failure.to_string())?;
        let local = ssh.forward(String::from_utf8_lossy(&out).trim()).await?;
        if let Knock::Same(stream) | Knock::Other(stream) = socket::knock(&local, REMOTE_KNOCK).await {
            return Ok(socket::connection(socket::enter(stream, resume).await.map_err(|err| err.to_string())?));
        }
    }
    Err(NOT_FORWARDED.into())
}

/// `ssh` працює, Opsbox на хості піднято, а його сокет крізь `ssh` мовчить.
const NOT_FORWARDED: &str = "The host process runs, but its socket does not answer through ssh.\nThe SSH server has to allow the forwarding of Unix sockets (AllowStreamLocalForwarding).";

/// Каталог Opsbox цієї версії на хості; нема — ставиться (P-9.3).
async fn placed(exec: &dyn Exec, step: &dyn Fn(Step)) -> Result<String, String> {
    // Архітектура й чи стоїть Opsbox цієї версії (P-9.3). Версію знаємо,
    // лише знаючи архітектуру: спершу `uname -m`.
    // Не відповів хост (вкладений `ssh` не підключився) — його ж словами;
    // stderr порожній (обрив) — причиною кінця (PT-7.10). Код 0 без виводу —
    // своя причина, а не «exited with code 0» (CE-2.2, R-335).
    let out = exec.run("uname -m", None, &|_| {}).await.map_err(|err| err.to_string())?.output().map_err(|failure| failure.to_string())?;
    let arch = String::from_utf8_lossy(&out).trim().to_string();
    if arch.is_empty() {
        return Err(NO_ARCH.into());
    }
    let binary = opsbox_binary(&arch).ok_or_else(|| format!("There is no host process for {arch} machines"))?;
    let cmd = cmd_binary(&binary);
    let script = claude_move_script();
    let helpers = ext_helpers();
    let mut binaries = vec![binary.clone()];
    binaries.extend(cmd.clone());
    binaries.extend(script.clone());
    binaries.extend(helpers.iter().map(|(path, _)| path.clone()));
    let version = version(binaries).await.map_err(|err| err.to_string())?;
    let dir = format!("$HOME/.local/share/zmc/opsbox/{version}");
    // Перевірка виходить з кодом 0 і тоді, коли Opsbox нема: що ставити
    // треба, каже лише вивід, а обрив чи відмова `ssh` — не «нема» (CE-2.2,
    // R-409, R-413).
    let check = format!("test -x \"{dir}/zmc-opsbox\" && echo present || echo absent");
    let out = exec.run(&check, None, &|_| {}).await.map_err(|err| err.to_string())?.output().map_err(|failure| failure.to_string())?;
    if !String::from_utf8_lossy(&out).contains("present") {
        // Opsbox — останнім: перевірка дивиться саме на нього.
        let files = cmd
            .into_iter()
            .map(|cmd| (cmd, "zmc-cmd".to_string()))
            .chain(script.into_iter().map(|script| (script, "claude-move".to_string())))
            .chain(helpers.into_iter().map(|(path, name)| (path, format!("ext.d/{name}"))))
            .chain([(binary, "zmc-opsbox".to_string())])
            .collect();
        install(exec, &dir, files, step).await?;
        step(Step::Installed);
    }
    Ok(dir)
}

/// Файли каталогу версії `dir` — на хост, по черзі, стиснутими (P-9.3).
async fn install(exec: &dyn Exec, dir: &str, files: Vec<(PathBuf, String)>, step: &dyn Fn(Step)) -> Result<(), String> {
    step(Step::Installing(0));
    let files = smol::unblock(move || files.into_iter().map(|(source, name)| Packed::read(&source, name)).collect::<std::io::Result<Vec<_>>>())
        .await
        .map_err(|err| err.to_string())?;
    let total = files.iter().map(|file| file.gzip.len()).sum::<usize>().max(1);
    let done = std::cell::Cell::new(0);
    let sent = |bytes: usize| {
        done.set(done.get() + bytes);
        step(Step::Installing(done.get() * 100 / total));
    };
    for Packed { name, size, gzip } in files {
        // Розпаковування падає на обірваному вводі; на місце стає лише файл
        // тієї довжини, яку послано (R-19), а недописаний прибирається.
        let install = format!(
            "set -e; d=\"{dir}\"; mkdir -p \"$d/ext.d\"; t=\"$d/{name}.$$.tmp\"; trap 'rm -f \"$t\"' EXIT; gzip -dc > \"$t\"; test \"$(wc -c < \"$t\")\" -eq {size}; chmod 755 \"$t\"; mv -f \"$t\" \"$d/{name}\""
        );
        // Збій запиту `exec` і збій команди — тексти PT-7.10 (R-413).
        let ran = exec.run(&install, Some(gzip), &sent).await.map_err(|err| format!("{INSTALL_FAILED}: {err}"))?;
        if let Err(failure) = ran.output() {
            return Err(if failure.said { format!("{INSTALL_FAILED}\n{failure}") } else { format!("{INSTALL_FAILED}: {failure}") });
        }
    }
    Ok(())
}

/// Файл для хоста: його місце в каталозі версії, довжина і стиснутий вміст.
struct Packed {
    name: String,
    size: usize,
    gzip: Vec<u8>,
}

impl Packed {
    fn read(source: &Path, name: String) -> std::io::Result<Self> {
        use futures::AsyncReadExt as _;
        let bytes = std::fs::read(source)?;
        let mut gzip = Vec::new();
        // Найшвидше стиснення: сильніше виграло б десяту частину розміру, а
        // тривало б довше, ніж передача цієї частини.
        let mut encoder = async_compression::futures::bufread::GzipEncoder::with_quality(bytes.as_slice(), async_compression::Level::Fastest);
        smol::block_on(encoder.read_to_end(&mut gzip))?;
        Ok(Self { name, size: bytes.len(), gzip })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn ran(stdout: &[u8], stderr: &[u8], code: i32) -> Ran {
        Ran { stdout: stdout.to_vec(), stderr: stderr.to_vec(), code }
    }

    /// Команди на хості з готовими відповідями.
    struct Canned(RefCell<Vec<Ran>>);

    impl Exec for Canned {
        fn run<'a>(&'a self, _: &'a str, _: Option<Vec<u8>>, _: &'a dyn Fn(usize)) -> LocalBoxFuture<'a, std::io::Result<Ran>> {
            let next = self.0.borrow_mut().remove(0);
            Box::pin(async move { Ok(next) })
        }
    }

    /// Команди — справжнім `sh` цієї машини; ввід обривається за `cut` байтів.
    struct Here {
        cut: Option<usize>,
    }

    impl Exec for Here {
        fn run<'a>(&'a self, command: &'a str, input: Option<Vec<u8>>, sent: &'a dyn Fn(usize)) -> LocalBoxFuture<'a, std::io::Result<Ran>> {
            use std::io::Write as _;
            Box::pin(async move {
                let piped = std::process::Stdio::piped;
                let mut child = std::process::Command::new("sh").args(["-c", command]).stdin(piped()).stdout(piped()).stderr(piped()).spawn().unwrap();
                let input = input.unwrap_or_default();
                let input = input.get(..self.cut.unwrap_or(input.len())).unwrap_or(&input);
                let _ = child.stdin.take().unwrap().write_all(input);
                sent(input.len());
                let out = child.wait_with_output().unwrap();
                Ok(ran(&out.stdout, &out.stderr, out.status.code().unwrap()))
            })
        }
    }

    /// P-9.3: файли доходять цілими й виконуваними, хід іде до 100, а
    /// обірваний на місце не стає і сміття не лишає.
    #[test]
    #[allow(clippy::disallowed_methods)] // файли тесту
    fn установка_стиснутим() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("zmc-install-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let bytes: Vec<u8> = (0..300_000u32).flat_map(|n| n.to_le_bytes()).collect();
        std::fs::write(root.join("a"), &bytes).unwrap();
        std::fs::write(root.join("b"), b"").unwrap();
        let files = || vec![(root.join("b"), "ext.d/b.sh".to_string()), (root.join("a"), "zmc-opsbox".to_string())];
        let steps = RefCell::new(Vec::new());
        let to = |dir: &str| root.join(dir).display().to_string();
        let put = |here: Here, dir: &str| futures::executor::block_on(install(&here, &to(dir), files(), &|step| steps.borrow_mut().push(step)));
        assert_eq!(put(Here { cut: None }, "whole"), Ok(()));
        assert_eq!(std::fs::read(root.join("whole/zmc-opsbox")).unwrap(), bytes);
        assert_eq!(std::fs::metadata(root.join("whole/ext.d/b.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!((steps.borrow().first(), steps.borrow().last()), (Some(&Step::Installing(0)), Some(&Step::Installing(100))));
        assert!(put(Here { cut: Some(1000) }, "cut").unwrap_err().starts_with(INSTALL_FAILED));
        assert_eq!(std::fs::read_dir(root.join("cut")).unwrap().filter(|entry| entry.as_ref().unwrap().path().is_file()).count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// CE-2.2, R-335: `uname -m` з кодом 0 без виводу — своя причина, а
    /// обрив на ньому — причина обриву.
    #[test]
    fn архітектура_хоста() {
        let attach = |answer: Ran| futures::executor::block_on(placed(&Canned(RefCell::new(vec![answer])), &|_| {})).err();
        assert_eq!(attach(ran(b"\n", b"", 0)).as_deref(), Some(NO_ARCH));
        assert_eq!(attach(ran(b"", b"", 255)).as_deref(), Some("the connection was lost"));
    }
}
