//! Швидкість (TM-7.3): `seq 3000000` і великий лог з кольорами — через кожну
//! реалізацію і, для порівняння, прямо в `alacritty_terminal` без обгортки.
//! Межа: не повільніша за пряму більше, ніж на розкид прогонів прямої.
//! Звичайний прогін тестів його не ганяє:
//! `cargo test -p mc_term --release -- --ignored speed`.

#[test]
#[ignore]
fn speed() {
    let mut failed = Vec::new();
    for (name, make) in mc_term::emulators() {
        for speed in mc_term::conformance::speed(make) {
            eprintln!("{}: пряма {:?} ± {:?}, {name} {:?}", speed.stream, speed.direct, speed.spread, speed.ours);
            if speed.slower() {
                failed.push(format!("{}: {name} {:?} повільніша за пряму {:?} ± {:?}", speed.stream, speed.ours, speed.direct, speed.spread));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
