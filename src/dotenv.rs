//! `.env` parser matching Node's `util.parseEnv` / `process.loadEnvFile` rules.

pub fn parse(content: &str, mut emit: impl FnMut(&str, &str)) {
    let filtered;
    let mut text = if content.contains('\r') {
        filtered = content.replace('\r', "");
        trim(&filtered)
    } else {
        trim(content)
    };
    while let Some(first) = text.bytes().next() {
        if first == b'\n' || first == b'#' {
            text = after_line(text, 0);
            continue;
        }
        let Some(eq) = text.find(['=', '\n']) else {
            break;
        };
        if text.as_bytes()[eq] == b'\n' {
            text = trim(&text[eq + 1..]);
            continue;
        }
        let mut key = trim(&text[..eq]);
        text = &text[eq + 1..];
        if text.is_empty() || text.starts_with('\n') {
            emit(key, "");
            continue;
        }
        text = trim(text);
        if key.is_empty() {
            continue;
        }
        if let Some(rest) = key.strip_prefix("export ") {
            key = trim(rest);
        }
        let quote = text.as_bytes().first().copied();
        match quote {
            None => {
                emit(key, "");
                break;
            }
            Some(q @ (b'"' | b'\'' | b'`')) => {
                if let Some(close) = closing_quote(text, q) {
                    let value = &text[1..close];
                    if q == b'"' && value.contains("\\n") {
                        emit(key, &value.replace("\\n", "\n"));
                    } else {
                        emit(key, value);
                    }
                    text = after_line(text, close + 1);
                    continue;
                }
                let end = text.find('\n').unwrap_or(text.len());
                emit(key, &text[..end]);
            }
            Some(_) => {
                let line = &text[..text.find('\n').unwrap_or(text.len())];
                emit(key, trim(line.split('#').next().unwrap_or(line)));
            }
        }
        text = trim(after_line(text, 0));
    }
}

fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n'])
}

fn after_line(text: &str, from: usize) -> &str {
    text[from..]
        .find('\n')
        .map_or("", |i| &text[from + i + 1..])
}

/// The nearest matching quote closes the value unless more text follows it on
/// the line; then prefer the last quote followed by a `#` comment, else the last
/// quote at end of line (npm `dotenv`'s greedy behavior, which Node follows).
fn closing_quote(text: &str, quote: u8) -> Option<usize> {
    let bytes = text.as_bytes();
    let first = 1 + bytes[1..].iter().position(|&c| c == quote)?;
    let line_end = text[first + 1..]
        .find('\n')
        .map_or(text.len(), |i| first + 1 + i);
    let tail = |i: usize| trim(&text[i + 1..line_end]);
    let after_first = tail(first);
    if after_first.is_empty() || after_first.starts_with('#') {
        return Some(first);
    }
    let mut at_eol = None;
    for i in (first + 1..line_end).rev().filter(|&i| bytes[i] == quote) {
        let after = tail(i);
        if after.starts_with('#') {
            return Some(i);
        }
        if after.is_empty() && at_eol.is_none() {
            at_eol = Some(i);
        }
    }
    Some(at_eol.unwrap_or(first))
}

#[cfg(test)]
mod tests {
    fn parse(content: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        super::parse(content, |k, v| out.push((k.into(), v.into())));
        out
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn basic_values_and_comments() {
        assert_eq!(
            parse("# c\nA=1\r\nexport  B = two words # note\nC=\nD\n=x\nE=\"a#b\"\n"),
            pairs(&[("A", "1"), ("B", "two words"), ("C", ""), ("E", "a#b")])
        );
    }

    #[test]
    fn quotes() {
        assert_eq!(
            parse("A=\"x\\ny\"\nB='x\\ny'\nC=`q'\"`\nD=\"multi\nline\"\nE=\"open\nF=1"),
            pairs(&[
                ("A", "x\ny"),
                ("B", "x\\ny"),
                ("C", "q'\""),
                ("D", "multi\nline"),
                ("E", "\"open"),
                ("F", "1"),
            ])
        );
        assert_eq!(
            parse("A=\"say \"hi\"\" # c\nB='it's'"),
            pairs(&[("A", "say \"hi\""), ("B", "it's")])
        );
    }
}
