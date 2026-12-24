//! Кадр протоколу (CMD-SPEC §3.2): запит — елементи UTF-8, кожен завершений
//! NUL, кінець — порожній елемент; далі, для аргументу `data`, — сирі байти до
//! закриття запису клієнтом. Відповідь — рядок статусу, потім елементи.

use std::io::{self, BufRead, Read, Write};

/// Версія протоколу — перший елемент запиту.
pub const VERSION: &str = "zmc/1";

/// Статус відповіді (CI-3.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    Failed = 1,
    BadRequest = 2,
    Busy = 3,
    Version = 4,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub command: String,
    pub args: Vec<String>,
    /// Байти після порожнього елемента — лише для команди з аргументом `data`.
    pub data: Option<Vec<u8>>,
}

/// Відмова: статус і повідомлення.
pub type Refusal = (Status, String);

/// Один елемент до NUL. `None` — кінець потоку до NUL.
fn element(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.read_until(0, &mut bytes)?;
    if bytes.last() != Some(&0) {
        return Ok(None);
    }
    bytes.pop();
    Ok(Some(bytes))
}

/// Читає запит. `takes_data` — чи має команда аргумент `data` (тоді після
/// порожнього елемента йдуть сирі байти). Запит іде вікну одним
/// повідомленням, тож межа `limit` — на весь запит, елементи й дані разом:
/// понад неї — відмова «request too large», і далі запит не читається
/// (CI-3.8, R-145).
pub fn read_request(
    reader: &mut impl BufRead,
    takes_data: impl Fn(&str) -> bool,
    limit: usize,
) -> Result<Request, Refusal> {
    let bad = |text: &str| (Status::BadRequest, text.to_string());
    let too_large = || bad(&format!("request too large: more than {limit} bytes"));
    let mut reader = reader.take((limit as u64).saturating_add(1));
    let mut items = Vec::new();
    loop {
        let item = element(&mut reader).map_err(|err| bad(&err.to_string()))?;
        let item = match item {
            Some(item) => item,
            None if reader.limit() == 0 => return Err(too_large()),
            None => return Err(bad("truncated request")),
        };
        if item.is_empty() {
            break;
        }
        items.push(String::from_utf8(item).map_err(|_| bad("request is not UTF-8"))?);
    }
    if reader.limit() == 0 {
        return Err(too_large());
    }
    let mut items = items.into_iter();
    let version = items.next().unwrap_or_default();
    if version != VERSION {
        return Err((Status::Version, format!("unsupported protocol version; supported: {VERSION}")));
    }
    let command = items.next().ok_or_else(|| bad("no command"))?;
    let args: Vec<String> = items.collect();
    let data = if takes_data(&command) {
        let mut data = Vec::new();
        reader.read_to_end(&mut data).map_err(|err| bad(&err.to_string()))?;
        if reader.limit() == 0 {
            return Err(too_large());
        }
        Some(data)
    } else {
        None
    };
    Ok(Request { command, args, data })
}

/// Пише запит (клієнт і тести).
pub fn write_request(writer: &mut impl Write, command: &str, args: &[String], data: Option<&[u8]>) -> io::Result<()> {
    let mut frame = Vec::new();
    for item in std::iter::once(VERSION).chain(std::iter::once(command)).chain(args.iter().map(String::as_str)) {
        frame.extend_from_slice(item.as_bytes());
        frame.push(0);
    }
    frame.push(0);
    if let Some(data) = data {
        frame.extend_from_slice(data);
    }
    writer.write_all(&frame)
}

/// Пише відповідь. Повідомлення — один рядок: переноси в ньому стають `; `.
pub fn write_response(writer: &mut impl Write, status: Status, message: &str, items: &[String]) -> io::Result<()> {
    let message = message.trim_end().replace('\n', "; ");
    let mut frame = format!("{} {message}\n", status as u8).into_bytes();
    for item in items {
        frame.extend_from_slice(item.as_bytes());
        frame.push(0);
    }
    writer.write_all(&frame)
}

/// Розбирає відповідь: статус, повідомлення, елементи.
pub fn read_response(reader: &mut impl BufRead) -> io::Result<(u8, String, Vec<String>)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "malformed response");
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let line = line.strip_suffix('\n').ok_or_else(invalid)?;
    let (status, message) = line.split_once(' ').ok_or_else(invalid)?;
    let status = status.parse().map_err(|_| invalid())?;
    let mut items = Vec::new();
    while let Some(item) = element(reader)? {
        items.push(String::from_utf8_lossy(&item).into_owned());
    }
    Ok((status, message.to_string(), items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn запит_туди_й_назад() {
        let mut frame = Vec::new();
        write_request(&mut frame, "Cd", &["/tmp".into()], None).unwrap();
        assert_eq!(frame, b"zmc/1\0Cd\0/tmp\0\0");
        let request = read_request(&mut &frame[..], |_| false, usize::MAX).unwrap();
        assert_eq!(request.command, "Cd");
        assert_eq!(request.args, ["/tmp"]);
        assert_eq!(request.data, None);
    }

    #[test]
    fn дані_після_порожнього_елемента() {
        let mut frame = Vec::new();
        write_request(&mut frame, "ViewData", &[], Some(b"a\0b\n")).unwrap();
        let request = read_request(&mut &frame[..], |c| c == "ViewData", usize::MAX).unwrap();
        assert_eq!(request.data.as_deref(), Some(&b"a\0b\n"[..]));
    }

    #[test]
    fn інша_версія_і_обрізаний_запит() {
        let err = read_request(&mut &b"zmc/2\0Get\0\0"[..], |_| false, usize::MAX).unwrap_err();
        assert_eq!(err.0, Status::Version);
        let err = read_request(&mut &b"zmc/1\0Get\0dir"[..], |_| false, usize::MAX).unwrap_err();
        assert_eq!(err.0, Status::BadRequest);
    }

    #[test]
    fn межа_на_весь_запит() {
        let mut frame = Vec::new();
        let paths: Vec<String> = (0..10).map(|i| format!("/path/{i}")).collect();
        write_request(&mut frame, "Panelize", &paths, None).unwrap();
        let fits = read_request(&mut &frame[..], |_| false, frame.len());
        assert!(fits.is_ok());
        let err = read_request(&mut &frame[..], |_| false, frame.len() - 1).unwrap_err();
        assert!(err.1.starts_with("request too large"), "{}", err.1);
        let mut frame = Vec::new();
        write_request(&mut frame, "ViewData", &[], Some(&[b'x'; 100])).unwrap();
        assert!(read_request(&mut &frame[..], |_| true, frame.len()).is_ok());
        let err = read_request(&mut &frame[..], |_| true, frame.len() - 1).unwrap_err();
        assert!(err.1.starts_with("request too large"), "{}", err.1);
    }

    #[test]
    fn відповідь() {
        let mut frame = Vec::new();
        write_response(&mut frame, Status::Failed, "no\nway", &["a\nb".into(), "c".into()]).unwrap();
        assert_eq!(frame, b"1 no; way\na\nb\0c\0");
        let (status, message, items) = read_response(&mut &frame[..]).unwrap();
        assert_eq!((status, message.as_str()), (1, "no; way"));
        assert_eq!(items, ["a\nb", "c"]);
    }
}
