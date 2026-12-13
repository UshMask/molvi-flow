//! OpenAI-compatible LLM client for text polishing, context adaptation, and Ask AI workflows.

use crate::net::{NetClient, NetConfig, NetError};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
    max_tokens: u32,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessageResponse,
}

#[derive(Deserialize)]
struct ChatMessageResponse {
    content: String,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

/// How many retries a chat request may make on transient failures. One extra attempt
/// fits the "retry exactly once" lesson from the old Voica: the second try happens
/// only for timeout/network/429/5xx, never for auth or a bad request.
const CHAT_RETRIES: u32 = 1;

#[derive(Clone)]
pub struct LlmClient {
    /// Built once per client; an initialization failure is reported when a request
    /// is made instead of panicking in the constructor.
    net: Result<NetClient, String>,
    gguf: Option<std::path::PathBuf>,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl LlmClient {
    pub fn with_net_config(mut self, config: NetConfig) -> Self {
        self.net = NetClient::new(config).map_err(|error| format!("{error:#}"));
        self
    }

    pub fn new(base_url: String, api_key: String, model: String) -> Self {
        Self {
            net: NetClient::new(NetConfig::chat()).map_err(|error| format!("{error:#}")),
            gguf: None,
            base_url,
            api_key,
            model,
        }
    }

    /// Only the managed offline engine may service calls on this client.
    pub fn gguf(path: &str) -> Result<Self> {
        let path = crate::local_llm::model_path(path)?;
        let mut client = Self::new(String::new(), String::new(), "Molvi GGUF".into());
        client.gguf = Some(path);
        Ok(client)
    }

    /// Fast pre-configured RouterAI / OpenRouter client
    pub fn router_ai(api_key: String) -> Self {
        Self::new(
            "https://routerai.ru/api/v1".to_string(),
            api_key,
            "deepseek/deepseek-v4.1-flash".to_string(),
        )
    }

    /// Polishes raw speech-to-text transcript based on the active application context
    pub async fn polish_text(&self, raw_text: &str, context_guidance: &str) -> Result<String> {
        self.polish_text_with_vocabulary(raw_text, context_guidance, None)
            .await
    }

    /// Like [Self::polish_text], but also forwards the user's term dictionary to the model
    /// (settings `pass_vocab_to_llm`). The dictionary is appended to the system prompt so the
    /// model keeps the canonical spelling instead of "fixing" technical terms.
    pub async fn polish_text_with_vocabulary(
        &self,
        raw_text: &str,
        context_guidance: &str,
        vocabulary: Option<&str>,
    ) -> Result<String> {
        let system_prompt = polish_system_prompt(context_guidance, vocabulary);
        self.complete_prompt(&system_prompt, raw_text, 0.1, 1024)
            .await
    }

    /// Answers a direct spoken query and generates the response for inline pasting (Ask AI)
    pub async fn ask_ai(&self, spoken_query: &str, context_guidance: &str) -> Result<String> {
        let system_prompt = format!(
            "Ты интеллектуальный ассистент, встроенный в поле ввода пользователя. \
            Ответь на запрос кратко, содержательно и профессионально, без лишних вводных фраз. \
            Твой ответ будет сразу вставлен в документ или чат.\n\n\
            Контекст приложения:\n{}",
            context_guidance
        );

        self.complete_prompt_guarded(&system_prompt, spoken_query, 0.4, 1500, false)
            .await
    }

    /// Edits or translates already selected text in the active window (Alt+U)
    pub async fn edit_selection(&self, selection: &str, instruction: &str) -> Result<String> {
        let system_prompt = format!(
            "Ты редактор текста. Примени следующее указание к предоставленному фрагменту текста: «{}». \
            Верни ТОЛЬКО обработанный фрагмент без кавычек и комментариев.",
            instruction
        );

        self.complete_prompt(&system_prompt, selection, 0.2, 1200)
            .await
    }

    /// Fixes grammar, typos, and formatting of selected text while preserving context
    pub async fn fix_and_polish(&self, text: &str, context_guidance: &str) -> Result<String> {
        let system_prompt = format!(
            "Ты профессиональный редактор и корректор. \
            Твоя задача — исправить все орфографические, пунктуационные и грамматические ошибки в предоставленном тексте. \
            Сохраняй стиль автора и исходную разметку. \
            Верни СТРОГО исправленный текст без кавычек, пояснений и приветствий.\n\n\
            Контекст приложения:\n{}",
            context_guidance
        );

        self.complete_prompt(&system_prompt, text, 0.1, 1500).await
    }

    /// Rewrites text into formal business style
    pub async fn make_professional(&self, text: &str) -> Result<String> {
        let system_prompt = "Ты эксперт деловой коммуникации. \
            Перепиши предоставленный текст в вежливом, точном, структурированном деловом стиле. \
            Сохраняй факты, имена и цифры. \
            Верни ТОЛЬКО переписанный текст без кавычек и комментариев.";

        self.complete_prompt(system_prompt, text, 0.2, 1500).await
    }

    /// Summarizes text into concise bullet points or brief synthesis
    pub async fn summarize_text(&self, text: &str) -> Result<String> {
        let system_prompt = "Ты аналитик текста. \
            Сожми предоставленный текст в краткие, емкие тезисы (bullet points) без потери ключевого смысла. \
            Верни ТОЛЬКО тезисы.";

        self.complete_prompt(system_prompt, text, 0.3, 1500).await
    }

    /// Generic completion with custom system and user prompts
    pub async fn complete_custom_prompt(
        &self,
        system: &str,
        user: &str,
        temperature: f32,
        max_tokens: u32,
    ) -> Result<String> {
        self.complete_prompt_guarded(system, user, temperature, max_tokens, false)
            .await
    }

    fn net_client(&self) -> Result<&NetClient> {
        self.net
            .as_ref()
            .map_err(|message| anyhow!("HTTP-клиент недоступен: {message}"))
    }

    async fn complete_prompt(
        &self,
        system: &str,
        user: &str,
        temperature: f32,
        max_tokens: u32,
    ) -> Result<String> {
        self.complete_prompt_guarded(system, user, temperature, max_tokens, true)
            .await
    }

    /// Like `complete_prompt`, but lets Ask AI answers be longer than the question.
    async fn complete_prompt_guarded(
        &self,
        system: &str,
        user: &str,
        temperature: f32,
        max_tokens: u32,
        enforce_length: bool,
    ) -> Result<String> {
        let request = ChatCompletionRequest {
            model: self.model.clone(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: system.to_string(),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: user.to_string(),
                },
            ],
            temperature,
            max_tokens,
        };

        let body = serde_json::to_value(&request)
            .map_err(|error| anyhow!("не удалось сериализовать запрос LLM: {error}"))?;

        let value = if let Some(path) = &self.gguf {
            crate::local_llm::complete(path, body).await?
        } else {
            let endpoint = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
            self.net_client()?
                .post_json(&endpoint, &self.api_key, &body, CHAT_RETRIES)
                .await
                .map_err(|error| map_net_error("LLM API", error))?
        };

        let parsed: ChatCompletionResponse = serde_json::from_value(value)
            .map_err(|error| anyhow!("не удалось разобрать ответ LLM: {error}"))?;

        let choice = parsed
            .choices
            .first()
            .ok_or_else(|| anyhow!("Empty response from LLM"))?;

        Ok(guard_llm_output_with(
            user,
            &choice.message.content,
            enforce_length,
        ))
    }
}

/// Builds the system prompt for the dictation polish pass. The optional user vocabulary is
/// appended so the model keeps the canonical spelling of technical terms (settings
/// `pass_vocab_to_llm`). Pure and unit-tested; no network involved.
fn polish_system_prompt(context_guidance: &str, vocabulary: Option<&str>) -> String {
    let mut prompt = format!(
        "Ты профессиональный редактор надиктованного текста. \
        Твоя задача — исправить ослышки и неточности распознавания речи, расставить заглавные буквы и пунктуацию, \
        сохраняя авторскую мысль. \
        Ни в коем случае не здоровайся, не объясняй правки и не вступай в диалог. \
        Выдавай СТРОГО один финальный отредактированный текст.\n\n\
        Указания по контексту целевого приложения:\n{}",
        context_guidance
    );

    if let Some(vocabulary) = vocabulary {
        let vocabulary = vocabulary.trim();
        if !vocabulary.is_empty() {
            prompt.push_str(
                "\n\nПользовательский словарь терминов (сохраняй именно такое написание):\n",
            );
            prompt.push_str(vocabulary);
        }
    }

    prompt
}

/// Turns a typed network failure into an anyhow error whose top-level Display is the
/// actionable Russian sentence (the UI prints exactly that), with the technical
/// provider detail kept in the error chain for logs and `{:#}`.
fn map_net_error(api: &str, error: NetError) -> anyhow::Error {
    let technical = match error.status {
        Some(status) => format!("{api} error (HTTP {status}): {}", error.message),
        None => format!("{api} error: {}", error.message),
    };
    anyhow!("{technical}").context(error.user_message())
}

/// Removes reasoning-model output from a chat answer.
///
/// Handles `<think>...</think>`, `<thinking>...</thinking>` and
/// `<reasoning>...</reasoning>` (case-insensitive, attributes allowed), nested
/// blocks, and an unclosed trailing block: when the answer was cut off by the token
/// limit in the middle of a thought, everything from the opening tag to the end is
/// dropped. Ordinary angle brackets and unrelated tags are left untouched. The result
/// is trimmed.
pub fn strip_thinking_blocks(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut depth = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some((closing, tag_end)) = parse_thinking_tag(bytes, i) {
                if closing {
                    if depth > 0 {
                        depth -= 1;
                        if depth == 0 {
                            last = tag_end;
                        }
                        i = tag_end;
                        continue;
                    }
                    // A stray closing tag is ordinary text: leave it where it is.
                } else {
                    if depth == 0 {
                        out.push_str(&text[last..i]);
                    }
                    depth += 1;
                    i = tag_end;
                    continue;
                }
            }
        }
        i += 1;
    }

    if depth == 0 {
        out.push_str(&text[last..]);
    }
    // With depth > 0 an unclosed reasoning block swallowed the tail: the text before it
    // was already copied when the block opened, and nothing useful follows the tag.
    out.trim().to_string()
}

/// Parses a `<think>`-family tag at byte `start` and returns `(is_closing, end)`.
fn parse_thinking_tag(bytes: &[u8], start: usize) -> Option<(bool, usize)> {
    const TAGS: [&str; 3] = ["think", "thinking", "reasoning"];

    let mut i = start + 1;
    let closing = if bytes.get(i) == Some(&b'/') {
        i += 1;
        true
    } else {
        false
    };

    let name_start = i;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let name = std::str::from_utf8(&bytes[name_start..i]).ok()?;
    if !TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag)) {
        return None;
    }

    let name_end = i;
    while i < bytes.len() && bytes[i] != b'>' {
        if bytes[i] == b'<' {
            return None;
        }
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }

    // Opening tags may carry attributes (`<think type=x>`); closing tags stop right
    // after the name. Anything else (`<thinker>`, `<think_>`) is not our tag.
    let rest = &bytes[name_end..i];
    if let Some(first) = rest.first() {
        if !first.is_ascii_whitespace() || (closing && !rest.iter().all(u8::is_ascii_whitespace)) {
            return None;
        }
    }

    Some((closing, i + 1))
}

/// Fail-open guard for LLM answers: a reasoner must never replace the user's text
/// with an empty string or with a rambling answer several times longer than the input.
///
/// `output` is cleaned of reasoning blocks first; if nothing usable remains, or the
/// cleaned text exceeds twice the input length plus 200 characters, the original input
/// is returned untouched. Otherwise the cleaned text is returned.
pub fn guard_llm_output(input: &str, output: &str) -> String {
    guard_llm_output_with(input, output, true)
}

/// Shared guard implementation. `enforce_length` is enabled for rewrite/cleanup
/// tasks (the answer must stay close to the source text) and disabled for Ask AI,
/// where a legitimate answer may be much longer than the spoken question.
fn guard_llm_output_with(input: &str, output: &str, enforce_length: bool) -> String {
    let stripped = strip_thinking_blocks(output);
    if stripped.is_empty() {
        return input.to_string();
    }
    if enforce_length && stripped.chars().count() > 2 * input.chars().count() + 200 {
        return input.to_string();
    }
    stripped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_closed_think_block() {
        assert_eq!(
            strip_thinking_blocks("Ответ<think>размышление</think>готово"),
            "Ответготово"
        );
        assert_eq!(strip_thinking_blocks("A<THINK>secret</THINK>B"), "AB");
        assert_eq!(
            strip_thinking_blocks("A<think type=x>secret</think>B"),
            "AB"
        );
    }

    #[test]
    fn strips_thinking_and_reasoning_blocks() {
        assert_eq!(strip_thinking_blocks("A<thinking>hmm</thinking>B"), "AB");
        assert_eq!(strip_thinking_blocks("A<reasoning>why</reasoning>B"), "AB");
    }

    #[test]
    fn strips_unclosed_trailing_block() {
        assert_eq!(
            strip_thinking_blocks("answer\n<think>cut off mid-thought"),
            "answer"
        );
        assert_eq!(strip_thinking_blocks("<reasoning>only thought"), "");
        assert_eq!(
            strip_thinking_blocks("answer\n<THINKING>cut, no closing tag here"),
            "answer"
        );
    }

    #[test]
    fn strips_nested_blocks() {
        assert_eq!(
            strip_thinking_blocks("A<think>one<reasoning>two</reasoning>three</think>B"),
            "AB"
        );
    }

    #[test]
    fn leaves_plain_text_and_normal_angle_brackets_alone() {
        let text = "x < y > z, <div>hello</div>, a < b";
        assert_eq!(strip_thinking_blocks(text), text);
        assert_eq!(strip_thinking_blocks("a </think> b"), "a </think> b");
        assert_eq!(strip_thinking_blocks("  hello  "), "hello");
        assert_eq!(
            strip_thinking_blocks("<thinker>not a block</thinker>"),
            "<thinker>not a block</thinker>"
        );
    }

    #[test]
    fn guard_fails_open_on_empty_output() {
        assert_eq!(guard_llm_output("Привет", ""), "Привет");
        assert_eq!(guard_llm_output("Привет", "   "), "Привет");
        assert_eq!(
            guard_llm_output("Привет", "<think>only thinking</think>"),
            "Привет"
        );
    }

    #[test]
    fn polish_prompt_forwards_the_optional_vocabulary() {
        let plain = polish_system_prompt("контекст", None);
        assert!(!plain.contains("Пользовательский словарь"));
        assert!(plain.contains("контекст"));

        let with_vocabulary = polish_system_prompt("контекст", Some("  Kubernetes\nGigaAM  "));
        assert!(with_vocabulary.contains("Пользовательский словарь"));
        assert!(with_vocabulary.contains("Kubernetes"));
        assert!(with_vocabulary.contains("GigaAM"));

        let blank = polish_system_prompt("контекст", Some("   \n  "));
        assert!(!blank.contains("Пользовательский словарь"));
    }

    #[test]
    fn guard_fails_open_on_oversized_output() {
        let input = "Привет";
        let output = "а".repeat(3 * input.chars().count() + 200);
        assert_eq!(guard_llm_output(input, &output), input);
        // Ask AI answers are allowed to be much longer than the question.
        assert_eq!(
            guard_llm_output_with(input, &output, false),
            output,
            "lenient guard must keep a legitimate long AI answer"
        );
        // Reasoning blocks are still stripped in lenient mode.
        assert_eq!(
            guard_llm_output_with("q", "<think>x</think>answer", false),
            "answer"
        );
    }

    #[test]
    fn guard_accepts_normal_output() {
        assert_eq!(
            guard_llm_output("привет мир", "Привет, мир!"),
            "Привет, мир!"
        );
        assert_eq!(guard_llm_output("вопрос", "<think>x</think>Ответ"), "Ответ");
        assert_eq!(guard_llm_output("текст", "  текст  "), "текст");
    }

    #[test]
    fn guard_counts_characters_not_bytes() {
        let input = "Привет"; // 6 chars, 12 bytes
        let allowed = "а".repeat(2 * input.chars().count() + 200);
        assert_eq!(guard_llm_output(input, &allowed), allowed);

        let too_long = "а".repeat(2 * input.chars().count() + 201);
        assert_eq!(guard_llm_output(input, &too_long), input);
    }

    #[test]
    fn llm_client_constructors_need_no_network() {
        let client = LlmClient::router_ai("test-key".to_string());
        assert_eq!(client.base_url, "https://routerai.ru/api/v1");
        assert_eq!(client.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(client.api_key, "test-key");

        let custom = LlmClient::new(
            "https://example.invalid/v1".to_string(),
            "k".to_string(),
            "m".to_string(),
        );
        assert_eq!(custom.base_url, "https://example.invalid/v1");
    }
}
