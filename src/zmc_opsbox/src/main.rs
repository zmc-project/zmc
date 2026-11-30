//! `zmc-opsbox` — частина ZMC, що працює на хості (doc/SPEC-zmc.md §30):
//! один процес на обліковий запис (P-4.3).
//!
//! - `serve` — Opsbox;
//! - `attach [СЕСІЯ]` — stdio ↔ сокет Opsbox, з запуском, якщо його нема;
//!   номер сесії — повторне підключення до неї;
//! - `version` — версія збірки.

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve"] => mc_opsbox::serve(),
        ["attach"] => mc_opsbox::attach(&std::env::current_exe()?, None),
        ["attach", session] => mc_opsbox::attach(&std::env::current_exe()?, Some(session.parse()?)),
        ["version"] => {
            println!("{}", mc_proto::BUILD);
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("zmc-opsbox {}", mc_proto::BUILD);
            Ok(())
        }
        ["-h" | "--help"] => {
            println!("usage: zmc-opsbox serve|attach [SESSION]|version");
            Ok(())
        }
        _ => anyhow::bail!("usage: zmc-opsbox serve|attach [SESSION]|version"),
    }
}
