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

/// R-08, SH-9.3: програма вийшла, не віддавши альтернативний екран, — живі
/// рядки порожні (TM-3.7), а кінцевий текст основного екрана цілий.
#[test]
fn кінцевий_текст_з_основного_екрана_на_альтернативному() {
    let mut emulator = mc_term::emulator(20, 5);
    emulator.feed(b"build ok\r\nlast line\r\n\x1b[?1049hTUI");
    let first = emulator.first_line();
    assert!(emulator.lines(first, 10).unwrap_or_default().is_empty(), "живий запит на альтернативному — порожньо");
    let text: Vec<String> = emulator.final_lines().iter().map(|cells| mc_term::lines::render(cells).text.trim_end().to_string()).collect();
    assert_eq!(text, ["build ok", "last line"]);
}

/// Табуляція — пропуск до наступної межі восьми знакомісць, а не знак у
/// клітинці: рядок журналу (з нього гортання Sht-PgUp) стоїть у тих самих
/// колонках, що й живий екран.
#[test]
fn табуляція_в_рядку_журналу_пробілами() {
    let mut emulator = mc_term::emulator(40, 5);
    emulator.feed(b"\tmodified:   a.txt\r\n");
    let text: Vec<String> = emulator.final_lines().iter().map(|cells| mc_term::lines::render(cells).text.trim_end().to_string()).collect();
    assert_eq!(text[0], "        modified:   a.txt");
}
