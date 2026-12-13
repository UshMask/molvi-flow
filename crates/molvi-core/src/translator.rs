//! Machine translation pipeline supporting automatic language direction detection,
//! speculative local drafting, and LLM-powered neural translation.

use crate::llm::LlmClient;
use anyhow::{anyhow, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageDirection {
    Auto,
    RuToEn,
    EnToRu,
    Custom,
}

pub struct Translator {
    llm: Option<LlmClient>,
}

impl Translator {
    pub fn new(llm: Option<LlmClient>) -> Self {
        Self { llm }
    }

    /// Automatically detects language direction by counting Cyrillic vs Latin glyphs.
    pub fn detect_direction(text: &str) -> LanguageDirection {
        let cyrillic_count = text
            .chars()
            .filter(|c| ('\u{0400}'..='\u{04FF}').contains(c))
            .count();
        let latin_count = text.chars().filter(|c| c.is_ascii_alphabetic()).count();

        if cyrillic_count >= latin_count && cyrillic_count > 0 {
            LanguageDirection::RuToEn
        } else {
            LanguageDirection::EnToRu
        }
    }

    /// Fast speculative draft (< 50ms) to provide immediate feedback to the UI
    /// before the full LLM translation completes.
    pub fn speculative_draft(text: &str) -> String {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return String::new();
        }

        let dir = Self::detect_direction(trimmed);
        match dir {
            LanguageDirection::RuToEn => {
                // High-frequency fast vocabulary heuristics for instant preview
                let words: Vec<&str> = trimmed.split_whitespace().collect();
                if words.len() <= 3 {
                    let lower = trimmed.to_lowercase();
                    match lower.as_str() {
                        "привет" => return "Hello".to_string(),
                        "привет мир" => return "Hello world".to_string(),
                        "да" => return "Yes".to_string(),
                        "нет" => return "No".to_string(),
                        "спасибо" => return "Thank you".to_string(),
                        "пожалуйста" => return "Please".to_string(),
                        "хорошо" => return "Okay".to_string(),
                        _ => {}
                    }
                }
                format!("⏳ [Draft: RU→EN] {}", trimmed)
            }
            _ => {
                let lower = trimmed.to_lowercase();
                match lower.as_str() {
                    "hello" => return "Привет".to_string(),
                    "hello world" => return "Привет, мир".to_string(),
                    "yes" => return "Да".to_string(),
                    "no" => return "Нет".to_string(),
                    "thanks" | "thank you" => return "Спасибо".to_string(),
                    "please" => return "Пожалуйста".to_string(),
                    "ok" | "okay" => return "Хорошо".to_string(),
                    _ => {}
                }
                format!("⏳ [Draft: EN→RU] {}", trimmed)
            }
        }
    }

    /// Translates text with automatic direction or specific target language.
    pub async fn translate(&self, text: &str, target_lang: Option<&str>) -> Result<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }

        let target = match target_lang {
            Some(l) => l.to_string(),
            None => {
                let dir = Self::detect_direction(trimmed);
                match dir {
                    LanguageDirection::RuToEn => "английский".to_string(),
                    _ => "русский".to_string(),
                }
            }
        };

        if let Some(ref llm) = self.llm {
            let system_prompt = format!(
                "Ты профессиональный синхронный переводчик. \
                Переведи текст на {target} язык. \
                Сохраняй исходное форматирование, спецсимволы, код, теги и регистр. \
                Ничего не добавляй от себя, не пиши пояснений и не обрамляй в кавычки. \
                Верни ТОЛЬКО готовый перевод."
            );

            llm.complete_custom_prompt(&system_prompt, trimmed, 0.2, 2048)
                .await
        } else {
            Err(anyhow!("API ключ LLM не настроен для перевода"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_direction_detection() {
        assert_eq!(
            Translator::detect_direction("Привет мир"),
            LanguageDirection::RuToEn
        );
        assert_eq!(
            Translator::detect_direction("Hello world"),
            LanguageDirection::EnToRu
        );
        assert_eq!(
            Translator::detect_direction("def calculate_sum(a, b):"),
            LanguageDirection::EnToRu
        );
        assert_eq!(
            Translator::detect_direction("Функция возвращает результат"),
            LanguageDirection::RuToEn
        );
    }

    #[test]
    fn test_speculative_draft() {
        assert_eq!(Translator::speculative_draft("Привет"), "Hello");
        assert_eq!(Translator::speculative_draft("Hello"), "Привет");
        assert!(
            Translator::speculative_draft("Некоторый длинный русский текст для перевода")
                .contains("Draft: RU→EN")
        );
        assert!(
            Translator::speculative_draft("Some long English sentence for translation")
                .contains("Draft: EN→RU")
        );
    }
}
