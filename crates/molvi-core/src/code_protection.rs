//! Preserve Markdown inline/fenced code byte-for-byte while transforming prose.
fn spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(relative) = text[at..].find('`') {
        let start = at + relative;
        let count = text[start..].bytes().take_while(|b| *b == b'`').count();
        let delimiter = &text[start..start + count];
        let end = text[start + count..]
            .find(delimiter)
            .map(|n| start + count + n + count)
            .unwrap_or(text.len());
        spans.push((start, end));
        at = end;
        if at == text.len() {
            break;
        }
    }
    spans
}
pub fn map_prose(text: &str, mut transform: impl FnMut(&str) -> String) -> String {
    let mut prose = |part: &str| {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return part.to_string();
        }
        let leading = part.len() - part.trim_start().len();
        let trailing = part.trim_end().len();
        format!(
            "{}{}{}",
            &part[..leading],
            transform(trimmed),
            &part[trailing..]
        )
    };
    let mut output = String::new();
    let mut at = 0;
    for (start, end) in spans(text) {
        output.push_str(&prose(&text[at..start]));
        output.push_str(&text[start..end]);
        at = end;
    }
    output.push_str(&prose(&text[at..]));
    output
}
pub fn preserved(original: &str, output: &str) -> bool {
    let mut at = 0;
    for (start, end) in spans(original) {
        let Some(found) = output[at..].find(&original[start..end]) else {
            return false;
        };
        at += found + end - start;
    }
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn code_and_unclosed_fences_survive_prose_edits() {
        let input = "hello `let x = 1` world\n```rust\nfoo()\n``` tail";
        let output = map_prose(input, |s| s.to_uppercase());
        assert!(output.contains("HELLO `let x = 1` WORLD"));
        assert!(preserved(input, &output));
        assert!(!preserved(input, &output.replace("foo()", "bar()")));
        assert_eq!(
            map_prose("hi `unfinished", |s| s.to_uppercase()),
            "HI `unfinished"
        );
    }
}
