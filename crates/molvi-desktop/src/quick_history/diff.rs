//! Word alignment followed by grapheme alignment for spelling corrections.
//! Keep the comparison separate from both clipboard strings.
use crate::{DiffLine, DiffSpan, DiffWord, QuickHistoryWindow};
use similar::{capture_diff_slices_deadline, Algorithm, DiffTag};
use slint::ModelRc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffKind {
    Plain,
    Removed,
    Added,
}

pub(super) type Runs = Vec<(DiffKind, String)>;

fn emit(out: &mut Runs, kind: DiffKind, text: &[&str]) {
    if !text.is_empty() {
        out.push((kind, text.concat()));
    }
}

fn replace_word(out: &mut Runs, old: &str, new: &str, until: Instant) {
    use DiffKind::*;
    let a: Vec<_> = old.graphemes(true).collect();
    let b: Vec<_> = new.graphemes(true).collect();
    let edits = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(until));
    let shared: usize = edits
        .iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| op.old_range().len())
        .sum();
    // Highlight unrelated words in full, even if they share a few letters.
    if shared * 2 < a.len().max(b.len()) {
        emit(out, Removed, &[old]);
        emit(out, Added, &[new]);
        return;
    }
    for edit in edits {
        let before = &a[edit.old_range()];
        let after = &b[edit.new_range()];
        if edit.tag() == DiffTag::Equal {
            emit(out, Plain, after);
        } else {
            emit(out, Removed, before);
            emit(out, Added, after);
        }
    }
}

pub(super) fn compare(original: &str, result: &str) -> Runs {
    use DiffKind::*;
    let a: Vec<_> = original.split_word_bounds().collect();
    let b: Vec<_> = result.split_word_bounds().collect();
    // Keep a word aligned when a neighbouring deletion capitalizes it.
    let folded = |tokens: &[&str]| tokens.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
    let until = Instant::now() + Duration::from_millis(50);
    let mut out = Runs::new();
    for edit in
        capture_diff_slices_deadline(Algorithm::Myers, &folded(&a), &folded(&b), Some(until))
    {
        let before = &a[edit.old_range()];
        let after = &b[edit.new_range()];
        if edit.tag() == DiffTag::Equal {
            let mut start = 0;
            for (i, (old, new)) in before.iter().zip(after).enumerate() {
                if old != new {
                    emit(&mut out, Plain, &after[start..i]);
                    replace_word(&mut out, old, new, until);
                    start = i + 1;
                }
            }
            emit(&mut out, Plain, &after[start..]);
            continue;
        }
        let word = |s: &&str| s.chars().any(char::is_alphanumeric);
        if let ([old, tail_a @ ..], [new, tail_b @ ..]) = (before, after) {
            if word(old) && word(new) && !tail_a.iter().any(word) && !tail_b.iter().any(word) {
                replace_word(&mut out, old, new, until);
                emit(&mut out, Removed, tail_a);
                emit(&mut out, Added, tail_b);
                continue;
            }
        }
        emit(&mut out, Removed, before);
        emit(&mut out, Added, after);
    }
    out
}

pub(super) fn show(p: &QuickHistoryWindow, runs: &Runs) {
    p.set_before_changes(lines(runs, DiffKind::Removed));
    p.set_after_changes(lines(runs, DiffKind::Added));
}

// Filter before grouping so neither version wraps around the other one's edits.
// Wrap a corrected word as a unit, including its punctuation. Keep explicit
// line breaks and allow long unbroken URLs to wrap inside the narrow popup.
pub(super) fn lines(runs: &Runs, side: DiffKind) -> ModelRc<DiffLine> {
    let mut lines = Vec::new();
    let mut words = Vec::new();
    let mut spans: Vec<DiffSpan> = Vec::new();
    let mut count = 0;
    let mut space = false;
    let flush = |words: &mut Vec<DiffWord>, spans: &mut Vec<DiffSpan>| {
        if !spans.is_empty() {
            words.push(DiffWord {
                spans: ModelRc::from(spans.as_slice()),
            });
            spans.clear();
        }
    };
    for (kind, text) in runs {
        if *kind != DiffKind::Plain && *kind != side {
            continue;
        }
        for g in text.graphemes(true) {
            let newline = matches!(g, "\n" | "\r" | "\r\n");
            let blank = g.trim().is_empty();
            if newline || (space && !blank) || count >= 18 {
                flush(&mut words, &mut spans);
                count = 0;
            }
            space = blank;
            if newline {
                lines.push(DiffLine {
                    words: ModelRc::from(words.as_slice()),
                });
                words.clear();
                continue;
            }
            let changed_text = !blank && *kind == side;
            if let Some(span) = spans.last_mut().filter(|s| s.changed_text == changed_text) {
                span.body.push_str(g);
            } else {
                spans.push(DiffSpan {
                    body: g.into(),
                    changed_text,
                });
            }
            count += 1;
        }
    }
    flush(&mut words, &mut spans);
    lines.push(DiffLine {
        words: ModelRc::from(words.as_slice()),
    });
    ModelRc::from(lines.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiffKind::*;

    #[test]
    fn spelling_punctuation_and_replacements() {
        let runs = compare("Превет мир", "Привет, мир!");
        assert!(runs.contains(&(Removed, "е".into())));
        assert!(runs.contains(&(Added, "и".into())));
        assert!(runs.contains(&(Added, ",".into())));
        assert!(runs.contains(&(Added, "!".into())));
        let capital = compare("Давайте перенесём встречу", "Перенесём встречу");
        assert!(capital.contains(&(Removed, "п".into())));
        assert!(capital.contains(&(Added, "П".into())));
        assert_eq!(
            compare("дом", "машина"),
            [(Removed, "дом".into()), (Added, "машина".into())]
        );
        assert_eq!(compare("👩‍💻", "👩‍🎨")[0].1, "👩‍💻");
    }

    #[test]
    fn replacement_is_never_concatenated_in_either_pane() {
        use slint::Model;
        let runs = compare("Превет, дом!", "Привет, машина?");
        for (side, expected, changes) in [
            (Removed, "Превет, дом!", "едом!"),
            (Added, "Привет, машина?", "имашина?"),
        ] {
            let mut shown = String::new();
            let mut marked = String::new();
            for line in lines(&runs, side).iter() {
                for word in line.words.iter() {
                    for span in word.spans.iter() {
                        shown.push_str(&span.body);
                        if span.changed_text {
                            marked.push_str(&span.body);
                        }
                    }
                }
            }
            assert_eq!(shown, expected);
            assert_eq!(marked, changes);
        }
    }

    #[test]
    fn comparison_preserves_both_versions() {
        for (old, new) in [
            ("", "текст"),
            ("удалить", ""),
            ("без правок", "без правок"),
            ("Я ну я напишу.", "Я напишу!"),
            ("всё\r\nещё", "Всё\nещё..."),
            ("В 12:30 <b>тут</b>?", "В 13:30 тут."),
            ("Иван", "иван"),
        ] {
            let runs = compare(old, new);
            let collect = |keep: fn(DiffKind) -> bool| {
                runs.iter()
                    .filter(|(k, _)| keep(*k))
                    .map(|(_, s)| s.as_str())
                    .collect::<String>()
            };
            assert_eq!(collect(|k| matches!(k, Plain | Removed)), old);
            assert_eq!(collect(|k| k != Removed), new);
        }
    }
}
