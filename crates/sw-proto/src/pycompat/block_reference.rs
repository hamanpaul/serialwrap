//! 計畫 C3 的起點逐字元實作；只供 test-fakes 對打，不隨產品編譯。
use std::fmt::Write as _;

pub fn decode_utf8_replace(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    let mut rest = b;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                out.push_str(s);
                break;
            }
            Err(e) => {
                let good = e.valid_up_to();
                out.push_str(String::from_utf8_lossy(&rest[..good]).as_ref());
                out.push('\u{FFFD}');
                let skip = e.error_len().unwrap_or(rest.len() - good);
                rest = &rest[good + skip..];
            }
        }
    }
    out
}


pub fn to_printable(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if (0x20..=0x7e).contains(&byte) {
            out.push(byte as char);
        } else if matches!(byte, b'\t' | b'\n' | b'\r') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
    out
}


pub fn clean_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "");
    let mut out = String::with_capacity(normalized.len());
    let mut index = 0;
    while index < normalized.len() {
        if let Some(end) = ansi_sequence_end(&normalized, index, AnsiMode::CleanText) {
            index = end;
            continue;
        }
        let ch = normalized[index..].chars().next().expect("字元邊界");
        index += ch.len_utf8();
        match ch {
            '\u{08}' | '\u{7f}' => {
                out.pop();
            }
            '\u{07}' => {}
            _ => out.push(ch),
        }
    }
    out
}


pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if let Some(end) = ansi_sequence_end(text, index, AnsiMode::StripAnsi) {
            index = end;
            continue;
        }
        let ch = text[index..].chars().next().expect("字元邊界");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}


#[derive(Clone, Copy)]
enum AnsiMode {
    CleanText,
    StripAnsi,
}

fn ansi_sequence_end(text: &str, start: usize, mode: AnsiMode) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&0x1b) {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'[' {
        let mut i = start + 2;
        match mode {
            AnsiMode::CleanText => {
                while bytes
                    .get(i)
                    .is_some_and(|b| b.is_ascii_digit() || matches!(b, b';' | b'?'))
                {
                    i += 1;
                }
                if bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    return Some(i + 1);
                }
            }
            AnsiMode::StripAnsi => {
                while bytes.get(i).is_some_and(|b| (0x30..=0x3f).contains(b)) {
                    i += 1;
                }
                while bytes.get(i).is_some_and(|b| (0x20..=0x2f).contains(b)) {
                    i += 1;
                }
                if bytes.get(i).is_some_and(|b| (0x40..=0x7e).contains(b)) {
                    return Some(i + 1);
                }
            }
        }
        return None;
    }
    if next == b']' {
        let mut i = start + 2;
        let mut last_string_terminator = None;
        while i < bytes.len() {
            if bytes[i] == 0x07 {
                return Some(i + 1);
            }
            if matches!(mode, AnsiMode::CleanText)
                && bytes[i] == 0x1b
                && bytes.get(i + 1) == Some(&b'\\')
            {
                last_string_terminator = Some(i + 2);
            }
            i += 1;
        }
        return match mode {
            AnsiMode::CleanText => last_string_terminator,
            AnsiMode::StripAnsi => Some(start + 2),
        };
    }
    if matches!(mode, AnsiMode::StripAnsi) && (b'@'..=b'Z').contains(&next) {
        return Some(start + 2);
    }
    if matches!(mode, AnsiMode::StripAnsi) && (b'\\'..=b'_').contains(&next) {
        return Some(start + 2);
    }
    None
}

