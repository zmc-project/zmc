//! Відомості про хост, на якому працює процес: таблиці користувачів і груп,
//! права поточного користувача. Їх читає Opsbox і віддає Pult у
//! рукостисканні (doc/SPEC-zmc.md §30 P-6.1): Pult своєї машини для
//! цього не читає.

/// Користувачі хоста: `/etc/passwd` напряму — getpwent тягне стан libc, а
/// потрібен лише список.
pub fn users() -> Vec<(u32, String)> {
    read_id_table("/etc/passwd")
}

/// Групи хоста (`/etc/group`).
pub fn groups() -> Vec<(u32, String)> {
    read_id_table("/etc/group")
}

/// Effective uid і групи процесу разом з effective gid (`get_user_permissions`
/// MC): з ними панель рахує, чия тріада прав стосується людини.
pub fn identity() -> (u32, Vec<u32>) {
    // SAFETY: getgroups / geteuid / getegid не мають передумов; буфер — рівно
    // того розміру, що повідомив перший виклик.
    unsafe {
        let n = libc::getgroups(0, std::ptr::null_mut()).max(0);
        let mut groups = vec![0 as libc::gid_t; n as usize];
        let n = libc::getgroups(n, groups.as_mut_ptr()).max(0);
        groups.truncate(n as usize);
        groups.push(libc::getegid());
        (libc::geteuid(), groups)
    }
}

fn read_id_table(path: &str) -> Vec<(u32, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<(u32, String)> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?.to_string();
            let id = fields.nth(1)?.parse().ok()?;
            Some((id, name))
        })
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out.dedup_by(|a, b| a.1 == b.1);
    out
}
