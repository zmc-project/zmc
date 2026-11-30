//! Доповнення для Prompt від bash (SPEC §37 SH-7.2): Parent shell
//! рахує його у своєму форку тим самим bash і тими самими специфікаціями, що й
//! Tab у терміналі. Скасований виклик Pult убиває форк разом із дітьми
//! (PT-4.4, `Parent::call`).

use std::rc::Rc;

use crate::parent::{Parent, StartFailure};

/// Дерево процесів `pid` — сигналом `signal`. SIGTERM дає bash запустити trap
/// (фонове доповнення Shell пише запис `killed`, PT-3.15).
pub(crate) fn signal_tree(pid: i32, signal: i32) {
    let mut found = vec![pid];
    let mut index = 0;
    while index < found.len() && found.len() < 256 {
        let current = found[index];
        if let Ok(children) = std::fs::read_to_string(format!("/proc/{current}/task/{current}/children")) {
            found.extend(children.split_whitespace().filter_map(|c| c.parse::<i32>().ok()));
        }
        index += 1;
    }
    for pid in found {
        // SAFETY: сигнал процесу доповнення.
        unsafe { libc::kill(pid, signal) };
    }
}

/// Відповідь — поля через NUL: параметри через кому, початок слова (у знаках),
/// відкрита лапка, далі кандидати як є. Parent не відповів — порожня
/// відповідь, не стартував — причина (PT-4.1).
pub async fn complete(parent: &Rc<Parent>, line: &str, cursor: usize, dir: &std::path::Path) -> Result<Vec<u8>, StartFailure> {
    let point = line.char_indices().nth(cursor).map_or(line.len(), |(byte, _)| byte);
    let fields = vec![line.as_bytes().to_vec(), point.to_string().into_bytes(), crate::vfs_calls::path_bytes(dir)];
    let Some(answer) = parent.call(b"c", fields).await.started()? else { return Ok(Vec::new()) };
    Ok(encode(line, &answer))
}

pub(crate) fn encode(line: &str, json: &[u8]) -> Vec<u8> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let options = value["options"]
        .as_object()
        .map(|options| options.iter().filter(|(_, on)| on.as_bool() == Some(true)).map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(","))
        .unwrap_or_default();
    let word_start = value["word_start"].as_u64().unwrap_or(line.len() as u64) as usize;
    let word_start = line.get(..word_start.min(line.len())).map_or(0, |prefix| prefix.chars().count());
    let mut out = Vec::new();
    out.extend_from_slice(options.as_bytes());
    out.push(0);
    out.extend_from_slice(word_start.to_string().as_bytes());
    out.push(0);
    out.extend_from_slice(value["quote"].as_str().unwrap_or_default().as_bytes());
    out.push(0);
    for candidate in value["candidates"].as_array().into_iter().flatten() {
        if let Some(text) = candidate.as_str() {
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn відповідь_полями() {
        let json = br#"{"word_start":7,"quote":"","candidates":["main","master"],"options":{"nospace":false,"filenames":true}}"#;
        let out = encode("мій m", json);
        let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
        assert_eq!(fields[0], b"filenames");
        // Байт 7 — це знак 4: «мій » — три кириличні знаки по два байти і пробіл.
        assert_eq!(fields[1], b"4");
        assert_eq!(&fields[3..5], &[&b"main"[..], b"master"]);
    }
}
