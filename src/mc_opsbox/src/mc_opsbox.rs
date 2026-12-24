//! Opsbox — процес без графіки, що тримає стан сесій облікового запису й робить
//! усе, що потребує хоста (doc/SPEC-zmc.md §30, розділи 3–5).
//!
//! `zmc-opsbox serve` слухає сокет облікового запису й обслуговує Pult
//! протоколом Cap'n Proto; `zmc-opsbox ensure` запускає його, якщо Opsbox
//! ще нема (P-4.5).

mod bashcomplete;
mod commands;
mod docs;
mod filepos;
mod hub;
mod input;
mod journal;
mod copies;
mod dir;
mod filter;
mod listing;
mod objects;
mod ops;
mod panelize;
mod pathinfo;
mod parent;
mod persist;
pub mod paths;
mod progs;
mod records;
mod runlog;
mod runenv;
mod runner;
mod screen;
mod server;
mod files_cap;
mod node;
mod panel_cap;
mod viewer_cap;
mod documents_cap;
mod operations_cap;
mod launch_cap;
mod vfs_cap;
mod history_cap;
mod claude_cap;
mod valise_cap;
mod session;
mod shell;
mod slot;
mod vfs_calls;
mod view;
mod ops_client;
mod valise;
mod watch;


use std::path::{Path, PathBuf};

use mc_session::socket::{Knock, LOCAL_KNOCK, knock};

/// `serve`: один Opsbox на обліковий запис (P-4.3, P-4.6). Нас запускає
/// `ensure`, коли сокет не відповів чи відповів Opsbox іншої збірки (P-5.5):
/// місце займає цей процес, а попередника, якщо він ще живий, — геть, до
/// того як піднімати сесії з диска.
pub fn serve() -> anyhow::Result<()> {
    // Журнал — stderr, який `ensure` відкрив на `opsbox.log` (P-4.4).
    mc_paths::append::install_logger();
    if let Ok(log) = paths::log() {
        mc_paths::append::keep(log);
    }
    let socket = paths::socket();
    let pid_file = paths::pid_file();
    std::fs::create_dir_all(paths::state_dir())?;
    stop_predecessor(&pid_file);
    // Сокет лишився від попередника: той уже не живе. Прибирати потім
    // можна лише свій (archReview261122 П5).
    let (socket, listener) = mc_paths::instance::OwnedSocket::bind(&socket)?;
    mc_paths::atomic::write_atomic(&pid_file, format!("{}\n", std::process::id()).as_bytes())?;
    prune_versions();
    runenv::scrub_process();
    cmd_on_path();
    ext_helpers_env();
    paths::clear_shells();
    // Службові файли живих Shells і Runs — під замком, доки Opsbox живий:
    // інакше systemd-tmpfiles прибрав би їх з `/tmp` за віком (R-32).
    let _held = paths::hold_shells();
    // `ops://` — через Opsbox хоста, з'єднанням цього табору (P-14).
    mc_vfs::ops::install(Box::new(ops_client::backend().clone()));
    // Сокет прибирає сам цикл (`server::run`), щойно Opsbox більше не потрібен.
    let result = server::run(listener, socket);
    // Місце вільне: pid більше нікого не називає.
    let _ = std::fs::remove_file(&pid_file);
    ops_client::shutdown();
    result
}

/// Попередник із pid-файла живий, а його сокет не відповів чи відповів
/// іншою збіркою (інакше `ensure` нас не запустив би, P-5.5): `SIGTERM` і
/// чекання кінця — сесії він уже записав (EK-5.3); не вийшов за 3 с —
/// `SIGKILL` (P-4.6).
fn stop_predecessor(pid_file: &Path) {
    let Some(pid) = std::fs::read_to_string(pid_file).ok().and_then(|text| text.trim().parse::<libc::pid_t>().ok()) else {
        return;
    };
    // 0 і від'ємні — група й «усі процеси», а не попередник.
    if pid <= 0 || pid as u32 == std::process::id() {
        return;
    }
    // Pid-файл лише називає процес: після перезавантаження Opsbox його не
    // прибрав, а той самий номер міг дістатися будь-якому процесу людини.
    // Попередник — той, хто й досі `zmc-opsbox serve`.
    let alive = || is_opsbox_serve(pid);
    for (signal, wait) in [(libc::SIGTERM, 3000), (libc::SIGKILL, 2000)] {
        if !alive() {
            return;
        }
        log::warn!("opsbox: попередник {pid} не відповідає на сокеті чи іншої збірки — сигнал {signal}");
        // SAFETY: як вище.
        unsafe { libc::kill(pid, signal) };
        let start = std::time::Instant::now();
        while alive() && start.elapsed() < std::time::Duration::from_millis(wait) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Процес `pid` живий і це `zmc-opsbox serve` — з пакета чи з каталогу
/// версії на хості, зокрема після оновлення, коли файл бінарника вже
/// замінено: `cmdline` лишається тим, з яким процес стартував.
fn is_opsbox_serve(pid: libc::pid_t) -> bool {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let mut args = cmdline.split(|byte| *byte == 0);
    let program = args.next().unwrap_or_default();
    let name = program.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    name == b"zmc-opsbox" && args.next() == Some(b"serve".as_slice())
}

/// Старі версії, які Pult ставив на хост (`~/.local/share/zmc/opsbox/<версія>/`,
/// P-9.3): лишаються дві найновіші, своя й ті, що зараз працюють. Opsbox з
/// пакета (не з цього каталогу) нічого не чіпає.
fn prune_versions() {
    let (Some(own), Some(root)) = (mc_paths::install::placed_dir(), mc_paths::install::placed_root()) else { return };
    let Ok(entries) = std::fs::read_dir(&root) else { return };
    let mut versions: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| {
            let time = entry.metadata().and_then(|meta| meta.modified()).unwrap_or(std::time::UNIX_EPOCH);
            (time, entry.path())
        })
        .collect();
    versions.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    // Бінарники живих процесів людини.
    let running: Vec<std::path::PathBuf> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path().join("exe")).ok())
        .collect();
    for (_, dir) in versions.into_iter().skip(2) {
        if dir == own || running.iter().any(|exe| exe.starts_with(&dir)) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Каталог версії Opsbox, поставленого Pult, з `zmc-cmd` (DR-116); Opsbox з
/// пакета — `None`. Його ставить попереду ще й Run після знімка Parent
/// (`ZMC_CMD_DIR`, R-102).
pub fn cmd_dir() -> Option<std::path::PathBuf> {
    let dir = mc_paths::install::placed_dir()?;
    dir.join("zmc-cmd").is_file().then_some(dir)
}

/// Opsbox, поставлений Pult на хост, лежить поруч із `zmc-cmd` у каталозі
/// версії, якого нема в `PATH`: каталог — першим у `PATH` shells і запусків
/// (DR-116). Opsbox з пакета не чіпає нічого — `zmc-cmd` там у `/usr/bin`.
/// Правило діє завжди (RE-6.1): і в Opsbox з пакета порожні елементи `PATH`
/// викидаються (R-181).
fn cmd_on_path() {
    let dir = cmd_dir();
    let path = mc_paths::searchpath::prepend(dir.as_slice(), std::env::var_os("PATH").as_deref());
    // SAFETY: до запуску потоків RPC — інших потоків, що читають оточення, ще нема.
    unsafe { std::env::set_var("PATH", path) };
}

/// Помічники правил `mc.ext.ini` (`ext.d`) цього хоста — у `ZMC_EXT_D`:
/// дії правил виконуються тут, а шлях помічників Pult на віддаленому таборі
/// нічого не значить (codeReview261006 #17). Каталог версії, поставленої
/// Pult, — `ext.d` поруч; з пакета — `../share/zmc/ext.d`.
fn ext_helpers_env() {
    if let Some(found) = mc_paths::install::data_installed("ext.d").filter(|dir| dir.is_dir()) {
        // SAFETY: до запуску потоків RPC — інших потоків, що читають оточення, ще нема.
        unsafe { std::env::set_var("ZMC_EXT_D", found) };
    }
}

/// Чи запускати `serve` своєї збірки за тим, що відповів сокет (P-5.5,
/// P-4.6, WB-4.1). Opsbox іншої збірки заміщає лише нова сесія для Pult
/// збірки самого бінарника (`build`) — інакше вікно старої збірки після
/// оновлення пакета вбило б процеси всіх вікон, а саме отримало б відмову
/// (R-28); своя сесія після обриву (P-5.8) приходить без `build` і не
/// заміщає ніколи. Сокет мовчить — заміщати нема кого.
fn starts(heard: &Knock, build: Option<&str>) -> bool {
    match heard {
        Knock::Same(_) => false,
        Knock::Other(_) => build == Some(mc_proto::BUILD),
        Knock::Silent => true,
    }
}

/// `ensure`: Opsbox облікового запису працює, і ось його сокет. Запуск —
/// `exe serve` від'єднаним і чекання на сокет до 10 с (P-4.5, P-4.6).
pub fn ensure(exe: &Path, build: Option<&str>) -> anyhow::Result<PathBuf> {
    let socket = paths::socket();
    smol::block_on(async {
        if starts(&knock(&socket, LOCAL_KNOCK).await, build) {
            start_serve(exe)?;
            wait_for(&socket).await?;
        }
        anyhow::Ok(())
    })?;
    Ok(socket)
}

fn start_serve(exe: &Path) -> anyhow::Result<()> {
    let log = mc_paths::append::open(&paths::log()?)?;
    let mut command = std::process::Command::new(exe);
    // Робочий каталог — `/`: Opsbox живе днями й не має тримати теку, з якої
    // людина запустила `zmc` (флешку не відмонтуєш, R-104).
    command
        .arg("serve")
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log);
    mc_paths::process::spawn_detached(&mut command)?;
    Ok(())
}

/// Opsbox цієї збірки, якого щойно запущено: попередник іще може відповідати
/// на сокеті, доки `serve` його не зупинить (P-4.6).
async fn wait_for(socket: &Path) -> anyhow::Result<()> {
    let start = std::time::Instant::now();
    while !matches!(knock(socket, LOCAL_KNOCK).await, Knock::Same(_)) {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            anyhow::bail!("the host process did not start: {}", socket.display());
        }
        smol::Timer::after(std::time::Duration::from_millis(20)).await;
    }
    Ok(())
}

#[cfg(test)]
mod ensure_tests {
    use super::{Knock, starts};

    #[test]
    fn opsbox_іншої_збірки_заміщає_лише_pult_своєї_збірки() {
        let (stream, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let other = Knock::Other(smol::Async::new(stream).unwrap());
        assert!(starts(&other, Some(mc_proto::BUILD)));
        assert!(!starts(&other, Some("0.0.1-old")));
        assert!(!starts(&other, None), "своя сесія після обриву не заміщає");
    }

    #[test]
    fn мовчазний_сокет_запускає_serve() {
        for build in [Some("0.0.1-old"), Some(mc_proto::BUILD), None] {
            assert!(starts(&Knock::Silent, build));
        }
    }
}
