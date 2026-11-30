//! Транскрипт chat Claude Code як байти (doc/SPEC-zmc.md §31
//! CS-3.3 — CS-3.5): прибирання старих знімків екрана (CS-5.7). Без файлів.

use serde::Deserialize;

/// Те з запису, що потрібне тут: решту полів serde пропускає не розбираючи.
#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    subtype: Option<String>,
}

fn records(bytes: &[u8]) -> impl Iterator<Item = (usize, Record)> + '_ {
    bytes
        .split(|&b| b == b'\n')
        .enumerate()
        .filter_map(|(ix, line)| serde_json::from_slice::<Record>(line).ok().map(|record| (ix, record)))
}

/// Текст, яким заміняється прибраний знімок.
pub const IMAGE_REMOVED: &str = "[image removed by ZMC]";

/// Знімки екрана до останньої межі стиснення контексту (CS-3.4) — геть:
/// блок `image` у вмісті повідомлення (зокрема в `tool_result`) — текстом
/// [`IMAGE_REMOVED`], `toolUseResult.file.base64` — порожнім рядком.
/// Ланцюжок `uuid` не змінюється. Друге — скільки знімків прибрано.
pub fn strip_images(bytes: &[u8]) -> (Vec<u8>, usize) {
    let Some(boundary) = records(bytes)
        .filter(|(_, r)| r.kind.as_deref() == Some("system") && r.subtype.as_deref() == Some("compact_boundary"))
        .map(|(ix, _)| ix)
        .last()
    else {
        return (bytes.to_vec(), 0);
    };
    let mut removed = 0;
    let mut out = Vec::with_capacity(bytes.len());
    for (ix, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if ix > 0 {
            out.push(b'\n');
        }
        let has_image = ix < boundary && (contains(line, b"\"image\"") || contains(line, b"\"base64\""));
        let stripped = has_image
            .then(|| serde_json::from_slice::<serde_json::Value>(line).ok())
            .flatten()
            .and_then(|mut value| {
                let count = strip_value(&mut value);
                (count > 0).then(|| (serde_json::to_vec(&value).ok(), count))
            });
        match stripped {
            Some((Some(line), count)) => {
                removed += count;
                out.extend_from_slice(&line);
            }
            _ => out.extend_from_slice(line),
        }
    }
    (out, removed)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn strip_value(value: &mut serde_json::Value) -> usize {
    use serde_json::Value;
    let mut count = 0;
    // Картинка лише в `toolUseResult.file.base64`, без блоку image, — теж
    // прибрана картинка (codeReview261006-1100 WGF #46).
    let mut file_only = false;
    if let Some(file) = value.pointer_mut("/toolUseResult/file")
        && let Some(Value::String(data)) = file.get_mut("base64")
        && !data.is_empty()
    {
        data.clear();
        file_only = true;
    }
    let Some(Value::Array(blocks)) = value.pointer_mut("/message/content") else {
        return usize::from(file_only);
    };
    for block in blocks.iter_mut() {
        if block.get("type").and_then(Value::as_str) == Some("image") {
            *block = serde_json::json!({"type": "text", "text": IMAGE_REMOVED});
            count += 1;
        } else if let Some(Value::Array(inner)) = block.get_mut("content") {
            for item in inner.iter_mut() {
                if item.get("type").and_then(Value::as_str) == Some("image") {
                    *item = serde_json::json!({"type": "text", "text": IMAGE_REMOVED});
                    count += 1;
                }
            }
        }
    }
    if count == 0 && file_only { 1 } else { count }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn знімки_до_межі_стиснення() {
        let image = r#"{"type":"user","uuid":"a","message":{"content":[{"type":"tool_result","content":[{"type":"image","source":{"data":"QUJD"}}]}]},"toolUseResult":{"file":{"base64":"QUJD"}}}"#;
        let boundary = r#"{"type":"system","subtype":"compact_boundary","uuid":"b","parentUuid":null}"#;
        let late = image.replace("\"a\"", "\"c\"");
        let text = [image, boundary, &late].join("\n");
        let (out, removed) = strip_images(text.as_bytes());
        assert_eq!(removed, 1);
        let out = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out.split('\n').collect();
        assert!(lines[0].contains(IMAGE_REMOVED) && !lines[0].contains("QUJD"));
        assert_eq!(lines[2], late, "після межі — як було");
        assert_eq!(out.matches("\"uuid\"").count(), 3, "ланцюжок той самий");
        // Без межі нічого не чіпається.
        assert_eq!(strip_images(image.as_bytes()).1, 0);
    }
}
