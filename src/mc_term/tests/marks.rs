//! Мітки OSC 133 і наскрізні номери логічних рядків (TM-7.1) — на
//! трейт, для кожної реалізації крейта, що вміє мітки. Самі перевірки — у
//! `mc_term::conformance` (TM-7.1).

#[test]
fn мітки_й_номери() {
    let mut failed = Vec::new();
    for (name, make) in mc_term::emulators() {
        if !make(10, 5).supports().marks {
            continue;
        }
        for (check, run) in mc_term::conformance::CHECKS {
            if let Err(err) = run(make) {
                failed.push(format!("{name}: {check}: {err}"));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
