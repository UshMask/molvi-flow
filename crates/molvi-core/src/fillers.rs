//! Form-based removal of filler sounds — a port of the old Voica `Fillers.cs`.
//!
//! The rule looks at the SHAPE of a word, not at a list of spellings: a candidate is a token that
//! shrinks to one or two letters once hyphens and repeats are collapsed (`эээ` -> `э`,
//! `хмм` -> `хм`). Listing spellings is pointless — recognition writes the same mumble
//! differently every time.
//!
//! Keep ambiguous words unless their position and punctuation mark an introduction.
//! Quoted examples and inline code are opaque to the filler pass.

/// Collapsed forms that are rubbish in full and go even without being drawn out.
/// Every entry must be at most two letters — that is all the length gate lets through.
const FILLER_WORDS: &[&str] = &["хм", "э"];

/// Real words that were merely drawn out: straightened, never dropped.
/// The list is explicit because straightening everything would turn `PPC` into `Pc`.
const STRETCHABLE: &[&str] = &["ну", "но", "да", "нет", "вот", "так"];

/// Single sounds — dropped ONLY when they were drawn out. On its own `а` is a conjunction,
/// `у` and `о` are prepositions.
///
/// `и` is deliberately absent: the engine writes the abbreviation `ИИ` in lower case too
/// (`ии`), which collapses to `и` and would be deleted as a drawn-out sound.
const FILLER_SOUNDS: &[&str] = &["э", "а", "ы", "у", "м", "о"];

fn is_hyphen(c: char) -> bool {
    c == '-' || c == '\u{2011}'
}

/// Collapses hyphens and runs of the same letter: `Э-э-э` -> `э`, `Ну-у-у` -> `ну`.
/// The drawn-out sound is spelled differently every time, so the collapsed form is what gets compared.
fn collapsed(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut last: Option<char> = None;
    for raw in word.chars() {
        if is_hyphen(raw) {
            continue;
        }
        for c in raw.to_lowercase() {
            if Some(c) != last {
                out.push(c);
                last = Some(c);
            }
        }
    }
    out
}

/// Punctuation-ish content of a separator (anything that is neither a word char nor whitespace).
fn has_punct(separator: &str) -> bool {
    separator
        .chars()
        .any(|c| !c.is_alphanumeric() && !c.is_whitespace())
}

/// Whether the separator carries the end of a sentence, so the next word starts one.
fn ends_sentence(separator: &str) -> bool {
    matches!(
        separator.trim_end().chars().next_back(),
        Some('.') | Some('!') | Some('?') | Some('…')
    )
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => {
            let mut out: String = first.to_uppercase().collect();
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

fn restore_case(s: &str, original: &str) -> String {
    match (original.chars().next(), s.chars().next()) {
        (Some(original_first), Some(first)) if original_first.is_uppercase() => {
            let mut out: String = first.to_uppercase().collect();
            out.push_str(&s[first.len_utf8()..]);
            out
        }
        _ => s.to_string(),
    }
}

/// Streaming state of the word-by-word filler pass (a direct port of `Fillers.Strip`).
struct SoundState<'a> {
    result: String,
    sep: String,
    prev_word: &'a str,
    dropped: bool,
    did_drop: bool,
    pending_capital: bool,
    dropped_was_upper: bool,
}

impl<'a> SoundState<'a> {
    fn new(capacity: usize) -> Self {
        Self {
            result: String::with_capacity(capacity),
            sep: String::new(),
            prev_word: "",
            dropped: false,
            did_drop: false,
            pending_capital: false,
            dropped_was_upper: false,
        }
    }

    fn push_word(&mut self, word: &'a str, after: &str) {
        // Digits are never touched: collapsing repeats turned `100` into `10`. Nor are
        // all-caps abbreviations: `ИИ` collapsed to `и` and went as a filler.
        let untouchable = word.chars().any(|c| c.is_numeric())
            || word == "мм"
            || (word == "Э" && after.starts_with('.'))
            || (word == "э" && self.prev_word.to_lowercase().starts_with("букв"))
            || (word.chars().count() >= 2
                && word.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()));
        if untouchable {
            self.result.push_str(&self.sep);
            self.result.push_str(word);
            self.prev_word = word;
            self.sep.clear();
            self.dropped = false;
            self.pending_capital = false;
            return;
        }

        let collapsed = collapsed(word);
        let shrank = collapsed.chars().count() < word.chars().count();
        // `5 мм` is millimetres, not mumbling — a number on the left clears the suspicion.
        let after_number = self.prev_word.chars().any(|c| c.is_numeric());
        // The unconditional fillers (`э`, `хм`) need no stretching; the single sounds do.
        let known_word = FILLER_WORDS.iter().any(|f| *f == collapsed);
        let known_sound = shrank && FILLER_SOUNDS.iter().any(|f| *f == collapsed);
        let is_filler =
            !after_number && collapsed.chars().count() <= 2 && (known_word || known_sound);

        if is_filler {
            self.dropped = true;
            self.did_drop = true;
            // The filler's own case only hints that it opened a sentence; the decision is made in
            // `pick_separator` once the surviving separator is known.
            self.dropped_was_upper = word
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false);
            return;
        }

        // A drawn-out real word is straightened, keeping the case of its first letter.
        let stretched = shrank && STRETCHABLE.iter().any(|s| *s == collapsed);
        let mut emitted = if stretched {
            restore_case(&collapsed, word)
        } else {
            word.to_owned()
        };
        if self.pending_capital {
            emitted = capitalize_first(&emitted);
            self.pending_capital = false;
        }
        self.result.push_str(&self.sep);
        self.result.push_str(&emitted);
        self.prev_word = word;
        self.dropped = false;
        self.sep.clear();
    }

    /// Picks the one separator that survives a removal.
    ///
    /// Removing a filler leaves TWO separators — before it and after. The one carrying punctuation
    /// stays: `Ну, эээ, дальше` -> `Ну, дальше`, but `Проверка эээ. Сто` ->
    /// `Проверка. Сто`, not two sentences glued into one. Only now can the capitalisation be
    /// decided: there were two separators around the filler and exactly one survived.
    fn pick_separator(&mut self, after: &str) {
        if !has_punct(&self.sep) && has_punct(after) {
            self.sep.clear();
            self.sep.push_str(after);
        }
        if (self.result.is_empty() && self.dropped_was_upper) || ends_sentence(&self.sep) {
            self.pending_capital = true;
        }
        self.dropped_was_upper = false;
        self.dropped = false;
    }
}

/// Removes filler sounds, leaving the rest of the text exactly as it was.
pub fn clean_fillers(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut state = SoundState::new(input.len());
    let words = tokenize_words(input);
    let mut previous_end = 0;
    let mut i = 0;
    while i < words.len() {
        let (start, end) = words[i];
        let before = &input[previous_end..start];
        if state.dropped {
            state.pick_separator(before);
        } else {
            state.sep.push_str(before);
        }
        let count = introductory_filler(input, &words[i..], state.result.is_empty(), before);
        if count > 0 {
            // Keep the separator BEFORE the introduction. Only consume the
            // optional comma and spaces belonging to the filler itself.
            state.pending_capital |=
                state.result.is_empty() && input[start..end].starts_with(char::is_uppercase);
            i += count;
            previous_end = words[i].0;
            continue;
        }
        state.push_word(&input[start..end], &input[end..]);
        previous_end = end;
        i += 1;
    }
    if state.dropped {
        state.pick_separator(&input[previous_end..]);
    } else {
        state.sep.push_str(&input[previous_end..]);
    }
    state.result.push_str(&state.sep);
    if state.did_drop {
        state
            .result
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | '…')
            })
            .trim_end()
            .to_owned()
    } else {
        state.result
    }
}

// Treat a quoted span as a single word, so dropping a neighbouring filler
// cannot discard a quote as part of the punctuation between words.
fn tokenize_words(text: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_alphanumeric() || is_hyphen(ch) {
            while chars
                .next_if(|(_, c)| c.is_alphanumeric() || is_hyphen(*c))
                .is_some()
            {}
        } else {
            let close = match ch {
                '«' => '»',
                '“' => '”',
                '„' => '“',
                '"' | '`' | '\'' => ch,
                _ => continue,
            };
            for (_, c) in chars.by_ref() {
                if c == close {
                    break;
                }
            }
        }
        words.push((start, chars.peek().map_or(text.len(), |&(i, _)| i)));
    }
    words
}

/// Return only the number of introductory words to skip. A standalone
/// «типа» or «как бы» is never sufficient evidence of a hesitation.
fn introductory_filler(
    text: &str,
    words: &[(usize, usize)],
    at_start: bool,
    before: &str,
) -> usize {
    if words.len() < 2 || !(at_start && before.trim().is_empty() || before.trim() == ",") {
        return 0;
    }
    let word = |i: usize| &text[words[i].0..words[i].1];
    let gap = |i: usize| &text[words[i - 1].1..words[i].0];
    let first = word(0).to_lowercase();
    let pair = words.len() >= 3 && gap(1).chars().all(|c| matches!(c, ' ' | '\t'));
    let count = match first.as_str() {
        "ну" if pair && word(1).to_lowercase() == "типа" => 2,
        "короче" if at_start && word(1).to_lowercase() != "чем" => 1,
        "в" if at_start
            && pair
            && matches!(word(1).to_lowercase().as_str(), "общем" | "общем-то") =>
        {
            2
        }
        _ => return 0,
    };
    let after = gap(count);
    if !after.contains(['\n', '\r'])
        && (after.trim() == "," || (at_start && first == "ну" && after.trim().is_empty()))
    {
        count
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_real_word_without_dropping_it() {
        assert_eq!(clean_fillers("Ну-у-у, привет"), "Ну, привет");
        assert_eq!(clean_fillers("но-о-о, подожди"), "но, подожди");
    }

    #[test]
    fn keeps_the_abbreviation_ii() {
        assert_eq!(clean_fillers("Проверка ИИ."), "Проверка ИИ.");
        assert_eq!(clean_fillers("Проверка ии."), "Проверка ии.");
    }

    #[test]
    fn keeps_units_after_a_number() {
        assert_eq!(clean_fillers("5 мм"), "5 мм");
        assert_eq!(clean_fillers("ширина 10 мм ровно"), "ширина 10 мм ровно");
        assert_eq!(clean_fillers("Укажите длину в мм"), "Укажите длину в мм");
        assert_eq!(clean_fillers("Письмо Э. Григга"), "Письмо Э. Григга");
        assert_eq!(clean_fillers("Запиши букву э"), "Запиши букву э");
    }

    #[test]
    fn removes_drawn_out_sound_and_keeps_question_mark() {
        assert_eq!(clean_fillers("Почему? А-а"), "Почему?");
        assert_eq!(clean_fillers("Почему? А-а, как бы"), "Почему? Как бы");
    }

    #[test]
    fn removes_unconditional_filler_at_sentence_start() {
        assert_eq!(clean_fillers("Хм, это интересно"), "Это интересно");
        assert_eq!(clean_fillers("это э, странно"), "это, странно");
    }

    #[test]
    fn does_not_capitalize_after_mid_sentence_filler() {
        assert_eq!(clean_fillers("мы видели, хм, дом"), "мы видели, дом");
        assert_eq!(clean_fillers("он сказал, э, привет"), "он сказал, привет");
    }

    #[test]
    fn never_glues_neighbouring_words() {
        assert_eq!(clean_fillers("проверка эээ всяких"), "проверка всяких");
        assert_eq!(clean_fillers("Проверка ммм. Сто"), "Проверка. Сто");
    }

    #[test]
    fn removes_multiword_verbal_fillers() {
        assert_eq!(clean_fillers("ну типа это как бы тест"), "это как бы тест");
        // The first surviving word keeps the sentence's capitalisation.
        assert_eq!(clean_fillers("Короче, в общем, тест"), "Тест");
        assert_eq!(clean_fillers("сказал, ну типа, привет"), "сказал, привет");
        assert_eq!(clean_fillers("Короче, я согласен"), "Я согласен");
        assert_eq!(clean_fillers("В общем-то, пора"), "Пора");
        assert_eq!(clean_fillers("Ну типа 12 пунктов"), "12 пунктов");
    }

    #[test]
    fn preserves_quoted_sounds_and_unambiguous_separators() {
        for line in [
            "Повтори «ну типа это как бы тест».",
            "Скажи «хм» и «э-э-э».",
            "Не меняй \"короче, это тест\".",
            "Запиши `хм`.",
            "Как бы я ни старался, ничего не выходит.",
            "Короче, чем вчера.",
            "Сделай короче, пожалуйста.",
            "В общем-то случае",
            "Уточни, какого типа, затем выбери.",
            "Короче.",
        ] {
            assert_eq!(clean_fillers(line), line);
        }
        assert_eq!(clean_fillers("Скажи, эээ, «хм  хм»."), "Скажи, «хм  хм».");
    }

    #[test]
    fn leaves_conjunctions_alone() {
        assert_eq!(clean_fillers("а потом мы пошли"), "а потом мы пошли");
        assert_eq!(clean_fillers("у него есть"), "у него есть");
    }

    #[test]
    fn untouched_input_is_byte_identical() {
        let input = "Hello, world! Это обычный текст без филлеров.";
        assert_eq!(clean_fillers(input), input);
        assert_eq!(
            clean_fillers("растение и телеграмма"),
            "растение и телеграмма"
        );
    }

    #[test]
    fn is_idempotent() {
        let once = clean_fillers("Ну-у-у, ну типа, эээ, это как бы тест");
        assert_eq!(clean_fillers(&once), once);
    }

    #[test]
    fn handles_empty_input() {
        assert_eq!(clean_fillers(""), "");
    }

    #[test]
    fn does_not_touch_digits() {
        assert_eq!(
            clean_fillers("Температура 100 градусов"),
            "Температура 100 градусов"
        );
    }
}
