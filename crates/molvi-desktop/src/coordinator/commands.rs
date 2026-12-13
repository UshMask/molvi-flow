//! Voice edits are confined to this dictation. They cannot change preferences,
//! touch another window, add a provider or override a privacy decision.
use molvi_core::{scenario::Stage, Settings};

#[derive(Clone, Copy)]
enum Edit {
    Paragraph,
    RemoveSentence,
    Restart,
    Undo,
    List,
    Formal,
    English,
}

const PHRASES: &[(&str, Edit)] = &[
    ("новый абзац", Edit::Paragraph),
    ("удали последнее предложение", Edit::RemoveSentence),
    ("начни заново", Edit::Restart),
    ("отмени последнее исправление", Edit::Undo),
    ("сделай списком", Edit::List),
    ("переформулируй официально", Edit::Formal),
    ("переведи на английский", Edit::English),
];

#[derive(Default, Clone)]
struct Draft {
    text: String,
    list: bool,
    formal: bool,
    english: bool,
}

impl Draft {
    fn append(&mut self, rest: &str) {
        let rest = rest.trim();
        if !self.text.is_empty() && !self.text.ends_with('\n') && !rest.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(rest);
    }

    fn edit(&mut self, edit: Edit) {
        match edit {
            Edit::Paragraph => self.text.push_str("\n\n"),
            Edit::Restart => *self = Self::default(),
            Edit::RemoveSentence => {
                let cut = self
                    .text
                    .trim_end_matches(['.', '!', '?', '…', ' ', '\n'])
                    .rmatch_indices(['.', '!', '?', '…', '\n'])
                    .next()
                    .map_or(0, |(at, punct)| at + punct.len());
                self.text.truncate(cut);
            }
            Edit::List => self.list = true,
            Edit::Formal => self.formal = true,
            Edit::English => self.english = true,
            Edit::Undo => unreachable!("undo uses the saved revision"),
        }
    }
}

pub(super) fn apply(raw: &str, settings: &mut Settings, stages: &[Stage], mode: &str) -> String {
    if !settings.voice_commands_enabled || matches!(mode, "CAPTIONS" | "REWIND" | "AI") {
        return raw.into();
    }
    let tokens = raw
        .split_whitespace()
        .map(|token| {
            let at = token.as_ptr() as usize - raw.as_ptr() as usize;
            (
                at,
                at + token.len(),
                token
                    .trim_matches(['.', ',', ':', ';', '!', '?', '…'])
                    .to_lowercase(),
            )
        })
        .collect::<Vec<_>>();
    let mut draft = Draft::default();
    let mut undo: Option<(Draft, usize)> = None;
    let mut cursor = 0;
    for (i, (at, _, token)) in tokens.iter().enumerate() {
        if token != "команда" || *at < cursor {
            continue;
        }
        let Some((phrase, edit)) = PHRASES.iter().find(|(phrase, _)| {
            phrase.split_whitespace().enumerate().all(|(j, word)| {
                tokens
                    .get(i + j + 1)
                    .is_some_and(|(_, _, spoken)| spoken == word)
            })
        }) else {
            continue;
        };
        // Keep unknown commands and disabled provider requests verbatim.
        if (matches!(edit, Edit::Formal) && !stages.contains(&Stage::Polish))
            || (matches!(edit, Edit::English) && !stages.contains(&Stage::Translate))
        {
            continue;
        }
        draft.append(&raw[cursor..*at]);
        cursor = tokens[i + phrase.split_whitespace().count()].1;
        if matches!(edit, Edit::Undo) {
            if let Some((mut previous, after_edit)) = undo.take() {
                previous.append(&draft.text[after_edit..]);
                draft = previous;
            }
        } else {
            let previous = draft.clone();
            draft.edit(*edit);
            undo = Some((previous, draft.text.len()));
        }
    }
    if cursor == 0 {
        return raw.into();
    }
    draft.append(&raw[cursor..]);
    if draft.formal {
        settings
            .ai_prompt
            .push_str("\nИспользуй официальный деловой стиль без изменения смысла.");
    }
    if draft.english {
        settings.translation_target = "en".into();
    }
    if draft.list {
        draft
            .text
            .split([',', ';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("• {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        draft.text.trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(raw: &str) -> String {
        let mut settings = Settings {
            voice_commands_enabled: true,
            ..Default::default()
        };
        apply(raw, &mut settings, &[], "RU")
    }

    #[test]
    fn no_implicit_commands_in_quotes_background_or_regular_dictation() {
        let raw = "Итоги. Команда, начни заново! Результат.";
        let mut settings = Settings::default();
        assert_eq!(apply(raw, &mut settings, &[], "RU"), raw);
        settings.voice_commands_enabled = true;
        for mode in ["CAPTIONS", "REWIND", "AI"] {
            assert_eq!(apply(raw, &mut settings, &[], mode), raw);
        }
        assert_eq!(edit("Начни заново"), "Начни заново");
        assert_eq!(edit("«команда начни заново»"), "«команда начни заново»");
        assert_eq!(
            edit("Моя команда разработчиков"),
            "Моя команда разработчиков"
        );
        assert_eq!(edit(raw), "Результат.");
    }

    #[test]
    fn editing_preserves_unicode_and_undo_keeps_subsequent_words() {
        assert_eq!(edit("Один. Команда: новый абзац. Два!"), "Один.\n\nДва!");
        assert_eq!(edit("Да! Нет… команда удали последнее предложение"), "Да!");
        assert_eq!(edit("Да! Нет… команда удали последнее предложение Ещё. команда отмени последнее исправление"), "Да! Нет… Ещё.");
        assert_eq!(
            edit("Чай, мёд; хлеб команда сделай списком"),
            "• Чай\n• мёд\n• хлеб"
        );
    }

    #[test]
    fn commands_never_add_a_provider() {
        let raw = "Текст команда переведи на английский команда переформулируй официально";
        assert_eq!(edit(raw), raw);
        let mut settings = Settings {
            voice_commands_enabled: true,
            translation_target: "fr".into(),
            ..Default::default()
        };
        assert_eq!(
            apply(raw, &mut settings, &[Stage::Translate, Stage::Polish], "RU"),
            "Текст"
        );
        assert_eq!(settings.translation_target, "en");
        assert!(settings.ai_prompt.contains("официальный"));
    }
}
