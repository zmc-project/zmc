//! `zmc-opsbox` — частина ZMC, що працює на хості (doc/SPEC-zmc.md §30):
//! один процес на обліковий запис (P-4.3).
//!
//! - `serve` — Opsbox;
//! - `ensure [--build ЗБІРКА]` — запустити Opsbox, якщо його нема, і
//!   надрукувати шлях його сокета; `--build` — нова сесія для Pult цієї
//!   збірки: Opsbox іншої збірки заміщає лише Pult збірки самого бінарника
//!   (P-5.5, WB-4.1);
//! - `version` — версія збірки.
//!
//! Запущений самим `ssh` як `SSH_ASKPASS`, він несе питання `ssh` тому, хто
//! підключається (`mc_vfs::ssh`).

fn main() -> anyhow::Result<()> {
    if let Some(code) = mc_vfs::ssh::askpass() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve"] => mc_opsbox::serve(),
        ["ensure"] => ensure(None),
        ["ensure", "--build", build] => ensure(Some(build)),
        ["version"] => {
            println!("{}", mc_proto::BUILD);
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("zmc-opsbox {}", mc_proto::BUILD);
            Ok(())
        }
        ["-h" | "--help"] => {
            println!("usage: zmc-opsbox serve|ensure [--build BUILD]|version");
            Ok(())
        }
        _ => anyhow::bail!("usage: zmc-opsbox serve|ensure [--build BUILD]|version"),
    }
}

/// Свій бінарник на диску: `serve` — тієї збірки, що стоїть за шляхом зараз
/// (DR-389).
fn ensure(build: Option<&str>) -> anyhow::Result<()> {
    let exe = mc_paths::install::exe().ok_or_else(|| anyhow::anyhow!("cannot find the zmc-opsbox binary"))?;
    println!("{}", mc_opsbox::ensure(&exe, build)?.display());
    Ok(())
}
