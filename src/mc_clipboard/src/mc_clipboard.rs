//! Буфер обміну як задумано в ОС (B-071): той, хто копіює, заявляє один
//! вміст у кількох поданнях, а той, хто вставляє, просить потрібне.
//!
//! Файли йдуть так, як їх розуміють інші файлові менеджери: списком
//! `x-special/gnome-copied-files` (Nautilus, Nemo, Thunar, Dolphin), списком
//! URI `text/uri-list` (Dolphin, браузери) і шляхами в тексті (термінали,
//! редактори). Подання понад текст дає гачок платформи
//! (`gpui::set_clipboard_extra_formats`), читання потрібного подання — теж
//! (`gpui::set_clipboard_wanted_formats`).

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use gpui::{App, ClipboardItem};

/// Файли Nautilus і його нащадків: `copy` чи `cut`, далі URI по рядку.
pub const GNOME_FILES: &str = "x-special/gnome-copied-files";
/// Список URI (RFC 2483): рядки через CR LF, `#` — коментар.
pub const URI_LIST: &str = "text/uri-list";
/// Позначка KDE, що файли вирізано: `1`.
pub const KDE_CUT: &str = "application/x-kde-cutselection";
/// Інші назви тексту, які просять програми X11. Сам текст платформа віддає
/// як `UTF8_STRING`.
const TEXT_ALIASES: [&str; 4] = ["text/plain;charset=utf-8", "text/plain", "STRING", "TEXT"];

/// `file://` URI шляху: байти, крім незарезервованих знаків і `/`,
/// кодуються `%XX` (RFC 3986) — пробіл, кирилиця й сам `%` теж.
pub fn file_uri(path: &Path) -> String {
    format!("file://{}", encode_path(path.as_os_str().as_bytes()))
}

/// `sftp://` URI, як його пише gvfs: `authority` — `користувач@машина:порт`.
pub fn sftp_uri(authority: &str, path: &str) -> String {
    format!("sftp://{authority}{}", encode_path(path.as_bytes()))
}

fn encode_path(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Шлях `file://` URI: хост порожній або `localhost`, `%XX` — байти.
/// Інша схема чи інший хост — `None`.
pub fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(decode_path(rest))))
}

/// `sftp://` URI з розкодованим шляхом — у текстовій формі MC.
pub fn sftp_uri_text(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("sftp://")?;
    let (authority, path) = rest.find('/').map_or((rest, ""), |slash| rest.split_at(slash));
    let path = String::from_utf8(decode_path(path)).ok()?;
    Some(format!("sftp://{authority}{path}"))
}

fn decode_path(rest: &str) -> Vec<u8> {
    let bytes = rest.as_bytes();
    let mut path = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).and_then(|&b| hex(b)), bytes.get(i + 2).and_then(|&b| hex(b))) {
            (b'%', Some(high), Some(low)) => {
                path.push((high * 16 + low) as u8);
                i += 3;
            }
            (byte, _, _) => {
                path.push(byte);
                i += 1;
            }
        }
    }
    path
}

/// Рядки URI зі списку: без коментарів і порожніх.
fn uri_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Кладе файли в буфер обміну: шляхи текстом, а для файлових менеджерів —
/// списками URI. Вирізані (`cut`) — з позначками вирізання GNOME і KDE.
pub fn write_files(paths: &[PathBuf], cut: bool, cx: &mut App) {
    let files: Vec<(String, String)> = paths
        .iter()
        .map(|path| (path.to_string_lossy().into_owned(), file_uri(path)))
        .collect();
    write_file_uris(&files, cut, cx);
}

/// Те саме для файлів будь-де: пари «шлях текстом — URI» (файл на сервері —
/// `sftp://`).
pub fn write_file_uris(files: &[(String, String)], cut: bool, cx: &mut App) {
    write_file_uris_with(files, cut, Vec::new(), cx);
}

/// Те саме з додатковими поданнями `extra` (свої місця ZMC, EN-6.4).
pub fn write_file_uris_with(files: &[(String, String)], cut: bool, extra: Vec<(String, Vec<u8>)>, cx: &mut App) {
    let text = files.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join("\n");
    let uris: Vec<String> = files.iter().map(|(_, uri)| uri.clone()).collect();
    let gnome = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
    let uri_list: String = uris.iter().map(|uri| format!("{uri}\r\n")).collect();
    let mut formats = vec![
        (GNOME_FILES.to_string(), gnome.into_bytes()),
        (URI_LIST.to_string(), uri_list.into_bytes()),
    ];
    if cut {
        formats.push((KDE_CUT.to_string(), b"1".to_vec()));
    }
    formats.extend(extra);
    formats.extend(TEXT_ALIASES.iter().map(|mime| (mime.to_string(), text.clone().into_bytes())));
    gpui::set_clipboard_extra_formats(formats);
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

/// Кладе текст у буфер обміну під усіма назвами тексту.
pub fn write_text(text: String, cx: &mut App) {
    write_text_with(text, Vec::new(), cx);
}

/// Те саме з додатковими поданнями `extra`.
pub fn write_text_with(text: String, extra: Vec<(String, Vec<u8>)>, cx: &mut App) {
    let mut formats: Vec<(String, Vec<u8>)> = TEXT_ALIASES
        .iter()
        .map(|mime| (mime.to_string(), text.clone().into_bytes()))
        .collect();
    formats.extend(extra);
    gpui::set_clipboard_extra_formats(formats);
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

/// Що лежить у буфері обміну, з погляду панелі.
#[derive(Debug, PartialEq, Eq)]
pub enum Contents {
    /// Файли: URI як є (не лише `file://`) і чи їх вирізано.
    Files { uris: Vec<String>, cut: bool },
    Text(String),
    Empty,
}

/// Подання `wanted`, якщо власник буфера його має: текст подання і його тип.
fn read_format(wanted: &[&str], cx: &mut App) -> Option<(String, String)> {
    gpui::set_clipboard_wanted_formats(wanted.iter().map(|s| s.to_string()).collect());
    let item = cx.read_from_clipboard()?;
    let mime = item.metadata().filter(|m| wanted.contains(&m.as_str()))?.clone();
    Some((item.text()?, mime))
}

/// Подання `mime`, якщо власник буфера його має (свої місця ZMC).
pub fn read_extra(mime: &str, cx: &mut App) -> Option<String> {
    read_format(&[mime], cx).map(|(text, _)| text)
}

/// Вміст буфера для вставки на панель: спершу списки файлів — GNOME (там
/// видно, чи вирізано), потім `text/uri-list` з позначкою KDE, — і лише потім
/// текст. Текст — теж файли, якщо кожен рядок — `file://` URI чи абсолютний
/// шлях до наявного файла.
pub fn read_for_panel(cx: &mut App) -> Contents {
    if let Some((text, mime)) = read_format(&[GNOME_FILES, URI_LIST], cx) {
        if mime == GNOME_FILES {
            let mut lines = text.lines();
            let cut = lines.next().map(str::trim) == Some("cut");
            let uris = uri_lines(&lines.collect::<Vec<_>>().join("\n"));
            if !uris.is_empty() {
                return Contents::Files { uris, cut };
            }
        } else {
            let uris = uri_lines(&text);
            if !uris.is_empty() {
                let cut = read_format(&[KDE_CUT], cx).is_some_and(|(flag, _)| flag.trim() == "1");
                return Contents::Files { uris, cut };
            }
        }
    }
    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return Contents::Empty;
    };
    let lines = uri_lines(&text);
    let all_files = !lines.is_empty()
        && lines.iter().all(|line| {
            uri_path(line).is_some() || (line.starts_with('/') && Path::new(line).exists())
        });
    if all_files {
        let uris = lines
            .iter()
            .map(|line| if line.starts_with('/') { file_uri(Path::new(line)) } else { line.clone() })
            .collect();
        return Contents::Files { uris, cut: false };
    }
    Contents::Text(text)
}

/// Текст для вставки в текстові місця (командний рядок, поле, редактор,
/// термінал): файли з іншої програми, яка віддає `text/uri-list`, стають
/// шляхами по рядку — навіть якщо її текст — ті самі URI (Dolphin).
pub fn read_text(cx: &mut App) -> Option<String> {
    if let Some((text, _)) = read_format(&[URI_LIST], cx) {
        let paths: Option<Vec<String>> = uri_lines(&text)
            .iter()
            .map(|uri| uri_path(uri).map(|path| path.to_string_lossy().into_owned()))
            .collect();
        if let Some(paths) = paths.filter(|p| !p.is_empty()) {
            return Some(paths.join("\n"));
        }
    }
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_кодує_пробіл_кирилицю_й_відсоток() {
        let path = Path::new("/tmp/Мій файл 100%.txt");
        let uri = file_uri(path);
        assert_eq!(uri, "file:///tmp/%D0%9C%D1%96%D0%B9%20%D1%84%D0%B0%D0%B9%D0%BB%20100%25.txt");
        assert_eq!(uri_path(&uri).as_deref(), Some(path));
    }

    #[test]
    fn uri_з_localhost_і_чужі_схеми() {
        assert_eq!(uri_path("file://localhost/etc/hosts").as_deref(), Some(Path::new("/etc/hosts")));
        assert_eq!(uri_path("sftp://host/etc/hosts"), None);
        assert_eq!(uri_path("file://host/etc/hosts"), None);
    }

    #[test]
    fn байти_не_utf8_проходять_туди_й_назад() {
        let path = PathBuf::from(OsString::from_vec(b"/tmp/a\xff.txt".to_vec()));
        assert_eq!(uri_path(&file_uri(&path)), Some(path));
    }

    #[test]
    fn список_uri_без_коментарів() {
        assert_eq!(uri_lines("# c\r\nfile:///a\r\n\r\nfile:///b\r\n"), ["file:///a", "file:///b"]);
    }
}
