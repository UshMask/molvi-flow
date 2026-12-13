//! Form-based removal of filler sounds — a port of the old Voica `Fillers.cs`.
//!
//! The rule looks at the SHAPE of a word, not at a list of spellings: a candidate is a token that
//! shrinks to one or two letters once hyphens and repeats are collapsed (`эээ` -> `э`,
//! `хмм` -> `хм`). Listing spellings is pointless — recognition writes the same mumble
//! differently every time.
//!
//! Two deliberate additions over the C# original:
//! * multi-word verbal fillers (`ну типа`, `как бы`, `короче`, `в общем`) are
//!   still removed — the previous Rust implementation did so and the product tests rely on it;
//! * when a filler is deleted exactly one of the two separators around it survives, preferring the
//!   one that carries punctuation, so neighbouring words never get glued together.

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

/// Multi-word verbal fillers kept from the pre-port implementation. Patterns are matched on whole
/// words only (whitespace or a hyphen may stand between the words).
const VERBAL_FILLERS: &[&[&str]] = &[
    &["в", "общем", "то"],
    &["в", "общем"],
    &["ну", "типа"],
    &["типа"],
    &["как", "бы"],
    &["короче"],
];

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
struct SoundState {
    result: String,
    word: String,
    sep: String,
    prev_word: String,
    sep_after: String,
    dropped: bool,
    did_drop: bool,
    pending_capital: bool,
    dropped_was_upper: bool,
}

impl SoundState {
    fn new(capacity: usize) -> Self {
        Self {
            result: String::with_capacity(capacity),
            word: String::new(),
            sep: String::new(),
            prev_word: String::new(),
            sep_after: String::new(),
            dropped: false,
            did_drop: false,
            pending_capital: false,
            dropped_was_upper: false,
        }
    }

    fn flush(&mut self) {
        if self.word.is_empty() {
            return;
        }
        let word = std::mem::take(&mut self.word);

        // Digits are never touched: collapsing repeats turned `100` into `10`. Nor are
        // all-caps abbreviations: `ИИ` collapsed to `и` and went as a filler.
        let untouchable = word.chars().any(|c| c.is_numeric())
            || (word.chars().count() >= 2
                && word.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()));
        if untouchable {
            self.result.push_str(&self.sep);
            self.result.push_str(&word);
            self.prev_word = word;
            self.sep.clear();
            self.dropped = false;
            return;
        }

        let collapsed = collapsed(&word);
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
            restore_case(&collapsed, &word)
        } else {
            word.clone()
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
    fn pick_separator(&mut self) {
        if !has_punct(&self.sep) && has_punct(&self.sep_after) {
            self.sep = std::mem::take(&mut self.sep_after);
        }
        if (self.result.is_empty() && self.dropped_was_upper) || ends_sentence(&self.sep) {
            self.pending_capital = true;
        }
        self.dropped_was_upper = false;
        self.sep_after.clear();
        self.dropped = false;
    }
}

/// Removes filler sounds, leaving the rest of the text exactly as it was.
pub fn clean_fillers(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let (stripped, dropped_phrases) = strip_verbal_fillers(input);
    let (stripped, dropped_sounds) = strip_sounds(&stripped);
    // The tidy-up repairs traces of a removal. With nothing removed it must not run: it would
    // reformat punctuation nobody asked it to touch.
    if dropped_phrases || dropped_sounds {
        tidy(&stripped)
    } else {
        stripped
    }
}

fn strip_sounds(text: &str) -> (String, bool) {
    let mut state = SoundState::new(text.len());
    for ch in text.chars() {
        if ch.is_alphanumeric() || is_hyphen(ch) {
            if state.dropped {
                state.pick_separator();
            }
            state.word.push(ch);
        } else {
            state.flush();
            if state.dropped {
                state.sep_after.push(ch);
            } else {
                state.sep.push(ch);
            }
        }
    }
    if state.dropped {
        state.pick_separator();
    }
    state.flush();
    let trailing = std::mem::take(&mut state.sep);
    state.result.push_str(&trailing);
    (state.result, state.did_drop)
}

/// Cleans up after a removal, and only after one: a doubled space and a mark left at the very start
/// of the line. The punctuation of the surrounding text is not touched.
fn tidy(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut collapsed = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' || ch == '\t' {
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            if j - i >= 2 {
                collapsed.push(' ');
            } else {
                collapsed.push(ch);
            }
            i = j;
        } else {
            collapsed.push(ch);
            i += 1;
        }
    }
    let trimmed = collapsed.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | '…')
    });
    trimmed.trim().to_string()
}

fn tokenize_words(text: &str) -> Vec<(usize, usize)> {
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

/// Only whitespace or a hyphen may stand between the words of a verbal filler.
fn is_gluable(text: &str, end: usize, next_start: usize) -> bool {
    if end >= next_start {
        return true;
    }
    text[end..next_start]
        .chars()
        .all(|c| c.is_whitespace() || is_hyphen(c))
}

/// First verbal-filler match: `(match_start, match_end, prev_word_end, next_word_start, at_start)`.
fn find_verbal_filler(text: &str) -> Option<(usize, usize, usize, usize, bool)> {
    let words = tokenize_words(text);
    if words.is_empty() {
        return None;
    }
    for start_index in 0..words.len() {
        for pattern in VERBAL_FILLERS {
            if start_index + pattern.len() > words.len() {
                continue;
            }
            let mut matches = true;
            for (offset, expected) in pattern.iter().enumerate() {
                let (begin, end) = words[start_index + offset];
                if text[begin..end].to_lowercase().as_str() != *expected {
                    matches = false;
                    break;
                }
                if offset > 0 {
                    let previous_end = words[start_index + offset - 1].1;
                    if !is_gluable(text, previous_end, begin) {
                        matches = false;
                        break;
                    }
                }
            }
            if matches {
                let match_start = words[start_index].0;
                let match_end = words[start_index + pattern.len() - 1].1;
                let prev_end = if start_index == 0 {
                    0
                } else {
                    words[start_index - 1].1
                };
                let next_start = if start_index + pattern.len() < words.len() {
                    words[start_index + pattern.len()].0
                } else {
                    text.len()
                };
                return Some((
                    match_start,
                    match_end,
                    prev_end,
                    next_start,
                    start_index == 0,
                ));
            }
        }
    }
    None
}

fn strip_verbal_fillers(input: &str) -> (String, bool) {
    let mut text = input.to_string();
    let mut did_drop = false;
    while let Some((match_start, match_end, prev_end, next_start, at_start)) =
        find_verbal_filler(&text)
    {
        let phrase_is_upper = text[match_start..match_end]
            .chars()
            .next()
            .map(|c| c.is_uppercase())
            .unwrap_or(false);
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..prev_end]);
        if next_start < text.len() {
            let sep_before = &text[prev_end..match_start];
            let sep_after = &text[match_end..next_start];
            let chosen = if at_start {
                String::new()
            } else if !has_punct(sep_before) && has_punct(sep_after) {
                sep_after.to_string()
            } else {
                sep_before.to_string()
            };
            out.push_str(&chosen);
            let mut rest = text[next_start..].to_string();
            if (at_start && phrase_is_upper) || (!chosen.is_empty() && ends_sentence(&chosen)) {
                rest = capitalize_first(&rest);
            }
            out.push_str(&rest);
        } else if ends_sentence(&text[match_end..next_start]) {
            out.push_str(&text[match_end..next_start]);
        }
        text = out;
        did_drop = true;
    }
    (text, did_drop)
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
    }

    #[test]
    fn removes_drawn_out_sound_and_keeps_question_mark() {
        assert_eq!(clean_fillers("Почему? А-а, как бы"), "Почему?");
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
        assert_eq!(clean_fillers("ну типа это как бы тест"), "это тест");
        // The first surviving word keeps the sentence's capitalisation.
        assert_eq!(clean_fillers("Короче, в общем, тест"), "Тест");
        assert_eq!(clean_fillers("сказал, ну типа, привет"), "сказал, привет");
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
