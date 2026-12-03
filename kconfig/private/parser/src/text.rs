//! Byte-string operations with the semantics of Python's `str` methods, so
//! that the generators read values as the Python backend read them.

/// The characters `str.split()` and `str.strip()` treat as whitespace, as
/// UTF-8.
const WHITESPACE: &[&[u8]] = &[
    b" ",
    b"\t",
    b"\n",
    b"\r",
    b"\x0b",
    b"\x0c",
    b"\x1c",
    b"\x1d",
    b"\x1e",
    b"\x1f",
    b"\xc2\x85",
    b"\xc2\xa0",
    b"\xe1\x9a\x80",
    b"\xe2\x80\x80",
    b"\xe2\x80\x81",
    b"\xe2\x80\x82",
    b"\xe2\x80\x83",
    b"\xe2\x80\x84",
    b"\xe2\x80\x85",
    b"\xe2\x80\x86",
    b"\xe2\x80\x87",
    b"\xe2\x80\x88",
    b"\xe2\x80\x89",
    b"\xe2\x80\x8a",
    b"\xe2\x80\xa8",
    b"\xe2\x80\xa9",
    b"\xe2\x80\xaf",
    b"\xe2\x81\x9f",
    b"\xe3\x80\x80",
];

fn starts_with_any<'a>(text: &[u8], table: &[&'a [u8]]) -> Option<&'a [u8]> {
    table.iter().copied().find(|item| text.starts_with(item))
}

/// The entries of `WHITESPACE` that are one ASCII byte, as a set; the rest
/// begin with a byte in `NON_ASCII_LEADS`. Most bytes are neither, and
/// settle in one lookup instead of a walk of the table.
const fn byte_set(entries: &[&[u8]]) -> [bool; 128] {
    let mut set = [false; 128];
    let mut i = 0;
    while i < entries.len() {
        if entries[i].len() == 1 {
            set[entries[i][0] as usize] = true;
        }
        i += 1;
    }
    set
}

const ASCII_WHITESPACE: [bool; 128] = byte_set(WHITESPACE);
const NON_ASCII_LEADS: &[u8] = &[0xc2, 0xe1, 0xe2, 0xe3];

/// The whitespace `text` starts with, as `starts_with_any(text, WHITESPACE)`.
fn whitespace_prefix(text: &[u8]) -> Option<&'static [u8]> {
    match text.first() {
        None => None,
        Some(&b) if b < 0x80 && !ASCII_WHITESPACE[b as usize] => None,
        Some(&b) if b >= 0x80 && !NON_ASCII_LEADS.contains(&b) => None,
        _ => starts_with_any(text, WHITESPACE),
    }
}

/// `text.lstrip()`.
pub fn lstrip(text: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < text.len() {
        match whitespace_prefix(&text[i..]) {
            Some(space) => i += space.len(),
            None => break,
        }
    }
    &text[i..]
}

/// `text.split()`: the whitespace-separated words.
pub fn split_words(text: &[u8]) -> Vec<&[u8]> {
    let mut words = Vec::new();
    let mut rest = lstrip(text);
    while !rest.is_empty() {
        let mut end = 0;
        while end < rest.len() && whitespace_prefix(&rest[end..]).is_none() {
            end += 1;
        }
        words.push(&rest[..end]);
        rest = lstrip(&rest[end..]);
    }
    words
}

/// Whether `text` is `[A-Za-z0-9_-]+`.
pub fn is_word(text: &[u8]) -> bool {
    !text.is_empty()
        && text
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `int(text)`, as a canonical decimal string; None where Python raises.
pub fn python_int(text: &[u8]) -> Option<String> {
    let trimmed = lstrip(text);
    let mut end = trimmed.len();
    while end > 0 && starts_with_any(&trimmed[end - 1..], WHITESPACE).is_some() {
        end -= 1;
    }
    let trimmed = &trimmed[..end];
    let (negative, digits) = match trimmed.first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if digits.is_empty()
        || !digits[0].is_ascii_digit()
        || !digits[digits.len() - 1].is_ascii_digit()
    {
        return None;
    }
    let mut value = String::new();
    let mut previous_underscore = false;
    for &b in digits {
        if b == b'_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
        } else if b.is_ascii_digit() {
            previous_underscore = false;
            value.push(b as char);
        } else {
            return None;
        }
    }
    let value = value.trim_start_matches('0');
    if value.is_empty() {
        return Some("0".to_string());
    }
    Some(if negative {
        format!("-{}", value)
    } else {
        value.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ints() {
        assert_eq!(python_int(b" 42 ").as_deref(), Some("42"));
        assert_eq!(python_int(b"-007").as_deref(), Some("-7"));
        assert_eq!(python_int(b"1_000").as_deref(), Some("1000"));
        assert_eq!(python_int(b"-0").as_deref(), Some("0"));
        assert_eq!(python_int(b"0x10"), None);
        assert_eq!(python_int(b""), None);
        assert_eq!(python_int(b"1__0"), None);
    }
}
