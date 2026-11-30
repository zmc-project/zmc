//! Opsbox — процес без графіки, що тримає стан сесій облікового запису й робить
//! усе, що потребує хоста (doc/SPEC-zmc.md §30, розділи 3–5).
//!
//! `zmc-opsbox serve` слухає сокет облікового запису й обслуговує Pult
//! протоколом Cap'n Proto; `zmc-opsbox attach [сесія]` з'єднує свій stdio з
//! цим сокетом і, якщо Opsbox ще нема, запускає його (P-4.5).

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


use std::io::{Read as _, Write as _};
use std::path::Path;

/// `serve`: один Opsbox на обліковий запис (P-4.3, P-4.6). Нас запускає
/// `attach`, коли сокет не відповів чи відповів Opsbox іншої збірки (P-5.5):
/// місце займає цей процес, а попередника, якщо він ще живий, — геть, до
/// того як піднімати сесії з диска.
pub fn serve() -> anyhow::Result<()> {
    let socket = paths::socket();
    let pid_file = paths::pid_file();
    std::fs::create_dir_all(paths::state_dir())?;
    stop_predecessor(&pid_file);
    // Сокет лишився від попередника: той уже не живе.
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    mc_paths::atomic::write_atomic(&pid_file, format!("{}\n", std::process::id()).as_bytes())?;
    prune_versions();
    runenv::scrub_process();
    cmd_on_path();
    ext_helpers_env();
    paths::clear_shells();
    // `ops://` — через Opsbox хоста, з'єднанням цього табору (P-14).
    mc_vfs::ops::install(Box::new(ops_client::backend().clone()));
    // Сокет прибирає сам цикл (`server::run`), щойно Opsbox більше не потрібен.
    let result = server::run(listener, &socket);
    // Місце вільне: pid більше нікого не називає.
    let _ = std::fs::remove_file(&pid_file);
    ops_client::shutdown();
    result
}

/// Попередник із pid-файла живий, а його сокет не відповів чи відповів
/// іншою збіркою (інакше `attach` нас не запустив би, P-5.5): `SIGTERM` і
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
    // SAFETY: `kill` без пам'яті; сигнал 0 лише перевіряє, чи процес є.
    let alive = || unsafe { libc::kill(pid, 0) } == 0;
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

/// Старі версії, які Pult ставив на хост (`~/.local/share/zmc/opsbox/<версія>/`,
/// P-9.3): лишаються дві найновіші, своя й ті, що зараз працюють. Opsbox з
/// пакета (не з цього каталогу) нічого не чіпає.
fn prune_versions() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(own) = exe.parent() else { return };
    let Some(root) = own.parent().filter(|root| root.ends_with(".local/share/zmc/opsbox")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else { return };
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

/// Opsbox, поставлений Pult на хост, лежить поруч із `zmc-cmd` у каталозі
/// версії, якого нема в `PATH`: каталог — першим у `PATH` shells і запусків
/// (DR-116). Opsbox з пакета не чіпає нічого — `zmc-cmd` там у `/usr/bin`.
fn cmd_on_path() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(dir) = exe.parent() else { return };
    let installed = dir.parent().is_some_and(|root| root.ends_with(".local/share/zmc/opsbox"));
    if !installed || !dir.join("zmc-cmd").is_file() {
        return;
    }
    let path = mc_paths::searchpath::prepend(&[dir.to_path_buf()], std::env::var_os("PATH").as_deref());
    // SAFETY: до запуску потоків RPC — інших потоків, що читають оточення, ще нема.
    unsafe { std::env::set_var("PATH", path) };
}

/// Помічники правил `mc.ext.ini` (`ext.d`) цього хоста — у `ZMC_EXT_D`:
/// дії правил виконуються тут, а шлях помічників Pult на віддаленому таборі
/// нічого не значить (codeReview261006 #17). Каталог версії, поставленої
/// Pult, — `ext.d` поруч; з пакета — `../share/zmc/ext.d`.
fn ext_helpers_env() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(dir) = exe.parent() else { return };
    let found = [dir.join("ext.d"), dir.join("../share/zmc/ext.d")].into_iter().find(|d| d.is_dir());
    if let Some(found) = found {
        // SAFETY: до запуску потоків RPC — інших потоків, що читають оточення, ще нема.
        unsafe { std::env::set_var("ZMC_EXT_D", found) };
    }
}

/// `attach`: stdio ↔ сокет Opsbox. Opsbox нема — запускає `exe serve`
/// від'єднаним і чекає на сокет до 10 с (P-4.5, P-4.6). Opsbox іншої збірки
/// для нової сесії — те саме, що Opsbox нема: `serve` цієї збірки займає
/// його місце (P-5.5). `resume` — номер сесії, до якої підключаються знову
/// (P-5.8): першим рядком у сокет, щоб Opsbox віддав з'єднання потоку цієї
/// сесії; її шукають у тому Opsbox, що є, — іншої збірки він сесії не дасть.
pub fn attach(exe: &Path, resume: Option<u64>) -> anyhow::Result<()> {
    let socket = paths::socket();
    let stream = match knock(&socket) {
        Knock::Same(stream) => stream,
        Knock::Other(stream) if resume.is_some() => stream,
        Knock::Other(_) | Knock::Silent => {
            start_serve(exe)?;
            wait_for(&socket)?
        }
    };
    let preamble = match resume {
        Some(id) => format!("{}{id}\n", mc_paths::ATTACH_RESUME),
        None => format!("{}\n", mc_paths::ATTACH_NEW),
    };
    (&stream).write_all(preamble.as_bytes())?;
    let mut from_socket = stream.try_clone()?;
    let mut to_socket = stream;
    // Pult → Opsbox; кінець stdin — половинне закриття сокета.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || to_socket.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to_socket.shutdown(std::net::Shutdown::Write);
    });
    // Opsbox → Pult; кінець сокета — кінець attach.
    let mut stdout = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = from_socket.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stdout.write_all(&buf[..n])?;
        stdout.flush()?;
    }
    Ok(())
}

fn start_serve(exe: &Path) -> anyhow::Result<()> {
    let log = mc_paths::append::open(&paths::log()?)?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log);
    mc_paths::process::spawn_detached(&mut command)?;
    Ok(())
}

/// Що відповів сокет Opsbox.
enum Knock {
    /// Opsbox цієї збірки.
    Same(std::os::unix::net::UnixStream),
    /// Opsbox іншої збірки (P-5.5).
    Other(std::os::unix::net::UnixStream),
    /// Сокета нема чи Opsbox не назвав збірки.
    Silent,
}

/// З'єднання з Opsbox і його перший рядок — збірка (P-5.5).
fn knock(socket: &Path) -> Knock {
    let Ok(stream) = std::os::unix::net::UnixStream::connect(socket) else {
        return Knock::Silent;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    // По байту: далі в сокеті вже RPC, і він — не наш.
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < 128 {
        match (&stream).read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            _ => return Knock::Silent,
        }
    }
    let _ = stream.set_read_timeout(None);
    match line.strip_prefix(mc_paths::OPSBOX_GREETING.as_bytes()) {
        Some(build) if build == mc_proto::BUILD.as_bytes() => Knock::Same(stream),
        Some(_) => Knock::Other(stream),
        None => Knock::Silent,
    }
}

/// Opsbox цієї збірки, якого щойно запущено: попередник іще може відповідати
/// на сокеті, доки `serve` його не зупинить (P-4.6).
fn wait_for(socket: &Path) -> anyhow::Result<std::os::unix::net::UnixStream> {
    let start = std::time::Instant::now();
    loop {
        if let Knock::Same(stream) = knock(socket) {
            return Ok(stream);
        }
        if start.elapsed() > std::time::Duration::from_secs(10) {
            anyhow::bail!("the host process did not start: {}", socket.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
