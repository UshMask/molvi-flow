//! Fast deterministic text post-processing without neural networks.
//!
//! The rules live in their own modules and this type is the stable facade used by the pipeline:
//! fillers (form-based removal) -> term fix (built-in dictionary + user vocabulary) -> quotes
//! (position-aware typography). Each rule has its own switch so the desktop pipeline can honour the
//! user's settings (remove_fillers / fix_quotes / fix_terms_by_rules).

pub struct TextRules;

/// Per-rule switches so the desktop pipeline can honour the user's settings
/// (remove_fillers / fix_quotes / fix_terms_by_rules) instead of always running every rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRuleOptions {
    pub clean_fillers: bool,
    pub fix_terms: bool,
    pub balance_quotes: bool,
}

impl Default for TextRuleOptions {
    fn default() -> Self {
        Self {
            clean_fillers: true,
            fix_terms: true,
            balance_quotes: true,
        }
    }
}

impl TextRules {
    /// Optional local formatting. Run once on the final prose, never on a
    /// streaming fragment or on individual slices around protected code.
    pub fn smart_format(input: &str) -> String {
        if input.contains('`') {
            return input.to_owned();
        }
        let mut output = String::with_capacity(input.len());
        for line in input.split_inclusive('\n') {
            let body = line.trim();
            if body.is_empty() || !plain_russian_line(body) {
                output.push_str(line);
                continue;
            }
            let padding = line.len() - line.trim_start().len();
            output.push_str(&line[..padding]);
            output.push_str(&format_sentence(body));
            output.push_str(&line[padding + body.len()..]);
        }
        output
    }

    /// Removes Russian filler sounds and verbal fillers.
    ///
    /// Candidates are recognised by FORM, not by a fixed list: hyphenation and repeats are
    /// collapsed first, and a token that shrinks to one or two letters is a filler candidate.
    pub fn clean_fillers(input: &str) -> String {
        crate::fillers::clean_fillers(input)
    }

    /// Fixes technical terms using the built-in dictionary (no user vocabulary).
    ///
    /// Token-aware: a term is rewritten only when it forms a whole word (possibly with a Russian
    /// case ending), so "растение" and "телеграмма" are never corrupted into "Rustение" or
    /// "Telegramма".
    pub fn fix_terms(input: &str) -> String {
        crate::term_fix::fix_terms(input)
    }

    /// Balances and replaces straight quotes with typographic quotes.
    ///
    /// Only Cyrillic-containing text is touched: guillemets are Russian typography, while an
    /// English dictation keeps its straight quotes.
    pub fn balance_quotes(input: &str) -> String {
        crate::quotes::balance_quotes(input)
    }

    /// Deterministic pipeline with the rules selected by the user's settings.
    ///
    /// Terms are fixed against the built-in dictionary only; this is the settings-driven entry
    /// point that used to exist before user vocabulary was wired in.
    pub fn apply_with(input: &str, options: TextRuleOptions) -> String {
        Self::apply_full(input, options, "")
    }

    /// Full deterministic pipeline: fillers -> term fix against the built-in dictionary plus the
    /// user vocabulary -> quotes. Vocabulary format is the one parsed by
    /// [crate::term_fix::parse_vocabulary]; an empty string disables vocabulary matching.
    pub fn apply_full(input: &str, options: TextRuleOptions, vocabulary: &str) -> String {
        let mut text = input.to_string();
        if options.clean_fillers {
            text = Self::clean_fillers(&text);
        }
        if options.fix_terms {
            text = crate::term_fix::fix_terms_with_vocabulary(&text, vocabulary);
        }
        if options.balance_quotes {
            text = Self::balance_quotes(&text);
        }
        text
    }

    /// Combined pipeline of all deterministic rules with default options and no vocabulary.
    pub fn apply(input: &str) -> String {
        Self::apply_with(input, TextRuleOptions::default())
    }
}

// Skip structured data as a whole. In particular do not insert full stops in
// a voice-created bullet list, decimal, email address, path or identifier.
fn plain_russian_line(line: &str) -> bool {
    if !line.chars().next().is_some_and(char::is_alphabetic)
        || !line.chars().any(|c| matches!(c, 'А'..='я' | 'ё' | 'Ё'))
        || line.contains([
            '/', '\\', '@', '#', '_', '=', '{', '}', '[', ']', '<', '>', '|', '\t',
        ])
        || line.contains("  ")
    {
        return false;
    }
    let mut previous_letter = false;
    let mut maybe_address = false;
    for ch in line.chars() {
        if maybe_address && ch.is_alphabetic() {
            return false;
        }
        maybe_address = previous_letter && ch == '.';
        previous_letter = ch.is_alphabetic();
    }
    true
}

fn format_sentence(line: &str) -> String {
    let mut formatted = String::with_capacity(line.len() + 2);
    let mut start = true;
    let mut pending = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, ',' | ';' | ':' | '?' | '!' | '.') {
            if formatted.ends_with(' ') {
                formatted.pop();
            }
            formatted.push(c);
            if matches!(c, '?' | '!' | '.') {
                start = true;
            }
            pending = chars.peek().is_some_and(|next| next.is_alphabetic());
            continue;
        }
        if pending {
            formatted.push(' ');
            pending = false;
        }
        if start && matches!(c, 'а'..='я' | 'ё') {
            formatted.extend(c.to_uppercase());
        } else {
            formatted.push(c);
        }
        if c.is_alphanumeric() {
            start = false;
        }
    }
    // Narrow, high-confidence conjunctions only. Leave existing punctuation
    // and abbreviations alone. Never infer numbers, units or missing words.
    let mut words = formatted.split_whitespace();
    let first = words.next().unwrap_or("").to_lowercase();
    let count = 1 + words.count();
    if count >= 4 && !formatted.contains([',', ';', ':', '—']) {
        for conjunction in [" потому что ", " но "] {
            if let Some(at) = formatted.find(conjunction) {
                if formatted[..at].ends_with(char::is_alphanumeric) {
                    formatted.insert(at, ',');
                }
                break;
            }
        }
    }
    if count >= 2 && formatted.ends_with(char::is_alphabetic) {
        let question = matches!(
            first.as_str(),
            "где"
                | "когда"
                | "сколько"
                | "почему"
                | "зачем"
                | "куда"
                | "откуда"
                | "как"
                | "кто"
                | "какой"
                | "какая"
                | "какие"
        ) && !formatted.contains([',', ';', ':', '.', '!', '?', '—']);
        formatted.push(if question { '?' } else { '.' });
    }
    formatted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_formatting_handles_russian_questions_and_keeps_paragraphs() {
        for (raw, expected) in [
            ("когда начнётся встреча", "Когда начнётся встреча?"),
            (
                "позвони ,пожалуйста! завтра мы в офисе",
                "Позвони, пожалуйста! Завтра мы в офисе.",
            ),
            ("уже поздно но мы успеем", "Уже поздно, но мы успеем."),
            (
                "мы остались потому что ждали поезд",
                "Мы остались, потому что ждали поезд.",
            ),
            (
                "  завтра встреча\r\n\r\nнужен отчёт  ",
                "  Завтра встреча.\r\n\r\nНужен отчёт.  ",
            ),
            ("MolviFlow готов к работе", "MolviFlow готов к работе."),
            ("версия 2.4 вышла в 10:30", "Версия 2.4 вышла в 10:30"),
            ("мы купили 2,5 кг яблок", "Мы купили 2,5 кг яблок."),
        ] {
            assert_eq!(TextRules::smart_format(raw), expected);
            assert_eq!(TextRules::smart_format(expected), expected);
        }
    }

    #[test]
    fn optional_formatting_protects_structured_data_and_commands() {
        for line in [
            "привет `foo.bar()` мир",
            "адрес a@b.com",
            "код ABC_12",
            "открой test.ru",
            "путь C:\\Data",
            "смотри https://example.com/a",
            "• молоко\n• кофе",
            "1. один\n2. два",
            "hello world",
            "всё готово 🙂",
            "проект  номер 1",
        ] {
            if line == "всё готово 🙂" {
                assert_eq!(TextRules::smart_format(line), "Всё готово 🙂");
            } else {
                assert_eq!(TextRules::smart_format(line), line);
            }
        }
    }

    #[test]
    fn test_clean_fillers_and_terms() {
        let raw = "ну типа мы пишем на расте и пушим в гитхаб";
        let cleaned = TextRules::clean_fillers(raw);
        let fixed = TextRules::fix_terms(&cleaned);
        assert!(fixed.contains("Rust"));
        assert!(fixed.contains("GitHub"));
    }

    #[test]
    fn default_rules_keep_instructions_intact() {
        for line in [
            "Сделай ответ короче.",
            "Сократи заголовок, сделай его короче на три слова.",
            "У нас два типа пользователей.",
            "Как бы ты исправил этот код?",
            "Найди ошибку в общем модуле.",
            "Покажи ошибку типа TypeError в файле app.py.",
            "Не удаляй слово «короче».",
            "Удали «ну типа», но сохрани «как бы».",
            "Сравни две строки, вторая короче первой.",
            "В террариуме живёт питон.",
            "Сделай диаграмму для данных типа float.",
            "Сделай отчёт на 12 страниц без таблиц.",
            "Перенеси встречу с пятницы на четверг, нет, на среду.",
        ] {
            assert_eq!(TextRules::apply(line), line);
        }
        for (spoken, expected) in [
            ("Ну типа отправь в телеграм.", "Отправь в Telegram."),
            (
                "Собери докер и перезапусти приложение.",
                "Собери Docker и перезапусти приложение.",
            ),
            (
                "Перепиши в питоне и опубликуй на гитхабе.",
                "Перепиши в Python и опубликуй на GitHub.",
            ),
        ] {
            assert_eq!(TextRules::apply(spoken), expected);
        }
    }

    #[test]
    fn test_fix_terms_does_not_corrupt_longer_words() {
        let raw = "растение, телеграмма, питончик и расти";
        let fixed = TextRules::fix_terms(raw);
        assert_eq!(fixed, raw, "terms inside longer words must not be replaced");
    }

    #[test]
    fn test_fix_terms_accepts_russian_case_endings() {
        let fixed = TextRules::fix_terms("на расте, о гитхабе, в докере, про телеграм");
        assert_eq!(fixed, "на Rust, о GitHub, в Docker, про Telegram");
    }

    #[test]
    fn test_fix_terms_replaces_whole_words_only() {
        let fixed = TextRules::fix_terms("на расте пушим в гитхаб, смотри телеграм и дискорд");
        assert!(fixed.contains("на Rust"));
        assert!(fixed.contains("GitHub"));
        assert!(fixed.contains("Telegram"));
        assert!(fixed.contains("Discord"));
    }

    #[test]
    fn test_fix_terms_handles_punctuation_and_uppercase() {
        let fixed = TextRules::fix_terms("Гитхаб, раст! (докер)");
        assert_eq!(fixed, "GitHub, Rust! (Docker)");
    }

    #[test]
    fn test_fix_terms_multiword_phrase_wins() {
        let fixed = TextRules::fix_terms("залил в гит хаб и в гитлаб");
        assert!(fixed.contains("GitHub"));
        assert!(fixed.contains("GitLab"));
        assert!(!fixed.contains("гит"), "phrase must be replaced completely");
    }

    #[test]
    fn test_apply_with_respects_rule_toggles() {
        let input = "ну типа он сказал \"привет\"";

        let all_on = TextRules::apply_with(input, TextRuleOptions::default());
        assert_eq!(all_on, "он сказал «привет»");

        let no_fillers = TextRules::apply_with(
            input,
            TextRuleOptions {
                clean_fillers: false,
                ..TextRuleOptions::default()
            },
        );
        assert!(no_fillers.starts_with("ну типа"));

        let no_quotes = TextRules::apply_with(
            input,
            TextRuleOptions {
                balance_quotes: false,
                ..TextRuleOptions::default()
            },
        );
        assert!(no_quotes.contains("\"привет\""));

        let all_off = TextRules::apply_with(
            "на расте",
            TextRuleOptions {
                clean_fillers: false,
                fix_terms: false,
                balance_quotes: false,
            },
        );
        assert_eq!(all_off, "на расте");
    }

    #[test]
    fn test_balance_quotes() {
        assert_eq!(
            TextRules::balance_quotes("он сказал \"привет\" и ушёл"),
            "он сказал «привет» и ушёл"
        );
    }

    #[test]
    fn test_apply_full_runs_every_rule() {
        let input = "Ну-у-у, открой гитхаб и скажи \"да\"";
        let output = TextRules::apply_full(input, TextRuleOptions::default(), "");
        assert_eq!(output, "Ну, открой GitHub и скажи «да»");
    }

    #[test]
    fn test_apply_full_uses_vocabulary() {
        let output = TextRules::apply_full(
            "запусти клод код",
            TextRuleOptions::default(),
            "клод код -> Claude Code",
        );
        assert_eq!(output, "запусти Claude Code");
    }

    #[test]
    fn test_apply_full_empty_vocabulary_matches_apply() {
        let input = "ну типа на расте \"да\"";
        assert_eq!(
            TextRules::apply_full(input, TextRuleOptions::default(), ""),
            TextRules::apply(input)
        );
    }

    #[test]
    fn test_apply_full_respects_fix_terms_toggle() {
        let vocabulary = "клод код -> Claude Code";
        let input = "на расте и клод код";

        let with_terms = TextRules::apply_full(input, TextRuleOptions::default(), vocabulary);
        assert_eq!(with_terms, "на Rust и Claude Code");

        let without_terms = TextRules::apply_full(
            input,
            TextRuleOptions {
                fix_terms: false,
                ..TextRuleOptions::default()
            },
            vocabulary,
        );
        assert_eq!(without_terms, input);
    }
}
