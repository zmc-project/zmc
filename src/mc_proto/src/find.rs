//! Пошук файлів (`mc_find`) у протоколі.

use capnp::Result;

use crate::convert::{read_path, text, write_path};
use crate::opsbox_capnp::{find_hit, find_query};

pub fn write_query(mut out: find_query::Builder<'_>, query: &mc_find::Query) {
    write_path(out.reborrow().init_start(), &query.start);
    out.set_name_mask(query.name_mask.as_str());
    out.set_shell_patterns(query.shell_patterns);
    out.set_name_case_sensitive(query.name_case_sensitive);
    out.set_recursive(query.recursive);
    out.set_follow_symlinks(query.follow_symlinks);
    out.set_skip_hidden(query.skip_hidden);
    let mut list = out.reborrow().init_ignore_dirs(query.ignore_dirs.len() as u32);
    for (index, dir) in query.ignore_dirs.iter().enumerate() {
        list.set(index as u32, dir.as_str());
    }
    out.set_content(query.content.as_str());
    out.set_content_regex(query.content_regex);
    out.set_content_case_sensitive(query.content_case_sensitive);
    out.set_whole_words(query.whole_words);
    out.set_first_hit(query.first_hit);
}

pub fn read_query(input: find_query::Reader<'_>) -> Result<mc_find::Query> {
    let mut ignore_dirs = Vec::new();
    for dir in input.get_ignore_dirs()?.iter() {
        ignore_dirs.push(text(dir?)?);
    }
    Ok(mc_find::Query {
        start: read_path(input.get_start()?)?,
        name_mask: text(input.get_name_mask()?)?,
        shell_patterns: input.get_shell_patterns(),
        name_case_sensitive: input.get_name_case_sensitive(),
        recursive: input.get_recursive(),
        follow_symlinks: input.get_follow_symlinks(),
        skip_hidden: input.get_skip_hidden(),
        ignore_dirs,
        content: text(input.get_content()?)?,
        content_regex: input.get_content_regex(),
        content_case_sensitive: input.get_content_case_sensitive(),
        whole_words: input.get_whole_words(),
        first_hit: input.get_first_hit(),
    })
}

pub fn write_hit(mut out: find_hit::Builder<'_>, hit: &mc_find::Hit) {
    write_path(out.reborrow().init_dir(), &hit.dir);
    out.set_name(hit.name.as_encoded_bytes());
    if let Some(line) = hit.line {
        out.set_line(line as u64);
        out.set_has_line(true);
    }
    out.set_is_dir(hit.is_dir);
}

pub fn read_hit(input: find_hit::Reader<'_>) -> Result<mc_find::Hit> {
    Ok(mc_find::Hit {
        dir: read_path(input.get_dir()?)?,
        name: <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(input.get_name()?).to_os_string(),
        line: input.get_has_line().then_some(input.get_line() as usize),
        is_dir: input.get_is_dir(),
    })
}
