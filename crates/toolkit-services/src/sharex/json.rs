//! Lenient JSON reading for files written by `Newtonsoft.Json`.
//!
//! `ShareX` writes its settings with `Newtonsoft.Json`, which on read accepts a few things that
//! strict JSON (and `serde_json`) does not. Files edited by hand or by older `ShareX` versions
//! can contain them, so the importer accepts them too:
//!
//! * a UTF-8 byte-order mark;
//! * `//` and `/* */` comments;
//! * trailing commas before `}` and `]`;
//! * `History.json`'s layout: a sequence of objects separated (and ended) by commas, with no
//!   enclosing `[` `]`, because `ShareX` appends one entry at a time.

use serde_json::Value;

/// Strips a BOM, comments and trailing commas, leaving string contents untouched.
pub(crate) fn clean(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            '}' | ']' => {
                let trimmed = out.trim_end().len();
                out.truncate(trimmed);
                if out.ends_with(',') {
                    out.pop();
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Parses one JSON document leniently.
pub(crate) fn parse(text: &str) -> Result<Value, String> {
    serde_json::from_str(&clean(text)).map_err(|e| e.to_string())
}

/// Parses `History.json`: either a JSON array, or `ShareX`'s comma-separated sequence of
/// objects. Returns the values read and, if reading stopped early (a truncated last entry
/// after a crash, for example), why.
pub(crate) fn parse_sequence(text: &str) -> (Vec<Value>, Option<String>) {
    let cleaned = clean(text);
    let body = cleaned.trim();
    if body.starts_with('[') {
        return match serde_json::from_str::<Value>(body) {
            Ok(Value::Array(items)) => (items, None),
            Ok(_) => (Vec::new(), Some("not a list of entries".into())),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
    }
    let mut items = Vec::new();
    let mut rest = body;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.is_empty() {
            return (items, None);
        }
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        match stream.next() {
            Some(Ok(v)) => {
                items.push(v);
                rest = &rest[stream.byte_offset()..];
            }
            Some(Err(e)) => return (items, Some(e.to_string())),
            None => return (items, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerates_bom_comments_and_trailing_commas() {
        let text =
            "\u{feff}{ // comment\n \"a\": [1, 2,], /* block */ \"b\": \"x,}// not a comment\",\n}";
        let v = parse(text).unwrap();
        assert_eq!(v["a"], serde_json::json!([1, 2]));
        assert_eq!(v["b"], "x,}// not a comment");
    }

    #[test]
    fn escaped_quotes_stay_inside_strings() {
        let v = parse(r#"{"a": "say \"hi\", }", }"#).unwrap();
        assert_eq!(v["a"], "say \"hi\", }");
    }

    #[test]
    fn reads_history_sequences_and_arrays() {
        let (items, err) = parse_sequence("{\"a\":1},\r\n{\"a\":2},\r\n");
        assert_eq!(items.len(), 2);
        assert!(err.is_none());
        let (items, err) = parse_sequence("[{\"a\":1},{\"a\":2},]");
        assert_eq!(items.len(), 2);
        assert!(err.is_none());
        let (items, err) = parse_sequence("{\"a\":1},\n{\"a\":");
        assert_eq!(items.len(), 1);
        assert!(err.is_some(), "a truncated last entry is reported");
        assert_eq!(parse_sequence("").0, Vec::<Value>::new());
    }
}
