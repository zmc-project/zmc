//! `zmc-cmd` — клієнт командного інтерфейсу ZMC для shell
//! (`doc/SPEC-zmc-cmd-toolkit.md` §2). Лише стандартна бібліотека:
//! протокол (CMD-SPEC §3) повторено тут у кількох рядках.
//!
//!     zmc-cmd [-0] [-s сокет] <команда> [аргументи]
//!     zmc-cmd                 перелік команд
//!     zmc-cmd help <команда>  аргументи й опис однієї
//!     zmc-cmd -L              живі екземпляри

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const VERSION: &str = "zmc/1";

/// Коди виходу (TI-2.3): 0–4 — статус протоколу.
const NO_INSTANCE: u8 = 5;
const BAD_RESPONSE: u8 = 6;
const USAGE: u8 = 64;

struct Failure(u8, String);

type Result<T> = std::result::Result<T, Failure>;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(Failure(code, message)) => {
            if !message.is_empty() {
                eprintln!("zmc-cmd: {message}");
            }
            ExitCode::from(code)
        }
    }
}

fn usage() -> Failure {
    Failure(
        USAGE,
        "usage: zmc-cmd [-0] [-s SOCKET] COMMAND [ARGS...] | help COMMAND | -L".into(),
    )
}

fn run() -> Result<u8> {
    let mut nul = false;
    let mut socket: Option<PathBuf> = None;
    let mut list_instances = false;
    let mut args: Vec<String> = Vec::new();
    let mut raw = std::env::args().skip(1);
    while let Some(arg) = raw.next() {
        if !args.is_empty() {
            args.push(arg);
            continue;
        }
        match arg.as_str() {
            "-V" | "--version" => {
                println!("zmc-cmd {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("usage: zmc-cmd [-0] [-s SOCKET] COMMAND [ARGS...] | help COMMAND | -L");
                std::process::exit(0);
            }
            "-0" => nul = true,
            "-L" => list_instances = true,
            "-s" => socket = Some(raw.next().ok_or_else(usage)?.into()),
            "--" => args.extend(raw.by_ref()),
            _ if arg.starts_with('-') && arg != "-" => return Err(usage()),
            _ => args.push(arg),
        }
    }
    if list_instances {
        return instances();
    }
    let socket = match socket {
        Some(socket) => socket,
        None => choose_instance()?,
    };
    let Some(command) = args.first().cloned() else {
        return print_commands(&socket, None);
    };
    if command == "help" {
        let name = args.get(1).ok_or_else(usage)?;
        return print_commands(&socket, Some(name));
    }
    call(&socket, &command, &args[1..], nul)
}

/// Вибір екземпляра (TI-1.1): `-s`, `$ZMC_SOCKET`, єдиний живий сокет.
fn choose_instance() -> Result<PathBuf> {
    if let Some(socket) = std::env::var_os("ZMC_SOCKET").filter(|v| !v.is_empty()) {
        return Ok(socket.into());
    }
    let sockets = live_sockets();
    match sockets.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Failure(NO_INSTANCE, "no running ZMC".into())),
        many => {
            let mut text = String::from("several ZMC instances are running; choose one with -s:");
            for socket in many {
                text.push_str(&format!("\n  {}  {}", socket.display(), instance_dir(socket)));
            }
            Err(Failure(NO_INSTANCE, text))
        }
    }
}

/// Той самий каталог, що `mc_paths::socket_dir`.
fn socket_dir() -> PathBuf {
    let base = match std::env::var_os("ZMC_TMPDIR").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => dir,
        None => {
            // Без libc: uid — власник домашнього каталогу `/proc/self`.
            use std::os::unix::fs::MetadataExt as _;
            let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
            PathBuf::from(format!("/tmp/zmc-{uid}"))
        }
    };
    base.join("cmd")
}

fn live_sockets() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(socket_dir()) else {
        return Vec::new();
    };
    let mut sockets: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let pid = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".sock"))
                // Сокет сесії Opsbox — `<pid>-<сесія>.sock`.
                .and_then(|n| n.split('-').next())
                .and_then(|n| n.parse::<u32>().ok());
            pid.is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists())
                && UnixStream::connect(p).is_ok()
        })
        .collect();
    sockets.sort();
    sockets
}

/// Каталог активної панелі екземпляра — для переліку.
fn instance_dir(socket: &Path) -> String {
    exchange(socket, "Get", &["dir".into()], None)
        .ok()
        .and_then(|(status, _, items)| (status == 0).then(|| items.into_iter().next()).flatten())
        .unwrap_or_default()
}

fn instances() -> Result<u8> {
    for socket in live_sockets() {
        let pid = socket.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        println!("{pid}\t{}\t{}", instance_dir(&socket), socket.display());
    }
    Ok(0)
}

include!("../../mc_proto/src/limit.rs");

/// Статус відповіді «поганий запит» (CI-3.10).
const BAD_REQUEST: u8 = 2;

/// Один обмін: запит, відповідь.
fn exchange(
    socket: &Path,
    command: &str,
    args: &[String],
    data: Option<&[u8]>,
) -> Result<(u8, String, Vec<String>)> {
    let mut frame = Vec::new();
    for item in [VERSION, command].into_iter().chain(args.iter().map(String::as_str)) {
        if item.contains('\0') {
            return Err(Failure(USAGE, "arguments may not contain NUL".into()));
        }
        frame.extend_from_slice(item.as_bytes());
        frame.push(0);
    }
    frame.push(0);
    if let Some(data) = data {
        frame.extend_from_slice(data);
    }
    // Запит понад межу Opsbox відмовить, не дочитавши, і запис урветься
    // посередині: відмова — тут, тим самим статусом (CI-3.8, R-53).
    if frame.len() > DATA_LIMIT {
        return Err(Failure(BAD_REQUEST, format!("request too large: more than {DATA_LIMIT} bytes")));
    }
    let mut stream = UnixStream::connect(socket)
        .map_err(|err| Failure(NO_INSTANCE, format!("{}: {err}", socket.display())))?;
    let io_error = |err: io::Error| Failure(NO_INSTANCE, err.to_string());
    // Запис урвався — Opsbox, можливо, уже відповів і закрив сокет: відповідь
    // лежить у вхідному буфері, її читаємо (R-53).
    let written = stream.write_all(&frame).and_then(|()| stream.shutdown(std::net::Shutdown::Write));
    let mut reader = BufReader::new(stream);
    let bad = || Failure(BAD_RESPONSE, "malformed response".into());
    let mut line = String::new();
    match (reader.read_line(&mut line), written) {
        (Ok(n), _) if n > 0 => {}
        (_, Err(err)) => return Err(io_error(err)),
        (Err(err), Ok(())) => return Err(io_error(err)),
        (Ok(_), Ok(())) => {}
    }
    let line = line.strip_suffix('\n').ok_or_else(bad)?;
    let (status, message) = line.split_once(' ').ok_or_else(bad)?;
    let status: u8 = status.parse().map_err(|_| bad())?;
    let mut items = Vec::new();
    loop {
        let mut item = Vec::new();
        reader.read_until(0, &mut item).map_err(io_error)?;
        if item.pop() != Some(0) {
            if !item.is_empty() {
                return Err(bad());
            }
            break;
        }
        items.push(String::from_utf8_lossy(&item).into_owned());
    }
    Ok((status, message.to_string(), items))
}

/// Запис самоопису: ім'я, аргументи `(ім'я, тип, необов'язковий)`, опис.
struct Described {
    name: String,
    args: Vec<(String, String, bool)>,
    output: String,
    description: String,
}

fn command_list(socket: &Path) -> Result<Vec<Described>> {
    let (status, message, items) = exchange(socket, "CommandList", &[], None)?;
    if status != 0 {
        return Err(Failure(status, message));
    }
    Ok(items
        .iter()
        .filter_map(|item| {
            let mut fields = item.splitn(4, '\t');
            let name = fields.next()?.to_string();
            let args = fields
                .next()?
                .split(',')
                .filter(|a| !a.is_empty())
                .filter_map(|a| {
                    let (name, ty) = a.split_once(':')?;
                    let optional = ty.ends_with('?');
                    Some((name.to_string(), ty.trim_end_matches('?').to_string(), optional))
                })
                .collect();
            Some(Described {
                name,
                args,
                output: fields.next()?.to_string(),
                description: fields.next().unwrap_or_default().to_string(),
            })
        })
        .collect())
}

fn print_commands(socket: &Path, only: Option<&str>) -> Result<u8> {
    let commands = command_list(socket)?;
    let mut found = false;
    for command in commands.iter().filter(|c| only.is_none_or(|o| c.name == o)) {
        found = true;
        let args: Vec<String> = command
            .args
            .iter()
            .map(|(name, ty, optional)| {
                if *optional {
                    format!("[{name}:{ty}]")
                } else {
                    format!("{name}:{ty}")
                }
            })
            .collect();
        if only.is_some() {
            println!("{} {}", command.name, args.join(" "));
            println!("  result: {}", command.output);
            println!("  {}", command.description);
        } else {
            println!("{:<24} {}", format!("{} {}", command.name, args.join(" ")).trim_end(), command.description);
        }
    }
    if let Some(name) = only
        && !found
    {
        return Err(Failure(2, format!("unknown command {name}")));
    }
    Ok(0)
}

/// Виклик команди: типи аргументів — із самоопису, щойно аргументи є
/// (відносні шляхи, `-`, дані — і ті, що починаються з `/`,
/// codeReview260927 WGF #73).
fn call(socket: &Path, command: &str, args: &[String], nul: bool) -> Result<u8> {
    let needs_types = !args.is_empty();
    let types: Vec<String> = if needs_types {
        command_list(socket)?
            .into_iter()
            .find(|c| c.name == command)
            .map(|c| c.args.into_iter().map(|(_, ty, _)| ty).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut values: Vec<String> = Vec::new();
    // Аргумент `data` не йде елементом: його байти — після запиту
    // (CI-3.8); без аргументу — порожні.
    let mut data: Option<Vec<u8>> = types.iter().any(|ty| ty == "data").then(Vec::new);
    for (index, arg) in args.iter().enumerate() {
        // `list` поглинає решту аргументів — його тип діє і на них.
        let ty = types
            .get(index)
            .or_else(|| types.last().filter(|ty| *ty == "list" || *ty == "paths"))
            .map(String::as_str)
            .unwrap_or("");
        let last = index + 1 == args.len();
        match (ty, arg.as_str()) {
            ("data", "-") => data = Some(read_stdin()?),
            ("data", _) => data = Some(arg.clone().into_bytes()),
            ("list" | "paths", "-") if last => {
                let input = read_stdin()?;
                let separator = if nul { b'\0' } else { b'\n' };
                values.extend(
                    input
                        .split(|b| *b == separator)
                        .filter(|item| !item.is_empty())
                        .map(|item| String::from_utf8_lossy(item).into_owned())
                        .map(|item| if ty == "paths" { absolute(&cwd, &item) } else { item }),
                );
            }
            ("path" | "location" | "paths", _) => values.push(absolute(&cwd, arg)),
            _ => values.push(arg.clone()),
        }
    }
    let (status, message, items) = exchange(socket, command, &values, data.as_deref())?;
    let mut out = io::stdout().lock();
    for item in items {
        let _ = out.write_all(item.as_bytes());
        let _ = out.write_all(if nul { b"\0" } else { b"\n" });
    }
    let _ = out.flush();
    if status != 0 && !message.is_empty() {
        eprintln!("zmc-cmd: {message}");
    }
    Ok(status)
}

fn read_stdin() -> Result<Vec<u8>> {
    let mut data = Vec::new();
    io::stdin()
        .read_to_end(&mut data)
        .map_err(|err| Failure(USAGE, format!("stdin: {err}")))?;
    Ok(data)
}

/// Відносний шлях — від робочого каталогу утиліти (TK-1.3). Адреса
/// (`sftp://…`, `ops://…`) — як є: це місце, а не ім'я в каталозі
/// (codeReview261009 #20).
fn absolute(cwd: &Path, path: &str) -> String {
    if path.starts_with('/') || is_address(path) {
        path.to_string()
    } else {
        cwd.join(path).to_string_lossy().into_owned()
    }
}

// Наприкінці: файл несе свій модуль тестів.
include!("../../mc_cmd/src/address.rs");
