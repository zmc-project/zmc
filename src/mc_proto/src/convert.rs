//! Типи `mc_vfs` ↔ структури схеми. Шляхи ОС — байти: імена файлів не
//! зобов'язані бути UTF-8.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;

use mc_vfs::{DirEntry, FileType, Meta, Server, VfsError, VfsPath};

use crate::opsbox_capnp::{ErrorKind as error_kind, FileType as Kind, dir_entry, error, meta, server, vfs_path};

pub fn write_path(mut out: vfs_path::Builder, path: &VfsPath) {
    match path {
        VfsPath::Local(local) => out.set_local(local.as_os_str().as_bytes()),
        VfsPath::Archive { file, inner } => {
            let mut archive = out.init_archive();
            archive.set_inner(inner);
            write_path(archive.init_file(), file);
        }
        VfsPath::Markdown { file, inner } => {
            let mut markdown = out.init_markdown();
            markdown.set_inner(inner);
            write_path(markdown.init_file(), file);
        }
        VfsPath::Sftp { server, path } => {
            let mut sftp = out.init_sftp();
            sftp.set_path(path);
            write_server(sftp.init_server(), server);
        }
        VfsPath::Ops { server, path } => {
            let mut ops = out.init_ops();
            ops.set_path(path);
            write_server(ops.init_server(), server);
        }
    }
}

/// Шлях місця з дроту. Вид, якого ця версія не знає (новіший Pult чи хост),
/// — «не підтримується», а не сира помилка розбору: людина бачить, що
/// процес хоста — іншої версії (SPEC §45.1, codeReview261009 #16).
/// Чи можна писати місце — у схему й назад (TS-9.2).
pub fn writable_to(writable: mc_vfs::Writable) -> crate::opsbox_capnp::Writable {
    match writable {
        mc_vfs::Writable::Yes => crate::opsbox_capnp::Writable::Yes,
        mc_vfs::Writable::No => crate::opsbox_capnp::Writable::No,
        mc_vfs::Writable::Unknown => crate::opsbox_capnp::Writable::Unknown,
    }
}

pub fn writable_from(writable: crate::opsbox_capnp::Writable) -> mc_vfs::Writable {
    match writable {
        crate::opsbox_capnp::Writable::Yes => mc_vfs::Writable::Yes,
        crate::opsbox_capnp::Writable::No => mc_vfs::Writable::No,
        crate::opsbox_capnp::Writable::Unknown => mc_vfs::Writable::Unknown,
    }
}

/// Місце документа (TS-9.1).
/// Позиція у файлі (`filepos`, P-7.2).
pub fn write_file_pos(mut out: crate::opsbox_capnp::file_pos::Builder, pos: &mc_textfile::FilePos) {
    out.set_line(pos.line);
    out.set_column(pos.column);
    out.set_offset(pos.offset);
    let mut list = out.init_bookmarks(pos.bookmarks.len() as u32);
    for (index, line) in pos.bookmarks.iter().enumerate() {
        list.set(index as u32, *line);
    }
}

pub fn read_file_pos(input: crate::opsbox_capnp::file_pos::Reader) -> capnp::Result<mc_textfile::FilePos> {
    Ok(mc_textfile::FilePos { line: input.get_line(), column: input.get_column(), offset: input.get_offset(), bookmarks: input.get_bookmarks()?.iter().collect() })
}

pub fn write_doc_place(out: crate::opsbox_capnp::doc_place::Builder, place: &mc_vfs::DocPlace) {
    match place {
        mc_vfs::DocPlace::Path(path) => write_path(out.init_path(), path),
        mc_vfs::DocPlace::Unnamed => {
            out.init_unnamed();
        }
    }
}

pub fn read_doc_place(input: crate::opsbox_capnp::doc_place::Reader) -> capnp::Result<mc_vfs::DocPlace> {
    use crate::opsbox_capnp::doc_place::Which;
    Ok(match input.which()? {
        Which::Path(path) => mc_vfs::DocPlace::Path(read_path(path?)?),
        Which::Unnamed(_) => mc_vfs::DocPlace::Unnamed,
    })
}

pub fn read_path(input: vfs_path::Reader) -> capnp::Result<VfsPath> {
    let which = input.which().map_err(|_| capnp::Error::unimplemented("unknown place kind".into()))?;
    Ok(match which {
        vfs_path::Local(bytes) => VfsPath::Local(PathBuf::from(OsString::from_vec(bytes?.to_vec()))),
        vfs_path::Archive(archive) => VfsPath::Archive {
            file: Box::new(read_path(archive.get_file()?)?),
            inner: text(archive.get_inner()?)?,
        },
        vfs_path::Markdown(markdown) => VfsPath::Markdown {
            file: Box::new(read_path(markdown.get_file()?)?),
            inner: text(markdown.get_inner()?)?,
        },
        vfs_path::Sftp(sftp) => VfsPath::Sftp {
            server: read_server(sftp.get_server()?)?,
            path: text(sftp.get_path()?)?,
        },
        vfs_path::Ops(ops) => VfsPath::Ops {
            server: read_server(ops.get_server()?)?,
            path: text(ops.get_path()?)?,
        },
    })
}

pub fn write_server(mut out: server::Builder, server: &Server) {
    out.set_host(&server.host);
    if let Some(user) = &server.user {
        out.set_user(user);
        out.set_has_user(true);
    }
    out.set_port(server.port.unwrap_or(0));
}

pub fn read_server(input: server::Reader) -> capnp::Result<Server> {
    Ok(Server {
        user: input.get_has_user().then(|| text(input.get_user()?)).transpose()?,
        host: text(input.get_host()?)?,
        port: Some(input.get_port()).filter(|p| *p != 0),
    })
}

pub fn text(reader: capnp::text::Reader) -> capnp::Result<String> {
    reader.to_string().map_err(|err| rpc_failure(&VfsError::Protocol(err.to_string())))
}

fn file_type_to(kind: FileType) -> Kind {
    match kind {
        FileType::Dir => Kind::Dir,
        FileType::File => Kind::File,
        FileType::Symlink => Kind::Symlink,
        FileType::Fifo => Kind::Fifo,
        FileType::Socket => Kind::Socket,
        FileType::BlockDev => Kind::BlockDev,
        FileType::CharDev => Kind::CharDev,
    }
}

fn file_type_from(kind: Kind) -> FileType {
    match kind {
        Kind::Dir => FileType::Dir,
        Kind::File => FileType::File,
        Kind::Symlink => FileType::Symlink,
        Kind::Fifo => FileType::Fifo,
        Kind::Socket => FileType::Socket,
        Kind::BlockDev => FileType::BlockDev,
        Kind::CharDev => FileType::CharDev,
    }
}

/// Атрибути (PT-6.15) у запит: лише задане, з ознаками.
pub fn write_attributes(mut out: crate::opsbox_capnp::attributes::Builder, attributes: &mc_vfs::Attributes) {
    if let Some(uid) = attributes.uid {
        out.set_uid(uid);
        out.set_has_uid(true);
    }
    if let Some(gid) = attributes.gid {
        out.set_gid(gid);
        out.set_has_gid(true);
    }
    if let Some(masks) = attributes.mode {
        out.set_mode_and(masks.and);
        out.set_mode_or(masks.or);
        out.set_has_mode(true);
    }
    if let Some(times) = attributes.times {
        out.set_atime(times.atime);
        out.set_atime_nsec(times.atime_nsec);
        out.set_mtime(times.mtime);
        out.set_mtime_nsec(times.mtime_nsec);
        out.set_has_times(true);
    }
}

/// Атрибути з запиту.
pub fn read_attributes(input: crate::opsbox_capnp::attributes::Reader) -> mc_vfs::Attributes {
    mc_vfs::Attributes {
        uid: input.get_has_uid().then(|| input.get_uid()),
        gid: input.get_has_gid().then(|| input.get_gid()),
        mode: input.get_has_mode().then(|| mc_vfs::ModeMasks { and: input.get_mode_and(), or: input.get_mode_or() }),
        times: input.get_has_times().then(|| mc_vfs::Times {
            atime: input.get_atime(),
            atime_nsec: input.get_atime_nsec(),
            mtime: input.get_mtime(),
            mtime_nsec: input.get_mtime_nsec(),
        }),
    }
}

/// Збої кроків атрибутів у відповідь.
pub fn write_failures(mut list: capnp::struct_list::Builder<crate::opsbox_capnp::attribute_failure::Owned>, failures: &[mc_vfs::AttributeFailure]) {
    use crate::opsbox_capnp::AttributeStep;
    for (index, failure) in failures.iter().enumerate() {
        let mut out = list.reborrow().get(index as u32);
        out.set_step(match failure.step {
            mc_vfs::AttributeStep::Owner => AttributeStep::Owner,
            mc_vfs::AttributeStep::Mode => AttributeStep::Mode,
            mc_vfs::AttributeStep::Times => AttributeStep::Times,
        });
        write_error(out.init_error(), &failure.error);
    }
}

/// Збої кроків атрибутів з відповіді.
pub fn read_failures(list: capnp::struct_list::Reader<crate::opsbox_capnp::attribute_failure::Owned>) -> capnp::Result<Vec<mc_vfs::AttributeFailure>> {
    use crate::opsbox_capnp::AttributeStep;
    list.iter()
        .map(|failure| {
            let step = match failure.get_step()? {
                AttributeStep::Owner => mc_vfs::AttributeStep::Owner,
                AttributeStep::Mode => mc_vfs::AttributeStep::Mode,
                AttributeStep::Times => mc_vfs::AttributeStep::Times,
            };
            Ok(mc_vfs::AttributeFailure { step, error: read_error(failure.get_error()?)? })
        })
        .collect()
}

pub fn write_meta(mut out: meta::Builder, meta: &Meta) {
    out.set_file_type(file_type_to(meta.file_type));
    out.set_size(meta.size);
    out.set_mode(meta.mode);
    out.set_nlink(meta.nlink);
    out.set_uid(meta.uid);
    out.set_gid(meta.gid);
    if let Some(user) = &meta.user {
        out.set_user(user);
        out.set_has_user(true);
    }
    if let Some(group) = &meta.group {
        out.set_group(group);
        out.set_has_group(true);
    }
    out.set_mtime(meta.mtime);
    out.set_atime(meta.atime);
    out.set_ctime(meta.ctime);
    out.set_inode(meta.inode);
    out.set_dev(meta.dev);
    out.set_rdev(meta.rdev);
    out.set_atime_nsec(meta.atime_nsec);
    out.set_mtime_nsec(meta.mtime_nsec);
}

pub fn read_meta(input: meta::Reader) -> capnp::Result<Meta> {
    Ok(Meta {
        file_type: file_type_from(input.get_file_type()?),
        size: input.get_size(),
        mode: input.get_mode(),
        nlink: input.get_nlink(),
        uid: input.get_uid(),
        gid: input.get_gid(),
        user: input.get_has_user().then(|| text(input.get_user()?)).transpose()?,
        group: input.get_has_group().then(|| text(input.get_group()?)).transpose()?,
        mtime: input.get_mtime(),
        atime: input.get_atime(),
        ctime: input.get_ctime(),
        inode: input.get_inode(),
        dev: input.get_dev(),
        rdev: input.get_rdev(),
        atime_nsec: input.get_atime_nsec(),
        mtime_nsec: input.get_mtime_nsec(),
    })
}

pub fn write_entry(mut out: dir_entry::Builder, entry: &DirEntry) {
    out.set_name(entry.name.as_bytes());
    write_meta(out.reborrow().init_meta(), &entry.meta);
    if let Some(target) = &entry.link_target {
        out.set_link_target(target.as_os_str().as_bytes());
        out.set_has_link_target(true);
    }
    out.set_link_is_dir(entry.link_is_dir);
    out.set_stale_link(entry.stale_link);
    out.set_link_is_exe(entry.link_is_exe);
}

pub fn read_entry(input: dir_entry::Reader) -> capnp::Result<DirEntry> {
    Ok(DirEntry {
        name: OsString::from_vec(input.get_name()?.to_vec()),
        meta: read_meta(input.get_meta()?)?,
        link_target: input
            .get_has_link_target()
            .then(|| Ok::<_, capnp::Error>(PathBuf::from(OsString::from_vec(input.get_link_target()?.to_vec()))))
            .transpose()?,
        link_is_dir: input.get_link_is_dir(),
        stale_link: input.get_stale_link(),
        link_is_exe: input.get_link_is_exe(),
    })
}

pub fn write_position(mut out: crate::opsbox_capnp::position::Builder, position: &mc_textfile::position::Position) {
    out.set_line(position.line);
    if let Some(column) = position.column {
        out.set_column(column);
        out.set_has_column(true);
    }
    out.set_text(&position.text);
}

pub fn read_position(input: crate::opsbox_capnp::position::Reader) -> capnp::Result<mc_textfile::position::Position> {
    Ok(mc_textfile::position::Position {
        line: input.get_line(),
        column: input.get_has_column().then(|| input.get_column()),
        text: text(input.get_text()?)?,
    })
}

/// Запис панелізованого списку.
pub fn write_panel_item(
    mut out: crate::opsbox_capnp::panel_item::Builder,
    entry: &DirEntry,
    position: Option<&mc_textfile::position::Position>,
) {
    write_entry(out.reborrow().init_entry(), entry);
    if let Some(position) = position {
        write_position(out.reborrow().init_position(), position);
        out.set_has_position(true);
    }
}

pub fn read_panel_item(
    input: crate::opsbox_capnp::panel_item::Reader,
) -> capnp::Result<(DirEntry, Option<mc_textfile::position::Position>)> {
    Ok((
        read_entry(input.get_entry()?)?,
        input.get_has_position().then(|| read_position(input.get_position()?)).transpose()?,
    ))
}

pub fn write_error(mut out: error::Builder, err: &VfsError) {
    let kind = match err {
        VfsError::NotFound => error_kind::NotFound,
        VfsError::PermissionDenied => error_kind::PermissionDenied,
        VfsError::NotADirectory => error_kind::NotADirectory,
        VfsError::AlreadyExists => error_kind::AlreadyExists,
        VfsError::CrossDevice => error_kind::CrossDevice,
        VfsError::Unsupported => error_kind::Unsupported,
        VfsError::Cancelled => error_kind::Cancelled,
        VfsError::Connect(_) => error_kind::Connect,
        VfsError::Protocol(_) => error_kind::Protocol,
        VfsError::Io(_) => error_kind::Io,
        VfsError::Lost(_) => error_kind::Lost,
        VfsError::NotStarted(_) => error_kind::NotStarted,
        VfsError::Changed(_) => error_kind::Changed,
        VfsError::TooLarge(_) => error_kind::TooLarge,
        VfsError::Live(_) => error_kind::Live,
    };
    out.set_kind(kind);
    out.set_message(err.to_string());
    if let VfsError::TooLarge(size) = err {
        out.set_size(*size);
    }
    if let VfsError::Connect(connect) = err {
        use crate::opsbox_capnp::ConnectKind;
        out.set_connect(match connect {
            mc_vfs::ConnectError::Network(_) => ConnectKind::Network,
            mc_vfs::ConnectError::UnknownHost { .. } => ConnectKind::UnknownHost,
            mc_vfs::ConnectError::HostKeyChanged => ConnectKind::HostKeyChanged,
            mc_vfs::ConnectError::AuthFailed => ConnectKind::AuthFailed,
        });
        if let mc_vfs::ConnectError::UnknownHost { fingerprints } = connect {
            let mut list = out.init_fingerprints(fingerprints.len() as u32);
            for (index, fingerprint) in fingerprints.iter().enumerate() {
                list.set(index as u32, fingerprint.as_str());
            }
        }
    }
}

/// Збій самого зв'язку як виняток RPC (OP-8.10): лише текст. Помилка з
/// видом іде полем `result :Result(…)` (`write_error`), а не міткою в тексті
/// винятку.
// Єдине місце, де помилка стає винятком RPC (clippy.toml).
#[allow(clippy::disallowed_methods)]
pub fn rpc_failure(text: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(text.to_string())
}

pub fn read_error(input: error::Reader) -> capnp::Result<VfsError> {
    let message = text(input.get_message()?)?;
    Ok(match input.get_kind()? {
        error_kind::NotFound => VfsError::NotFound,
        error_kind::PermissionDenied => VfsError::PermissionDenied,
        error_kind::NotADirectory => VfsError::NotADirectory,
        error_kind::AlreadyExists => VfsError::AlreadyExists,
        error_kind::CrossDevice => VfsError::CrossDevice,
        error_kind::Unsupported => VfsError::Unsupported,
        error_kind::Cancelled => VfsError::Cancelled,
        error_kind::Connect => {
            use crate::opsbox_capnp::ConnectKind;
            VfsError::Connect(match input.get_connect()? {
                ConnectKind::Network => mc_vfs::ConnectError::Network(message),
                ConnectKind::UnknownHost => {
                    let mut fingerprints = Vec::new();
                    for fingerprint in input.get_fingerprints()?.iter() {
                        fingerprints.push(text(fingerprint?)?);
                    }
                    mc_vfs::ConnectError::UnknownHost { fingerprints }
                }
                ConnectKind::HostKeyChanged => mc_vfs::ConnectError::HostKeyChanged,
                ConnectKind::AuthFailed => mc_vfs::ConnectError::AuthFailed,
            })
        }
        error_kind::Protocol => VfsError::Protocol(message),
        error_kind::Lost => VfsError::Lost(message),
        error_kind::NotStarted => VfsError::NotStarted(message),
        error_kind::Changed => VfsError::Changed(message),
        error_kind::TooLarge => VfsError::TooLarge(input.get_size()),
        error_kind::Live => VfsError::Live(message),
        error_kind::Io => VfsError::Io(message),
    })
}

pub fn write_mode(how: mc_vfs::WriteMode) -> crate::opsbox_capnp::WriteMode {
    use crate::opsbox_capnp::WriteMode as Mode;
    match how {
        mc_vfs::WriteMode::Replace => Mode::Replace,
        mc_vfs::WriteMode::Append => Mode::Append,
        mc_vfs::WriteMode::Resume => Mode::Resume,
    }
}

pub fn read_mode(how: crate::opsbox_capnp::WriteMode) -> mc_vfs::WriteMode {
    use crate::opsbox_capnp::WriteMode as Mode;
    match how {
        Mode::Replace => mc_vfs::WriteMode::Replace,
        Mode::Append => mc_vfs::WriteMode::Append,
        Mode::Resume => mc_vfs::WriteMode::Resume,
    }
}

pub use mc_vfs::Written;

pub fn write_written(mut out: crate::opsbox_capnp::write_result::Builder, written: &Written) {
    out.set_touched(written.touched);
    out.set_written(written.written);
    if let Some(err) = &written.error {
        write_error(out.reborrow().init_error(), err);
    }
    if let Some(anchor) = written.appended {
        write_anchor(out.reborrow().init_appended(), anchor);
    }
    if !written.attributes.is_empty() {
        write_failures(out.init_attributes(written.attributes.len() as u32), &written.attributes);
    }
}

pub fn read_written(input: crate::opsbox_capnp::write_result::Reader) -> capnp::Result<Written> {
    let error = if input.has_error() { Some(read_error(input.get_error()?)?) } else { None };
    let appended = if input.has_appended() { Some(read_anchor(input.get_appended()?)) } else { None };
    let attributes = if input.has_attributes() { read_failures(input.get_attributes()?)? } else { Vec::new() };
    Ok(Written { touched: input.get_touched(), written: input.get_written(), error, appended, attributes })
}

pub fn write_anchor(mut out: crate::opsbox_capnp::anchor::Builder, anchor: mc_vfs::Anchor) {
    out.set_size(anchor.size);
    if let Some((dev, ino)) = anchor.id {
        out.set_identified(true);
        out.set_dev(dev);
        out.set_ino(ino);
    }
}

pub fn read_anchor(input: crate::opsbox_capnp::anchor::Reader) -> mc_vfs::Anchor {
    mc_vfs::Anchor { size: input.get_size(), id: input.get_identified().then(|| (input.get_dev(), input.get_ino())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Вид місця, якого ця версія не знає, — «не підтримується», а не сира
    /// помилка розбору (codeReview261009 #16): дискримінант поза схемою.
    #[test]
    fn невідомий_вид_місця() {
        let mut message = capnp::message::Builder::new_default();
        write_path(message.init_root::<vfs_path::Builder>(), &VfsPath::Local("/x".into()));
        let mut words = capnp::serialize::write_message_to_words(&message);
        // Сегмент: заголовок (8 байт), корінь-вказівник (8), далі дані
        // структури — дискримінант union першими двома байтами.
        let discriminant = 8 + 8;
        words[discriminant] = 99;
        let reader = capnp::serialize::read_message(&mut words.as_slice(), capnp::message::ReaderOptions::new()).unwrap();
        let err = read_path(reader.get_root::<vfs_path::Reader>().unwrap()).unwrap_err();
        assert_eq!(err.kind, capnp::ErrorKind::Unimplemented);
    }

    /// Помилка з видом — полем `Error`, туди й назад без втрати виду
    /// (codeReview261008 #20, OP-8.10).
    #[test]
    fn помилка_з_видом_полем() {
        // Нові види PT-2.36: `tooLarge` несе розмір полем `size`.
        for err in [VfsError::PermissionDenied, VfsError::Io("x".into()), VfsError::NotFound, VfsError::Changed("replaced".into()), VfsError::TooLarge(1 << 40), VfsError::Live("open".into())] {
            let mut message = capnp::message::Builder::new_default();
            write_error(message.init_root::<error::Builder>(), &err);
            let read = read_error(message.get_root_as_reader::<error::Reader>().unwrap()).unwrap();
            assert_eq!(read, err);
        }
    }

    #[test]
    fn шлях_туди_й_назад() {
        let paths = [
            VfsPath::Local(PathBuf::from(OsString::from_vec(b"/a/\xffb".to_vec()))),
            VfsPath::Archive {
                file: Box::new(VfsPath::Sftp {
                    server: Server {
                        user: Some("u".into()),
                        host: "h".into(),
                        port: Some(2222),
                    },
                    path: "/x.tar".into(),
                }),
                inner: "dir/sub".into(),
            },
        ];
        for path in paths {
            let mut message = capnp::message::Builder::new_default();
            write_path(message.init_root(), &path);
            let root = message.get_root_as_reader::<vfs_path::Reader>().unwrap();
            assert_eq!(read_path(root).unwrap(), path);
        }
    }
}

/// Ключ запиту (PT-2.13): номер вікна і номер запиту від клієнта. Запити,
/// що створюють видимий об'єкт сесії, несуть його, і повтор того самого
/// ключа віддає той самий об'єкт. `window` 0 — ключа нема.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RequestKey {
    pub window: u64,
    pub number: u64,
}

impl RequestKey {
    /// Ключ є.
    pub fn is_some(&self) -> bool {
        self.window != 0
    }
}

pub fn write_key(mut out: crate::opsbox_capnp::request_key::Builder, key: RequestKey) {
    out.set_window(key.window);
    out.set_number(key.number);
}

/// Ключ поля, якого нема (старіший клієнт чи набране на screen Shell), —
/// порожній.
pub fn read_key(input: capnp::Result<crate::opsbox_capnp::request_key::Reader>) -> RequestKey {
    input.map(|key| RequestKey { window: key.get_window(), number: key.get_number() }).unwrap_or_default()
}
