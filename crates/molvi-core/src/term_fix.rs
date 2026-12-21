//! Deterministic term fixing — a port of the core of the old Voica TermFix.cs.
//!
//! The rule is deterministic: zero download, zero RAM, works offline. The core idea is the
//! consonant skeleton — vowels are what recognition loses and confuses, consonants hold. Every live
//! mangling of DeepSeek (Dпсик, Dпсиcк, Deepsc) collapses to the same skeleton dpsk as the term.
//!
//! A skeleton match alone is not proof, so the requirements differ by what the candidate looks like:
//! a mixed-alphabet word is evidence of mangling by itself, plain Latin is ordinary in Russian
//! dictation and needs letter closeness on top, and plain Cyrillic needs an exact skeleton. Nothing
//! is touched when no rule fires: a false positive costs more than a miss (the miss is picked up by
//! the LLM right after, while a corrupted word goes unnoticed).
//!
//! Deliberate simplifications vs the C# original:
//! * the built-in dictionary is always active (the Rust API fixes terms without a vocabulary);
//! * vocabulary entries whose SOURCE is purely Cyrillic and that carry no explicit replacement are
//!   only used for case normalisation. C# excluded Russian vocabulary terms entirely because they
//!   inflect: the skeleton of аферту matches оферта, but substituting would produce "Отправь
//!   оферта". Latin canonical terms do not inflect inside Russian text and are safe for skeleton
//!   matching.

/// Letter-level closeness a pure-Latin candidate must reach on top of the skeleton match.
const MIN_LATIN_SIMILARITY: f32 = 0.5;

/// How far a mixed-alphabet word's skeleton may drift from the term's and still count.
const MIN_MIXED_SKELETON_SIMILARITY: f32 = 0.75;

/// Minimum skeleton length, stepped by how strong the evidence of mangling is.
const MIN_SKELETON_MIXED: usize = 2;
const MIN_SKELETON_LATIN: usize = 3;
const MIN_SKELETON_CYRILLIC: usize = 4;

/// Built-in dictionary: Russian transcription stem -> canonical spelling.
/// The Russian case-ending support below rewrites "на расте" -> "на Rust", "о гитхабе" -> "о GitHub".
const BUILTIN_TERMS: &[(&str, &str)] = &[
    ("гитхаб", "GitHub"),
    ("гитлаб", "GitLab"),
    ("докер", "Docker"),
    ("раст", "Rust"),
    ("карго", "Cargo"),
    ("пайтон", "Python"),
    ("питон", "Python"),
    ("слак", "Slack"),
    ("телеграм", "Telegram"),
    ("дискорд", "Discord"),
    // Common technical homophones from the old dictionary / live manglings.
    ("дипсик", "DeepSeek"),
    ("депсик", "DeepSeek"),
    ("чатгпт", "ChatGPT"),
    ("тейлскейл", "Tailscale"),
    ("тайлскейл", "Tailscale"),
];

/// Built-in multi-word phrases (whole words only).
const BUILTIN_PHRASES: &[(&[&str], &str)] = &[(&["гит", "хаб"], "GitHub")];

fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&c)
}

fn is_hyphen(c: char) -> bool {
    c == '-' || c == '\u{2011}'
}

fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Cyrillic -> Latin, for skeleton purposes only: it has to be stable, not pretty.
fn translit(c: char) -> &'static str {
    match c {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' => "e",
        'ё' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' => "i",
        'й' => "i",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "h",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "sch",
        'ъ' => "",
        'ы' => "y",
        'ь' => "",
        'э' => "e",
        'ю' => "yu",
        'я' => "ya",
        _ => "",
    }
}

/// The word in one alphabet, lowercased: what the Levenshtein ratio compares letter by letter.
/// Digits and punctuation drop out, so focus-radio and focusradio compare as one spelling.
fn latin_letters(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for raw in s.chars() {
        let c = lower(raw);
        if is_cyrillic(c) {
            out.push_str(translit(c));
        } else if c.is_ascii_lowercase() {
            out.push(c);
        }
    }
    out
}

/// Consonant skeleton: transliterate into Latin, drop vowels, fold c to k, collapse repeats.
/// Digits and punctuation take no part. Only c is folded, not q: Greek yields grk and Groq grq.
pub fn consonant_skeleton(word: &str) -> String {
    let latin = latin_letters(word);
    let mut out = String::with_capacity(latin.len());
    let mut previous: Option<char> = None;
    for c in latin.chars() {
        let c = if c == 'c' { 'k' } else { c };
        if is_vowel(c) {
            continue;
        }
        if previous == Some(c) {
            continue;
        }
        out.push(c);
        previous = Some(c);
    }
    out
}

/// Letter-level closeness as a ratio: 1 - distance / max(length), Levenshtein.
pub fn levenshtein_ratio(a: &str, b: &str) -> f32 {
    let longest = a.chars().count().max(b.chars().count());
    if longest == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f32 / longest as f32
}

fn levenshtein(a: &str, b: &str) -> usize {
    let left: Vec<char> = a.chars().collect();
    let right: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for i in 1..=left.len() {
        current[0] = i;
        for j in 1..=right.len() {
            let cost = usize::from(left[i - 1] != right[j - 1]);
            current[j] = (current[j - 1] + 1)
                .min(previous[j] + 1)
                .min(previous[j - 1] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alphabet {
    None,
    Latin,
    Cyrillic,
    Mixed,
}

fn classify(s: &str) -> Alphabet {
    let mut latin = false;
    let mut cyrillic = false;
    let mut other = false;
    for raw in s.chars() {
        let c = lower(raw);
        if c.is_ascii_lowercase() {
            latin = true;
        } else if is_cyrillic(c) {
            cyrillic = true;
        } else if c.is_alphabetic() {
            other = true;
        }
    }
    if other {
        Alphabet::None // an alphabet we cannot judge
    } else if latin && cyrillic {
        Alphabet::Mixed
    } else if latin {
        Alphabet::Latin
    } else if cyrillic {
        Alphabet::Cyrillic
    } else {
        Alphabet::None
    }
}

#[derive(Debug, Clone)]
struct Term {
    canonical: String,
    source_words: Vec<String>,
    source_letters: String,
    source_skeleton: String,
    skeleton_matching: bool,
    explicit_alias: bool,
}

fn trim_bullets(entry: &str) -> &str {
    let mut text = entry.trim();
    loop {
        let Some(first) = text.chars().next() else {
            return text;
        };
        if matches!(first, '•' | '·' | '*' | '-' | '–' | '—') {
            text = text[first.len_utf8()..].trim_start();
        } else {
            return text;
        }
    }
}

fn split_replacement(entry: &str) -> (&str, Option<&str>) {
    for separator in ["->", "=>"] {
        if let Some(index) = entry.find(separator) {
            return (&entry[..index], Some(&entry[index + separator.len()..]));
        }
    }
    for separator in ['=', '|'] {
        if let Some(index) = entry.find(separator) {
            return (
                &entry[..index],
                Some(&entry[index + separator.len_utf8()..]),
            );
        }
    }
    (entry, None)
}

/// Splits the free-form vocabulary into (source, replacement) pairs.
/// Entries are separated by commas, semicolons, or newlines; bullets and dashes are trimmed.
/// A replacement may be given with ->, =>, = or |. An entry without a replacement is its own
/// canonical spelling.
pub fn parse_vocabulary(vocabulary: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in vocabulary.split([',', ';', '\n', '\r']) {
        let entry = trim_bullets(raw);
        if entry.is_empty() {
            continue;
        }
        let (source_raw, replacement_raw) = split_replacement(entry);
        let source = source_raw.trim();
        if source.is_empty() || !source.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }
        let replacement = replacement_raw
            .map(str::trim)
            .filter(|replacement| !replacement.is_empty());
        let pair = match replacement {
            Some(replacement) => (source.to_string(), replacement.to_string()),
            None => (source.to_string(), source.to_string()),
        };
        if !seen.insert(source.to_lowercase()) {
            continue;
        }
        entries.push(pair);
    }
    entries
}

fn build_terms(vocabulary: &str) -> Vec<Term> {
    if vocabulary.trim().is_empty() {
        return Vec::new();
    }
    let mut terms = Vec::new();
    for (source, canonical) in parse_vocabulary(vocabulary) {
        // Tokenisation must never turn e.g. C++, .NET or a domain into a
        // rule for a shorter everyday word. Use an explicit spoken alias
        // such as "си плюс плюс => C++" for punctuation-bearing names.
        if source
            .chars()
            .any(|c| !(c.is_alphanumeric() || c.is_whitespace() || is_hyphen(c)))
        {
            continue;
        }
        let source_words: Vec<String> = source
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(|word| word.to_lowercase())
            .collect();
        if source_words.is_empty() {
            continue;
        }
        let joined: String = source_words.concat();
        let has_latin = joined.chars().any(|c| c.is_ascii_alphabetic());
        let has_cyrillic = joined.chars().any(is_cyrillic);
        let explicit_alias = canonical.to_lowercase() != source.to_lowercase();
        // Russian names and their grammatical endings must never be guessed.
        // Identifiers containing digits also require an exact match.
        let skeleton_matching = !joined.chars().any(|c| c.is_numeric())
            && (has_latin || (has_cyrillic && canonical.chars().any(|c| c.is_ascii_alphabetic())));
        let mut spoken = latin_letters(&joined);
        // English brand endings such as "Flow" often arrive as "флоу".
        if !explicit_alias && spoken.ends_with("ow") {
            spoken.pop();
            spoken.push('u');
        }
        terms.push(Term {
            canonical,
            source_skeleton: consonant_skeleton(&spoken),
            source_letters: spoken,
            source_words,
            skeleton_matching,
            explicit_alias,
        });
    }
    terms
}

/// "Питон" is also a snake. Require nearby programming context before
/// rewriting it, and never reach across punctuation or a sentence boundary.
/// An explicit user replacement takes precedence over this built-in rule.
fn python_context(text: &str, words: &[(usize, usize)], index: usize, lower: &str) -> bool {
    let (begin, end) = words[index];
    if lower == "питон"
        && words.get(index + 1).is_some_and(|&(next, stop)| {
            text[end..next].trim_matches(' ').is_empty()
                && matches!(&text[next..stop], "2" | "3")
                && text[stop..]
                    .strip_prefix('.')
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        })
    {
        return true;
    }
    let Some(&(start, stop)) = words[..index].last() else {
        return false;
    };
    if !text[stop..begin].trim_matches(' ').is_empty() {
        return false;
    }
    match text[start..stop].to_lowercase().as_str() {
        "в" | "на" => lower == "питоне",
        "язык"
        | "языке"
        | "программирования"
        | "версия"
        | "версию"
        | "установи"
        | "установить"
        | "обнови"
        | "скрипт"
        | "интерпретатор" => true,
        _ => false,
    }
}

fn match_builtin_token(text: &str, words: &[(usize, usize)], index: usize) -> Option<String> {
    let (start, end) = words[index];
    let lower = text[start..end].to_lowercase();
    for &(source, canonical) in BUILTIN_TERMS {
        if let Some(suffix) = lower.strip_prefix(source) {
            let allowed = match source {
                // Exclude the verbs "расти", "расту", "растёт".
                "раст" => matches!(suffix, "" | "а" | "е" | "ом"),
                "питон" => {
                    is_russian_case_ending(suffix) && python_context(text, words, index, &lower)
                }
                _ => is_russian_case_ending(suffix),
            };
            if allowed {
                return Some(canonical.to_string());
            }
        }
    }
    None
}

fn match_builtin_phrase(first: &str, second: &str) -> Option<String> {
    let first = first.to_lowercase();
    let second = second.to_lowercase();
    for &(phrase, canonical) in BUILTIN_PHRASES {
        if phrase.len() == 2 && phrase[0] == first && phrase[1] == second {
            return Some(canonical.to_string());
        }
    }
    None
}

/// Russian case ending that may follow a technical term without changing its meaning.
/// Deliberately excludes "и" so the verb "расти" is not rewritten as "Rust".
fn is_russian_case_ending(suffix: &str) -> bool {
    matches!(
        suffix,
        "" | "а"
            | "е"
            | "у"
            | "ом"
            | "ем"
            | "ы"
            | "ов"
            | "ам"
            | "ами"
            | "ах"
            | "ой"
            | "ей"
            | "ям"
            | "ями"
            | "ях"
            | "ий"
            | "ого"
            | "ому"
            | "ым"
            | "им"
            | "ых"
            | "их"
            | "ую"
            | "юю"
            | "я"
            | "ю"
            | "ь"
    )
}

/// Picks the term a candidate (one word, or two glued words) stands for, or None when nothing
/// qualifies unambiguously.
fn match_terms(
    candidate: &str,
    candidate_words: &[String],
    terms: &[Term],
    glue_skeleton: Option<&str>,
) -> Option<String> {
    if terms.is_empty() {
        return None;
    }

    // Case normalisation: the candidate already spells the source, only its case may be off.
    for term in terms {
        if term.source_words.len() == candidate_words.len()
            && term
                .source_words
                .iter()
                .zip(candidate_words.iter())
                .all(|(left, right)| left == right)
        {
            return Some(term.canonical.clone());
        }
    }

    let alphabet = classify(candidate);
    if candidate.chars().any(|c| c.is_numeric()) || candidate.len() > 320 {
        return None;
    }
    let minimum = match alphabet {
        Alphabet::Mixed => MIN_SKELETON_MIXED,
        Alphabet::Latin => MIN_SKELETON_LATIN,
        Alphabet::Cyrillic => MIN_SKELETON_CYRILLIC,
        Alphabet::None => return None,
    };
    let skeleton = match glue_skeleton {
        Some(glued) => glued.to_string(),
        None => consonant_skeleton(candidate),
    };
    if skeleton.chars().count() < minimum {
        return None;
    }
    let letters = latin_letters(candidate);
    let glued = glue_skeleton.is_some();

    let mut best: Option<(usize, String)> = None;
    let mut ambiguous = false;
    for term in terms {
        if !term.skeleton_matching {
            continue;
        }
        let mut hit = term.source_skeleton == skeleton;
        // A mixed alphabet in one word is proof of mangling by itself, so one consonant may differ.
        // Inside a glued window that leniency is off: gluing is already an assumption.
        if !hit
            && alphabet == Alphabet::Mixed
            && !glued
            && skeleton.chars().count() >= 3
            && term.source_skeleton.chars().count() >= 3
        {
            hit = levenshtein_ratio(&skeleton, &term.source_skeleton)
                >= MIN_MIXED_SKELETON_SIMILARITY;
        }
        if !hit {
            continue;
        }
        // Explicit aliases are corrections, not a licence to rewrite all
        // sound-alikes. "Фан база" must not consume "фон базы" or "фен без".
        // A single vowel substitution in a long name remains recoverable.
        if term.explicit_alias
            && letters != term.source_letters
            && (letters.len() < 8
                || letters.len() != term.source_letters.len()
                || letters
                    .bytes()
                    .zip(term.source_letters.bytes())
                    .filter(|(l, r)| l != r)
                    .count()
                    != 1)
        {
            continue;
        }
        if glued
            && matches!(alphabet, Alphabet::Cyrillic)
            && letters.len() < 8
            && term.source_letters.len() == letters.len()
            && term.source_letters != letters
            && letters
                .bytes()
                .zip(term.source_letters.bytes())
                .all(|(l, r)| l == r || is_vowel(l as char) && is_vowel(r as char))
        {
            continue;
        }
        if alphabet == Alphabet::Latin
            && levenshtein_ratio(&letters, &term.source_letters) < MIN_LATIN_SIMILARITY
        {
            continue;
        }
        let distance = term
            .canonical
            .chars()
            .count()
            .abs_diff(candidate.chars().count());
        match &best {
            None => {
                best = Some((distance, term.canonical.clone()));
                ambiguous = false;
            }
            Some((best_distance, best_canonical)) => {
                if distance < *best_distance {
                    best = Some((distance, term.canonical.clone()));
                    ambiguous = false;
                } else if distance == *best_distance && term.canonical != *best_canonical {
                    ambiguous = true;
                }
            }
        }
    }

    if ambiguous {
        None
    } else {
        best.map(|(_, canonical)| canonical)
    }
}

fn tokenize(text: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            words.push((begin, index));
        }
    }
    if let Some(begin) = start {
        words.push((begin, text.len()));
    }
    words
}

/// Only whitespace or a hyphen may stand between two words of a glued window.
fn gluable(text: &str, end: usize, next_start: usize) -> bool {
    if end >= next_start {
        return true;
    }
    text[end..next_start]
        .chars()
        .all(|c| c == ' ' || is_hyphen(c))
}

/// Paths, mail addresses, variables, versions and product codes are not prose.
fn part_of_identifier(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    let special = |v| matches!(v, Some('@' | '/' | '\\' | '_' | '+' | '#' | '=' | '$'));
    special(before)
        || special(after)
        || (before == Some('.') && text[..start - 1].ends_with(char::is_alphanumeric))
        || (after == Some('.') && text[end + 1..].starts_with(char::is_alphanumeric))
}

/// Prefer the longest explicitly entered name to built-in terms and
/// approximate matches. A paragraph, comma, URL or code span breaks the match.
fn exact_phrase(text: &str, words: &[(usize, usize)], terms: &[Term]) -> Option<(usize, String)> {
    let first = &text[words[0].0..words[0].1].to_lowercase();
    let mut best = None;
    for term in terms {
        let len = term.source_words.len();
        if len < 2
            || len > words.len()
            || term.source_words[0] != *first
            || best.as_ref().is_some_and(|(count, _)| *count >= len)
        {
            continue;
        }
        if (1..len).all(|i| {
            let (start, end) = words[i];
            gluable(text, words[i - 1].1, start)
                && !part_of_identifier(text, start, end)
                && text[start..end].to_lowercase() == term.source_words[i]
        }) {
            best = Some((len, term.canonical.clone()));
        }
    }
    best
}

fn fix_impl(text: &str, vocabulary: &str, use_builtin: bool) -> String {
    if text.is_empty() {
        return String::new();
    }
    let terms = build_terms(vocabulary);
    let words = tokenize(text);
    if words.is_empty() {
        return text.to_string();
    }

    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut index = 0usize;
    while index < words.len() {
        let (start, mut end) = words[index];
        if part_of_identifier(text, start, end) {
            index += 1;
            continue;
        }
        let mut consumed = 1usize;
        let mut replacement: Option<String> = None;
        if !terms.is_empty() {
            if let Some((count, term)) = exact_phrase(text, &words[index..], &terms) {
                consumed = count;
                end = words[index + count - 1].1;
                replacement = Some(term);
            }
        }

        // The two-word window is tried first so the longer reading wins ("Tail scale" must not be
        // considered as "Tail" alone).
        if replacement.is_none()
            && index + 1 < words.len()
            && gluable(text, end, words[index + 1].0)
            && !part_of_identifier(text, words[index + 1].0, words[index + 1].1)
        {
            let second = words[index + 1];
            let first_text = &text[start..end];
            let second_text = &text[second.0..second.1];
            let mut window_replacement = if use_builtin {
                match_builtin_phrase(first_text, second_text)
            } else {
                None
            };
            if window_replacement.is_none() && !terms.is_empty() {
                let first_skeleton = consonant_skeleton(first_text);
                let second_skeleton = consonant_skeleton(second_text);
                // Every word has to contribute a consonant, otherwise the window swallows a
                // bystander: "дипсик и" yields the same skeleton dpsk and the conjunction vanishes.
                if !first_skeleton.is_empty() && !second_skeleton.is_empty() {
                    let glued_skeleton = format!("{first_skeleton}{second_skeleton}");
                    let candidate = format!("{first_text}{second_text}");
                    let candidate_words =
                        vec![first_text.to_lowercase(), second_text.to_lowercase()];
                    window_replacement =
                        match_terms(&candidate, &candidate_words, &terms, Some(&glued_skeleton));
                }
            }
            if let Some(found) = window_replacement {
                replacement = Some(found);
                consumed = 2;
                end = second.1;
            }
        }

        if replacement.is_none() {
            let token = &text[start..end];
            let candidate_words = vec![token.to_lowercase()];
            if !terms.is_empty() {
                replacement = match_terms(token, &candidate_words, &terms, None);
            }
            if replacement.is_none() && use_builtin {
                replacement = match_builtin_token(text, &words, index);
            }
        }

        if let Some(found) = replacement {
            if found.as_str() != &text[start..end] {
                let target = out.get_or_insert_with(|| String::with_capacity(text.len()));
                target.push_str(&text[copied..start]);
                target.push_str(&found);
                copied = end;
            }
        }
        index += consumed;
    }

    match out {
        Some(mut result) => {
            result.push_str(&text[copied..]);
            result
        }
        None => text.to_string(),
    }
}

/// Applies the built-in dictionary rules to the text.
pub fn fix_terms(text: &str) -> String {
    fix_impl(text, "", true)
}

/// Applies the built-in dictionary plus the user vocabulary.
pub fn fix_terms_with_vocabulary(text: &str, vocabulary: &str) -> String {
    fix_impl(text, vocabulary, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_explicit_person_or_project_name_wins_without_crossing_boundaries() {
        let vocabulary = "анна => Аня\nанна петровна => Анна Петровна\nанна петровна белова => Анна Петровна Белова\nси плюс плюс => C++\nгит хаб => Наш GitHub";
        assert_eq!(
            fix_terms_with_vocabulary("анна петровна белова пишет на си плюс плюс", vocabulary),
            "Анна Петровна Белова пишет на C++"
        );
        assert_eq!(
            fix_terms_with_vocabulary("гит хаб", vocabulary),
            "Наш GitHub"
        );
        assert_eq!(
            fix_terms_with_vocabulary("Анне Петровне Беловой", vocabulary),
            "Анне Петровне Беловой"
        );
        assert_eq!(
            fix_terms_with_vocabulary("си плюс\nплюс", vocabulary),
            "си плюс\nплюс"
        );
        assert_eq!(
            fix_terms_with_vocabulary("проект 43", "проект 42 => Проект 42"),
            "проект 43"
        );
    }

    #[test]
    fn personal_dictionary_does_not_change_urls_code_or_cyrillic_near_misses() {
        let vocabulary = "фан база => Fanbaza\nмолви флоу => MolviFlow\nмарина => Мария\nC++\nэлла => Элла\nкод => Code";
        for raw in [
            "фон базы",
            "фен без пробки",
            "Молва шла быстро.",
            "Привет Марине",
            "элле",
            "код_товара",
            "#код",
            "c и C++",
            "https://докер.рф/телеграм",
            "код@test.ru",
            "C:\\код\\докер",
            "код.txt",
            "фан\nбаза",
            "фан, база",
        ] {
            assert_eq!(fix_terms_with_vocabulary(raw, vocabulary), raw);
        }
    }

    #[test]
    fn synthetic_gigaam_v4_variants_and_negative_controls() {
        let dataset = [
            (
                "Открой программу МаlвiФlоу и начни диктовку.",
                "Открой программу MolviFlow и начни диктовку.",
            ),
            (
                "Проверь, как работает Malвифloу без интернета.",
                "Проверь, как работает MolviFlow без интернета.",
            ),
            (
                "Фанбаза готовит новые значки к пятнице.",
                "Fanbaza готовит новые значки к пятнице.",
            ),
            (
                "Папка \"Фан База находится на рабочем столе.",
                "Папка \"Fanbaza находится на рабочем столе.",
            ),
            // Missing prepositions and numeric display are not dictionary edits.
            (
                "Отправь отчёт Фанбаза через Малвифлоу.",
                "Отправь отчёт Fanbaza через MolviFlow.",
            ),
        ];
        for vocabulary in [
            "молви флоу => MolviFlow\nфан база => Fanbaza",
            "MolviFlow, Fanbaza",
        ] {
            for (raw, expected) in dataset {
                assert_eq!(fix_terms_with_vocabulary(raw, vocabulary), expected);
                assert_eq!(fix_terms_with_vocabulary(expected, vocabulary), expected);
            }
            for plain in [
                "У команды большая база болельщиков.",
                "Фанат забыл свой билет дома.",
                "Обновите базу данных перед запуском.",
                "Молния осветила лес и поле.",
                "Старая молва дошла до соседнего города.",
                "Завтра в 10 утра обсудим обновление программы.",
                "Проверь остатки на складе и подготовь заказ.",
                "У курьера было 45 минут.",
                "Нужно купить бумагу, конверты и цветные маркеры.",
                "Сохрани изменения и закрой окно.",
            ] {
                assert_eq!(fix_terms_with_vocabulary(plain, vocabulary), plain);
            }
        }
    }

    fn close(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 0.001
    }

    #[test]
    fn skeleton_known_values() {
        assert_eq!(consonant_skeleton("DeepSeek"), "dpsk");
        assert_eq!(consonant_skeleton("Claude Code"), "kldkd");
        assert_eq!(consonant_skeleton("Greek"), "grk");
        assert_eq!(consonant_skeleton("Groq"), "grq");
        assert_eq!(consonant_skeleton("клодкод"), "kldkd");
        assert_eq!(consonant_skeleton("Dпсик"), "dpsk");
        assert_eq!(consonant_skeleton("ммм"), "m");
    }

    #[test]
    fn levenshtein_ratio_known_values() {
        assert!(close(levenshtein_ratio("deepsc", "deepseek"), 0.625));
        assert!(close(levenshtein_ratio("greek", "groq"), 0.4));
        assert!(close(levenshtein_ratio("vice", "voica"), 0.6));
        assert!(close(levenshtein_ratio("rust", "rust"), 1.0));
        assert!(close(levenshtein_ratio("", ""), 1.0));
        assert!(close(levenshtein_ratio("", "abc"), 0.0));
    }

    #[test]
    fn keeps_current_word_boundary_behaviour() {
        assert_eq!(
            fix_terms("растение, телеграмма, питончик и расти"),
            "растение, телеграмма, питончик и расти"
        );
    }

    #[test]
    fn accepts_russian_case_endings() {
        assert_eq!(
            fix_terms("на расте, о гитхабе, в докере, про телеграм"),
            "на Rust, о GitHub, в Docker, про Telegram"
        );
    }

    #[test]
    fn fixes_regular_terms() {
        assert_eq!(fix_terms("Гитхаб, раст! (докер)"), "GitHub, Rust! (Docker)");
        assert_eq!(
            fix_terms("залил в гит хаб и в гитлаб"),
            "залил в GitHub и в GitLab"
        );
        assert_eq!(fix_terms("гитхаб!"), "GitHub!");
    }

    #[test]
    fn fixes_builtin_homophones() {
        assert_eq!(fix_terms("Дипсик и депсик"), "DeepSeek и DeepSeek");
        assert_eq!(fix_terms("Надо чатгпт спросить"), "Надо ChatGPT спросить");
    }

    #[test]
    fn ambiguous_stems_preserve_ordinary_russian_and_respect_explicit_aliases() {
        for line in [
            "В террариуме живёт питон.",
            "Мы видели питона. Длина питона три метра.",
            "Питон 3 метра в длину.",
            "Установи. Питон спит.",
            "Я расту и развиваюсь.",
        ] {
            assert_eq!(fix_terms(line), line);
        }
        assert_eq!(
            fix_terms("Скрипт на питоне, установи питон 3.12."),
            "Скрипт на Python, установи Python 3.12."
        );
        assert_eq!(fix_terms("Питон 3.10"), "Python 3.10");
        assert_eq!(fix_terms("Проект на пайтоне"), "Проект на Python");
        assert_eq!(
            fix_terms_with_vocabulary("Запусти питон", "питон => Python"),
            "Запусти Python"
        );
    }

    #[test]
    fn mixed_alphabet_is_fixed_on_the_skeleton_alone() {
        assert_eq!(
            fix_terms_with_vocabulary("Открой Dпсик и посмотри ответ.", "DeepSeek"),
            "Открой DeepSeek и посмотри ответ."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Через Dpсиcк я проверил.", "DeepSeek"),
            "Через DeepSeek я проверил."
        );
    }

    #[test]
    fn mixed_alphabet_tolerates_one_consonant_off() {
        assert_eq!(
            fix_terms_with_vocabulary("Спроси у Dпсиcт про это.", "DeepSeek"),
            "Спроси у DeepSeek про это."
        );
    }

    #[test]
    fn latin_candidate_needs_letter_closeness() {
        assert_eq!(
            fix_terms_with_vocabulary("Модель Deepsc отвечает быстро.", "DeepSeek"),
            "Модель DeepSeek отвечает быстро."
        );
        assert_eq!(
            fix_terms_with_vocabulary(
                "Claude Code Depsic Tailscale — это инструмент.",
                "Claude Code, DeepSeek, Tailscale"
            ),
            "Claude Code DeepSeek Tailscale — это инструмент."
        );
    }

    #[test]
    fn greek_does_not_become_groq() {
        assert_eq!(
            fix_terms_with_vocabulary("The Greek alphabet is old.", "Groq, DeepSeek"),
            "The Greek alphabet is old."
        );
        assert_ne!(consonant_skeleton("Greek"), consonant_skeleton("Groq"));
    }

    #[test]
    fn cyrillic_candidate_needs_an_exact_skeleton() {
        assert_eq!(
            fix_terms_with_vocabulary("Надо чатгпт спросить.", "ChatGPT"),
            "Надо ChatGPT спросить."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Дипсик и Клод отвечают.", "DeepSeek"),
            "DeepSeek и Клод отвечают."
        );
    }

    #[test]
    fn two_word_window_joins_and_splits_terms() {
        assert_eq!(
            fix_terms_with_vocabulary("Запусти клодкод в терминале.", "Claude Code"),
            "Запусти Claude Code в терминале."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Он сказал: клод код лучше.", "Claude Code"),
            "Он сказал: Claude Code лучше."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Поставь Tail scale на ноутбук.", "Tailscale"),
            "Поставь Tailscale на ноутбук."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Проверь апп-коннектор.", "app-connector"),
            "Проверь app-connector."
        );
    }

    #[test]
    fn window_never_eats_a_neighbour() {
        assert_eq!(
            fix_terms_with_vocabulary("Я работаю в Cowork каждый день.", "Cowork"),
            "Я работаю в Cowork каждый день."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Пиши в Voica сегодня.", "Voica"),
            "Пиши в Voica сегодня."
        );
    }

    #[test]
    fn window_does_not_cross_punctuation() {
        assert_eq!(
            fix_terms_with_vocabulary("клод, код", "Claude Code"),
            "клод, код"
        );
    }

    #[test]
    fn punctuation_and_spacing_around_the_word_survive() {
        assert_eq!(
            fix_terms_with_vocabulary("Открой Dпсик, потом — Deepsc!", "DeepSeek"),
            "Открой DeepSeek, потом — DeepSeek!"
        );
    }

    #[test]
    fn russian_inflected_terms_are_not_substituted() {
        assert_eq!(
            fix_terms_with_vocabulary("Отправь аферту сегодня.", "оферта"),
            "Отправь аферту сегодня."
        );
        assert_eq!(
            fix_terms_with_vocabulary("Контракт с ЕИС города Радужный.", "ЕИС"),
            "Контракт с ЕИС города Радужный."
        );
    }

    #[test]
    fn vocabulary_normalises_case() {
        assert_eq!(
            fix_terms_with_vocabulary("deepseek", "DeepSeek"),
            "DeepSeek"
        );
        assert_eq!(fix_terms_with_vocabulary("api", "API"), "API");
    }

    #[test]
    fn ambiguous_ties_are_not_replaced() {
        assert_eq!(fix_terms_with_vocabulary("Tast", "Test, Tost"), "Tast");
    }

    #[test]
    fn parse_vocabulary_handles_all_separators() {
        let parsed = parse_vocabulary(
            "клод код -> Claude Code\nгитхаб=GitHub, слак => Slack, телеграм|Telegram; DeepSeek",
        );
        assert_eq!(
            parsed,
            vec![
                ("клод код".to_string(), "Claude Code".to_string()),
                ("гитхаб".to_string(), "GitHub".to_string()),
                ("слак".to_string(), "Slack".to_string()),
                ("телеграм".to_string(), "Telegram".to_string()),
                ("DeepSeek".to_string(), "DeepSeek".to_string()),
            ]
        );
    }

    #[test]
    fn parse_vocabulary_trims_bullets_and_ignores_garbage() {
        let parsed = parse_vocabulary("• DeepSeek\n- Claude Code\n— Groq\n\n  ,, \n-> \n");
        assert_eq!(
            parsed,
            vec![
                ("DeepSeek".to_string(), "DeepSeek".to_string()),
                ("Claude Code".to_string(), "Claude Code".to_string()),
                ("Groq".to_string(), "Groq".to_string()),
            ]
        );
    }

    #[test]
    fn parse_vocabulary_deduplicates() {
        let parsed = parse_vocabulary(" Groq ,\n DeepSeek \n\n Groq ");
        assert_eq!(
            parsed,
            vec![
                ("Groq".to_string(), "Groq".to_string()),
                ("DeepSeek".to_string(), "DeepSeek".to_string()),
            ]
        );
    }

    #[test]
    fn empty_vocabulary_is_a_no_op_for_skeleton_matching() {
        assert_eq!(
            fix_terms_with_vocabulary("Открой Dпсик.", ""),
            "Открой Dпсик."
        );
        assert_eq!(fix_terms_with_vocabulary("гитхаб", ""), "GitHub");
    }

    #[test]
    fn vocabulary_idempotent() {
        let once = fix_terms_with_vocabulary("Открой клод код и гитхаб", "клод код -> Claude Code");
        assert_eq!(once, "Открой Claude Code и GitHub");
        assert_eq!(
            fix_terms_with_vocabulary(&once, "клод код -> Claude Code"),
            once
        );
    }

    #[test]
    fn does_not_panic_on_unicode() {
        let weird = "Ω≈ç√∫˜µ≤ 漢字 🙂";
        let _ = fix_terms(weird);
        let _ = fix_terms_with_vocabulary(weird, "DeepSeek, клод код -> Claude Code");
    }

    #[test]
    fn leaves_sound_alike_russian_words_alone() {
        assert_eq!(
            fix_terms("Вика прислала кода на 200 строк."),
            "Вика прислала кода на 200 строк."
        );
        assert_eq!(
            fix_terms("Колодка тормозная стёрлась."),
            "Колодка тормозная стёрлась."
        );
    }
}
