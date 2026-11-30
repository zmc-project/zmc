//! Процеси, від'єднані від того, хто їх запустив (bigjob pult-opsbox P-4.1,
//! P-4.5): Opsbox, мультиплексор SSH, нове вікно ZMC.

/// Запускає `command` від'єднаним: подвійний `fork` і `setsid`. Проміжний
/// процес одразу виходить і тут же забирається, тож новий процес із самого
/// початку належить init, а не висить у дереві під запускачем і не лишає
/// зомбі, коли завершиться.
pub fn spawn_detached(command: &mut std::process::Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: між fork і exec — лише fork, _exit і setsid, async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            match libc::fork() {
                -1 => return Err(std::io::Error::last_os_error()),
                0 => {}
                _ => libc::_exit(0),
            }
            libc::setsid();
            Ok(())
        });
    }
    command.spawn()?.wait()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn онук_init() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("ppid");
        super::spawn_detached(std::process::Command::new("sh").arg("-c").arg(format!("sleep 0.2; ps -o ppid= -p $$ > {}", out.display()))).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(800));
        let ppid: u32 = std::fs::read_to_string(&out).unwrap().trim().parse().unwrap();
        assert_ne!(ppid, std::process::id());
    }
}
