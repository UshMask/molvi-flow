//! Position-aware typographic quotes and balancing — a port of the old Voica Quotes.cs.
//!
//! Straight quotes become guillemets by position, and only when the text contains Cyrillic:
//! guillemets are Russian typography, so an English dictation keeps its straight quotes.
//!
//! Balancing then removes marks that cannot be part of a pair: a surplus closing quote (or, better,
//! a premature one that closed a quotation early) and an unpaired opening quote. The C# original
//! removed an unclosed opener; this port closes a lone opener when nothing paired at all, because
//! the Rust-facing contract asks for an unterminated quote to be closed. When other quotes already
//! paired, an extra opener is ambiguous and is dropped instead.

const BACKTICK: char = '\u{0060}';

fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&c)
}

fn contains_cyrillic(text: &str) -> bool {
    text.chars().any(is_cyrillic)
}

/// Straight quotes become guillemets, by position. The side is decided by the neighbours, the way
/// text editors do it: after the start of the text, a space, a colon, a bracket or a dash and before
/// a letter it opens, otherwise it closes. Quotes inside backtick-delimited code spans are left as
/// they are, and already typographic quotes are not touched.
fn smart(text: &str) -> String {
    if !contains_cyrillic(text) {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut in_code = false;
    for (index, &ch) in chars.iter().enumerate() {
        if ch == BACKTICK {
            in_code = !in_code;
            out.push(ch);
            continue;
        }
        if ch != '"' {
            out.push(ch);
            continue;
        }
        if in_code {
            out.push(ch);
            continue;
        }
        let before = if index > 0 { chars[index - 1] } else { ' ' };
        let after = if index + 1 < chars.len() {
            chars[index + 1]
        } else {
            ' '
        };
        let opening = matches!(
            before,
            ' ' | ':' | '(' | '[' | '{' | '\n' | '\t' | '-' | '\u{2013}' | '\u{2014}'
        ) && after.is_alphabetic();
        // The engine often forgets the space after a colon before a quote: в ответ:"Давай.
        if opening && before == ':' {
            out.push(' ');
        }
        out.push(if opening { '«' } else { '»' });
    }
    out
}

/// A closing quote looks premature when a comma follows it and the sentence carries on in lower
/// case: the phrase has not ended, so the quotation probably has not either.
fn is_premature(chars: &[char], at: usize) -> bool {
    let mut next = at + 1;
    if next >= chars.len() || chars[next] != ',' {
        return false;
    }
    next += 1;
    while next < chars.len() && chars[next] == ' ' {
        next += 1;
    }
    next < chars.len() && chars[next].is_lowercase()
}

/// Balances quotes and replaces straight quotes with typographic ones.
pub fn balance_quotes(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = smart(input).chars().collect();
    let mut open: Vec<usize> = Vec::new();
    let mut matched: Vec<usize> = Vec::new();
    let mut unmatched: Vec<usize> = Vec::new();
    let mut strays = vec![false; chars.len()];

    for (index, &ch) in chars.iter().enumerate() {
        if ch == '«' {
            open.push(index);
        } else if ch == '»' {
            if open.is_empty() {
                unmatched.push(index); // closed what was never opened
            } else {
                open.pop();
                matched.push(index);
            }
        }
    }

    for extra in unmatched {
        // A surplus closing quote costs something, and which one to drop depends on the meaning.
        // If one of the already paired closers looks premature, that one goes: the quotation is in
        // fact longer and the surplus mark is what really closes it. With no premature closer
        // around, the surplus one is itself the mistake and it goes.
        let premature = matched
            .iter()
            .copied()
            .find(|&at| !strays[at] && is_premature(&chars, at));
        strays[premature.unwrap_or(extra)] = true;
    }

    if open.len() == 1 && matched.is_empty() {
        // Nothing was paired at all: this is an unterminated quotation, so close it.
        let mut out: String = chars
            .iter()
            .enumerate()
            .filter(|(index, _)| !strays[*index])
            .map(|(_, ch)| *ch)
            .collect();
        out = out.trim_end().to_string();
        out.push('»');
        return out;
    }

    for index in open {
        strays[index] = true; // opened and never closed
    }

    if !strays.iter().any(|&stray| stray) {
        return chars.into_iter().collect();
    }
    chars
        .iter()
        .enumerate()
        .filter(|(index, _)| !strays[*index])
        .map(|(_, ch)| *ch)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_closes_by_position() {
        assert_eq!(
            balance_quotes("Он сказал \"да\" вчера"),
            "Он сказал «да» вчера"
        );
        assert_eq!(
            balance_quotes("\"Первый\" и \"второй\""),
            "«Первый» и «второй»"
        );
    }

    #[test]
    fn english_text_keeps_its_straight_quotes() {
        assert_eq!(
            balance_quotes("He said \"yes\" today"),
            "He said \"yes\" today"
        );
    }

    #[test]
    fn adds_a_space_after_a_colon_before_a_quote() {
        assert_eq!(balance_quotes("в ответ:\"Давай\""), "в ответ: «Давай»");
    }

    #[test]
    fn drops_the_surplus_closing_quote() {
        assert_eq!(
            balance_quotes("Он сказал \"да\". Потом ушёл\""),
            "Он сказал «да». Потом ушёл"
        );
    }

    #[test]
    fn drops_a_premature_closer_instead_of_the_surplus_one() {
        assert_eq!(
            balance_quotes("«Да\", это стопроцентный вариант\""),
            "«Да, это стопроцентный вариант»"
        );
    }

    #[test]
    fn balanced_typographic_text_is_left_alone() {
        assert_eq!(balance_quotes("Он сказал «да»."), "Он сказал «да».");
        assert_eq!(balance_quotes("Plain english text."), "Plain english text.");
    }

    #[test]
    fn closes_a_lone_unterminated_opener() {
        assert_eq!(
            balance_quotes("сказал: \"На, занимайся"),
            "сказал: «На, занимайся»"
        );
    }

    #[test]
    fn drops_an_extra_opener_when_other_quotes_paired() {
        assert_eq!(
            balance_quotes("«Дальше «второй» абзац"),
            "Дальше «второй» абзац"
        );
    }

    #[test]
    fn leaves_apostrophes_and_code_alone() {
        assert_eq!(
            balance_quotes("Это \"тест\", don't worry"),
            "Это «тест», don't worry"
        );
        assert_eq!(
            balance_quotes("вызов \u{0060}print(\"hi\")\u{0060} в коде"),
            "вызов \u{0060}print(\"hi\")\u{0060} в коде"
        );
    }

    #[test]
    fn opens_after_a_dash() {
        assert_eq!(balance_quotes("это —\"да\""), "это —«да»");
    }

    #[test]
    fn handles_empty_input() {
        assert_eq!(balance_quotes(""), "");
    }
}
