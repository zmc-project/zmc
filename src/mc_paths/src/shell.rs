//! Слово для shell (archReview261122 П6, `ShellLine`): одне правило лапок для
//! всіх, хто складає рядок для `sh` чи bash — локально, на хості, на сервері.
//! Слово складається з байтів імені (SPEC path-forms PF-3.1, DR-508): байт не в
//! UTF-8 стає `"$(printf '\ooo')"` — так його розуміють і bash, і `/bin/sh`
//! (dash не знає `$'…'`); рядок для shell лишається текстом.

/// `text` одним словом shell: в одинарних лапках, а сама одинарна лапка —
/// `'\''`. Так і порожній рядок лишається словом.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Байти одним словом shell: шматки в UTF-8 — в одинарних лапках, як
/// [`quote`], байт не в UTF-8 — `printf`.
pub fn quote_bytes(bytes: &[u8]) -> String {
    let mut out = String::new();
    chunks(bytes, |chunk| match chunk {
        Chunk::Text(text) => out.push_str(&quote(text)),
        Chunk::Byte(byte) => out.push_str(&printf_byte(byte)),
    });
    if out.is_empty() { quote("") } else { out }
}

/// `name_quote` MC (`util.c`): кожен особливий знак — з `\`, `-` на початку —
/// `./`, `~` і `#` на початку — з `\`; перевід рядка — в одинарних лапках
/// (`\` перед ним — продовження рядка, R-07). Байт не в UTF-8 — `printf`.
pub fn name_quote(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 8);
    if bytes.first() == Some(&b'-') {
        out.push_str("./");
    }
    chunks(bytes, |chunk| match chunk {
        Chunk::Text(text) => {
            for c in text.chars() {
                if c == '\n' {
                    out.push_str("'\n'");
                    continue;
                }
                match c {
                    '\'' | '\\' | '\r' | '\t' | '"' | ';' | ' ' | '?' | '|' | '[' | ']' | '{' | '}' | '<' | '>' | '`' | '!'
                    | '$' | '&' | '*' | '(' | ')' => out.push('\\'),
                    '~' | '#' if out.is_empty() => out.push('\\'),
                    _ => {}
                }
                out.push(c);
            }
        }
        Chunk::Byte(byte) => out.push_str(&printf_byte(byte)),
    });
    out
}

fn printf_byte(byte: u8) -> String {
    format!("\"$(printf '\\{byte:03o}')\"")
}

enum Chunk<'a> {
    Text(&'a str),
    Byte(u8),
}

/// Байти — шматками тексту й окремими байтами не в UTF-8.
fn chunks(bytes: &[u8], mut each: impl FnMut(Chunk<'_>)) {
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                each(Chunk::Text(text));
                break;
            }
            Err(err) => {
                let (good, bad) = rest.split_at(err.valid_up_to());
                if let Ok(text) = std::str::from_utf8(good)
                    && !text.is_empty()
                {
                    each(Chunk::Text(text));
                }
                let skip = err.error_len().unwrap_or(bad.len()).max(1);
                for byte in bad.iter().take(skip) {
                    each(Chunk::Byte(*byte));
                }
                rest = bad.get(skip..).unwrap_or_default();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn лапки() {
        assert_eq!(super::quote("a b"), "'a b'");
        assert_eq!(super::quote("it's"), "'it'\\''s'");
        assert_eq!(super::quote(""), "''");
        assert_eq!(super::quote_bytes(b""), "''");
    }

    #[test]
    fn екранування_як_name_quote() {
        assert_eq!(super::name_quote(b"-x y"), "./-x\\ y");
        assert_eq!(super::name_quote(b"~home"), "\\~home");
        assert_eq!(super::name_quote(b"a~b"), "a~b");
    }

    /// PF-3.1: байти не в UTF-8 і перевід рядка доходять до `sh` і bash тими
    /// самими байтами — обома правилами.
    #[test]
    fn байти_доходять_до_shell() {
        let name: &[u8] = b"caf\xe9 \xff\xfe it's\nx";
        for shell in ["sh", "bash"] {
            for word in [super::quote_bytes(name), super::name_quote(name)] {
                let out = std::process::Command::new(shell).arg("-c").arg(format!("printf %s {word}")).output().unwrap();
                assert_eq!(out.stdout, name, "{shell}: {word}");
            }
        }
    }
}
