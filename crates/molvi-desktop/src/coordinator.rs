//! Speech processing service. No windows, clipboard writes or mutable UI state.
use anyhow::{anyhow, Result};
use molvi_core::scenario::{Scenario, Stage};
use molvi_core::session::{SessionState, SessionTicket};
use molvi_core::{
    encode_wav, EngineChoice, EngineResolution, GroqWhisperClient, LlmClient, LocalEngine,
    Settings, TextRuleOptions, TextRules, TranslationBackend, TARGET_SAMPLE_RATE,
};
use std::sync::Arc;

mod commands;

/// Shared by the real Rules stage and the local, text-only dictionary check.
pub(crate) fn apply_text_rules(input: &str, settings: &Settings, vocabulary: &str) -> String {
    let transform = |text: &str| {
        TextRules::apply_full(
            text,
            TextRuleOptions {
                clean_fillers: settings.remove_fillers,
                fix_terms: settings.fix_terms_by_rules,
                balance_quotes: settings.fix_quotes,
            },
            vocabulary,
        )
    };
    let cleaned = if settings.protect_code {
        molvi_core::code_protection::map_prose(input, transform)
    } else {
        transform(input)
    };
    if settings.smart_formatting {
        TextRules::smart_format(&cleaned)
    } else {
        cleaned
    }
}

pub enum Vocabulary<'a> {
    Fixed(String),
    ForApplication(&'a molvi_core::HistoryStore, &'a str),
}

impl From<String> for Vocabulary<'_> {
    fn from(text: String) -> Self {
        Self::Fixed(text)
    }
}

impl Vocabulary<'_> {
    fn resolve(&self, choice: EngineChoice, settings: &Settings) -> Result<String> {
        if !settings.fix_terms_by_rules && !settings.pass_vocab_to_llm {
            return Ok(String::new());
        }
        match self {
            Self::Fixed(text) => Ok(text.clone()),
            Self::ForApplication(store, app) => {
                let language = match choice {
                    EngineChoice::Cloud => &settings.stt_lang,
                    EngineChoice::Local
                        if settings.local_asr_model
                            == molvi_core::LocalAsrModel::MultilingualV2 =>
                    {
                        &settings.local_asr_language
                    }
                    EngineChoice::Local => "ru",
                };
                store.dictionary_vocabulary(app, language)
            }
        }
    }
}

/// Explicit island choices override only the touched stages. A user scenario
/// owns the order and allowed local-only boundary, regardless of the shortcut.
pub fn plan(settings: &Settings, scenario: Option<&Scenario>, mode: &str) -> Result<Vec<Stage>> {
    use Stage::*;
    let (polish, translate) = match mode {
        "RAW" | "AI" => (Some(false), Some(false)),
        "BOTH" => (Some(true), Some(true)),
        "POLISH_ONLY" => (Some(true), Some(false)),
        "TRANSLATE_ONLY" => (Some(false), Some(true)),
        "EN" => (None, Some(true)),
        "POLISH" => (Some(true), None),
        "NO_POLISH" => (Some(false), None),
        "NO_TRANSLATE" => (None, Some(false)),
        "RU" | "REWIND" | "CAPTIONS" => (None, None),
        _ => anyhow::bail!("Неизвестный режим диктовки"),
    };
    let stages = if let Some(scene) = scenario {
        scene.validate()?;
        let mut stages = scene.stages.clone();
        for (stage, enabled) in [(Polish, polish), (Translate, translate)] {
            match enabled {
                Some(false) => stages.retain(|s| *s != stage),
                Some(true) if !stages.contains(&stage) => stages.push(stage),
                _ => {}
            }
        }
        if scene.local_only {
            anyhow::ensure!(
                settings.editing_is_local() || (!stages.contains(&Polish) && mode != "AI"),
                "В локальном сценарии обработка ИИ отключена"
            );
            anyhow::ensure!(
                !stages.contains(&Translate) || settings.translation_backend.is_local(),
                "Локальный сценарий требует локального перевода"
            );
        }
        stages
    } else {
        let mut config = settings.clone();
        config.ai_polish_enabled = polish.unwrap_or(settings.ai_polish_enabled);
        Scenario::legacy(&config, translate.unwrap_or(settings.translate_enabled))
    };
    Ok(stages)
}

pub(crate) fn local_polish(settings: &Settings) -> bool {
    settings.editing_is_local()
}

/// Show whether the home action can send audio or text off this computer.
/// Never infer privacy from translated presentation strings.
pub fn home_location(
    settings: &Settings,
    scenario: Option<&Scenario>,
    mode: &str,
) -> Result<&'static str> {
    let stages = plan(settings, scenario, mode)?;
    let local_endpoint =
        |url: &str| molvi_core::provider::Endpoint::parse(url).is_ok_and(|e| e.local);
    let stt_local = settings.use_local_engine
        || scenario.is_some_and(|s| s.local_only)
        || local_endpoint(&settings.stt_url);
    let translation_local = settings.translation_backend.is_local()
        || (settings.translation_provider.eq_ignore_ascii_case("custom")
            && local_endpoint(&settings.translation_url));
    Ok(if !stt_local {
        "Онлайн-распознавание"
    } else if (stages.contains(&Stage::Polish) && !local_polish(settings))
        || (stages.contains(&Stage::Translate) && !translation_local)
    {
        "Текст обрабатывается онлайн"
    } else {
        "Диктовка на ПК"
    })
}

pub fn route_label(settings: &Settings, scenario: Option<&Scenario>, mode: &str) -> String {
    let stages = match plan(settings, scenario, mode) {
        Ok(stages) => stages,
        Err(error) => return error.to_string(),
    };
    let local_endpoint =
        |url: &str| molvi_core::provider::Endpoint::parse(url).is_ok_and(|e| e.local);
    let model = format!("{} · локально", settings.local_asr_model.label());
    let mut route = vec![
        if settings.use_local_engine || scenario.is_some_and(|s| s.local_only) {
            model.as_str()
        } else if local_endpoint(&settings.stt_url) {
            "STT локально"
        } else {
            "STT облако"
        },
    ];
    for stage in stages {
        match stage {
            Stage::Rules => {}
            Stage::Polish => route.push(if local_polish(settings) {
                "ИИ локально"
            } else {
                "ИИ облако"
            }),
            Stage::Translate => route.push(
                if settings.translation_backend.is_local()
                    || (settings.translation_provider.eq_ignore_ascii_case("custom")
                        && local_endpoint(&settings.translation_url))
                {
                    "перевод локально"
                } else {
                    "перевод облако"
                },
            ),
        }
    }
    if mode == "AI" {
        route.push(if local_polish(settings) {
            "ИИ локально"
        } else {
            "ИИ облако"
        });
    }
    route.push(match settings.output_mode {
        molvi_core::OutputMode::Paste => "вставка",
        molvi_core::OutputMode::ClipboardOnly => "буфер",
    });
    route.join(" → ")
}

#[derive(Debug)]
pub(crate) struct NoSpeech;

impl std::fmt::Display for NoSpeech {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Речь не обнаружена. Проверьте микрофон и повторите диктовку.")
    }
}

impl std::error::Error for NoSpeech {}

/// Error context attached only after STT succeeds. The application can save the
/// recognition without treating failed processing as a successful dictation.
#[derive(Debug)]
pub struct RecognizedText {
    pub raw: String,
    pub stt_provider: String,
}

impl std::fmt::Display for RecognizedText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Речь распознана, но последующая обработка не завершена")
    }
}

/// Only optional transforms can fall back to raw dictation. Other failures
/// (e.g. intentional deletion by a voice command) must never paste raw speech.
#[derive(Debug, Clone, Copy)]
pub enum ProcessingFailure {
    Translation,
    Editing,
}

impl ProcessingFailure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Translation => "Перевод недоступен",
            Self::Editing => "Редактирование недоступно",
        }
    }

    fn annotate(stage: Stage, error: anyhow::Error) -> anyhow::Error {
        match stage {
            Stage::Polish => error.context(Self::Editing),
            Stage::Translate => error.context(Self::Translation),
            Stage::Rules => error,
        }
    }
}

impl std::fmt::Display for ProcessingFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug)]
pub struct Transcript {
    pub polished: bool,
    pub fallback: Option<ProcessingFailure>,
    pub windows_command: Option<crate::windows_commands::Launch>,
    pub stt_provider: String,
    pub llm_provider: String,
    pub raw: String,
    pub text: String,
}

pub fn credential(env: &str, name: &str) -> Option<String> {
    std::env::var(env)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| {
            keyring::Entry::new("molviflow", name)
                .ok()?
                .get_password()
                .ok()
                .filter(|k| !k.trim().is_empty())
        })
}

fn endpoint_key(endpoint: &molvi_core::provider::Endpoint, purpose: &str) -> Result<String> {
    let key = keyring::Entry::new("molviflow", &endpoint.credential_name(purpose))
        .ok()
        .and_then(|entry| entry.get_password().ok())
        .unwrap_or_default();
    anyhow::ensure!(
        endpoint.local || !key.trim().is_empty(),
        "Нет ключа выбранного {purpose} endpoint. Сохраните его в настройках."
    );
    Ok(key)
}

pub fn polish_client(settings: &Settings) -> Result<LlmClient> {
    if settings.local_llm_enabled {
        return LlmClient::gguf(&settings.local_llm_path);
    }
    if !settings.llm_url.trim().is_empty() {
        let endpoint = molvi_core::provider::Endpoint::parse(&settings.llm_url)?;
        let key = endpoint_key(&endpoint, "llm")?;
        let mut network = chat_network(settings);
        if endpoint.local {
            network.proxy = molvi_core::ProxyMode::Direct;
        }
        return Ok(
            LlmClient::new(endpoint.url, key, settings.llm_model.clone()).with_net_config(network),
        );
    }
    if let Some(key) = credential("ROUTERAI_API_KEY", "routerai_api_key") {
        return Ok(LlmClient::router_ai(key).with_net_config(chat_network(settings)));
    }
    if let Some(key) = credential("GROQ_API_KEY", "groq_api_key") {
        return Ok(LlmClient::new(
            "https://api.groq.com/openai/v1".into(),
            key,
            "llama-3.3-70b-versatile".into(),
        )
        .with_net_config(chat_network(settings)));
    }
    Err(anyhow!(
        "Не задан ключ RouterAI или Groq. Откройте настройки провайдера."
    ))
}

pub async fn probe_custom(settings: &Settings, stt: bool, entered_key: String) -> Result<()> {
    let endpoint = molvi_core::provider::Endpoint::parse(if stt {
        &settings.stt_url
    } else {
        &settings.llm_url
    })?;
    let key = if entered_key.trim().is_empty() {
        endpoint_key(&endpoint, if stt { "stt" } else { "llm" })?
    } else {
        entered_key
    };
    let mut network = molvi_core::NetConfig::key_check();
    if endpoint.local || !settings.use_system_proxy {
        network.proxy = molvi_core::ProxyMode::Direct;
    }
    if stt {
        let wav = encode_wav(&vec![0.0; TARGET_SAMPLE_RATE as usize], TARGET_SAMPLE_RATE);
        GroqWhisperClient::new(key)
            .with_endpoint(&endpoint.url)?
            .with_model(settings.stt_model.clone())
            .with_net_config(network)
            .transcribe(wav, None, None)
            .await?;
    } else {
        LlmClient::new(endpoint.url, key, settings.llm_model.clone())
            .with_net_config(network)
            .complete_custom_prompt("Reply OK", "Connection test", 0.0, 8)
            .await?;
    }
    Ok(())
}

pub fn translation_instruction(settings: &Settings) -> String {
    format!("Переведи текст с языка {} на язык {}. auto означает определить язык исходного текста. Сохрани смысл, код и разметку. Верни только перевод.", settings.translation_source, settings.translation_target)
}

pub fn translation_client(settings: &Settings) -> Result<LlmClient> {
    translation_client_with_key(settings, None)
}

pub fn translation_client_with_key(
    settings: &Settings,
    entered_key: Option<String>,
) -> Result<LlmClient> {
    if settings.translation_backend == TranslationBackend::Gguf {
        return LlmClient::gguf(&settings.translation_gguf_path);
    }
    let url = settings.translation_url.trim().trim_end_matches('/');
    if settings.translation_provider.eq_ignore_ascii_case("Custom")
        && settings.translation_backend == TranslationBackend::Cloud
    {
        let endpoint = molvi_core::provider::Endpoint::parse(url)?;
        let key = match entered_key.filter(|key| !key.trim().is_empty()) {
            Some(key) => key,
            None => endpoint_key(&endpoint, "translation")?,
        };
        let mut network = chat_network(settings);
        if endpoint.local {
            network.proxy = molvi_core::ProxyMode::Direct;
        }
        return Ok(
            LlmClient::new(endpoint.url, key, settings.translate_model.clone())
                .with_net_config(network),
        );
    }
    let key = if settings.translation_backend.is_local() {
        // A local selection must not turn a cloud URL left over in settings into a disclosure.
        if !is_loopback_url(url) {
            return Err(anyhow!(
                "Для локального перевода укажите HTTP-адрес 127.0.0.1, localhost или [::1]."
            ));
        }
        let endpoint = molvi_core::provider::Endpoint::parse(url)?;
        anyhow::ensure!(endpoint.local, "Требуется локальный сервер");
        match entered_key.filter(|key| !key.trim().is_empty()) {
            Some(key) => key,
            None => endpoint_key(&endpoint, "translation-local")?,
        }
    } else {
        // Credentials are scoped to an explicit provider, never borrowed from another service.
        if !provider_owns_url(&settings.translation_provider, url) {
            return Err(anyhow!("Адрес не соответствует выбранному провайдеру. Проверьте провайдера и URL; ключ не отправлен."));
        }
        entered_key
            .or_else(
                || match settings.translation_provider.to_ascii_lowercase().as_str() {
                    "routerai" => credential("ROUTERAI_API_KEY", "routerai_api_key"),
                    "groq" => credential("GROQ_API_KEY", "groq_api_key"),
                    "openrouter" => credential("OPENROUTER_API_KEY", "openrouter_api_key"),
                    _ => None,
                },
            )
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "Не задан ключ выбранного провайдера перевода: {}",
                    settings.translation_provider
                )
            })?
    };
    let mut network = molvi_core::NetConfig::chat();
    // A local server can load the model on the first request after idle.
    // Avoid sending a duplicate translation during that cold start.
    if settings.translation_backend.is_local() {
        network.timeout = std::time::Duration::from_secs(60);
    }
    if settings.translation_backend.is_local() || !settings.use_system_proxy {
        network.proxy = molvi_core::ProxyMode::Direct;
    }
    Ok(LlmClient::new(url.into(), key, settings.translate_model.clone()).with_net_config(network))
}

fn provider_owns_url(provider: &str, url: &str) -> bool {
    let host = match provider.to_ascii_lowercase().as_str() {
        "routerai" => "routerai.ru",
        "groq" => "api.groq.com",
        "openrouter" => "openrouter.ai",
        _ => return false,
    };
    url.strip_prefix("https://")
        .is_some_and(|rest| rest.split('/').next() == Some(host))
}

fn is_loopback_url(url: &str) -> bool {
    // Parse authority conservatively: no userinfo, suffix hosts, paths masquerading as hosts.
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
        authority == *host
            || authority
                .strip_prefix(host)
                .and_then(|s| s.strip_prefix(':'))
                .is_some_and(|port| port.parse::<u16>().is_ok_and(|p| p != 0))
    })
}

pub async fn process<'a>(
    ticket: &SessionTicket,
    samples: Vec<f32>,
    mode: &str,
    guidance: &str,
    local: Arc<Option<LocalEngine>>,
    dictionary: impl Into<Vocabulary<'a>>,
    context: molvi_core::context::WindowContext,
) -> Result<Transcript> {
    process_with_context(ticket, samples, mode, guidance, local, dictionary, |_| {
        std::future::ready(context)
    })
    .await
}

pub(crate) async fn process_with_context<
    'a,
    F: std::future::Future<Output = molvi_core::context::WindowContext>,
>(
    ticket: &SessionTicket,
    samples: Vec<f32>,
    mode: &str,
    guidance: &str,
    local: Arc<Option<LocalEngine>>,
    dictionary: impl Into<Vocabulary<'a>>,
    context: impl FnOnce(bool) -> F,
) -> Result<Transcript> {
    tokio::select! {
        biased;
        _ = ticket.cancelled() => Err(anyhow!("Операция отменена")),
        result = process_inner(ticket, samples, mode, guidance, local, dictionary.into(), context) => result,
    }
}

async fn process_inner<F: std::future::Future<Output = molvi_core::context::WindowContext>>(
    ticket: &SessionTicket,
    samples: Vec<f32>,
    mode: &str,
    guidance: &str,
    local: Arc<Option<LocalEngine>>,
    dictionary: Vocabulary<'_>,
    context: impl FnOnce(bool) -> F,
) -> Result<Transcript> {
    if !molvi_core::audio::has_audio_signal(&samples) {
        return Err(NoSpeech.into());
    }
    let settings = &ticket.settings;
    let mut stages = plan(settings, ticket.scenario.as_ref(), mode)?;
    anyhow::ensure!(
        !ticket.scenario.as_ref().is_some_and(|s| s.local_only) || settings.use_local_engine,
        "Локальный сценарий требует локального распознавания"
    );
    let custom = if settings.stt_url.trim().is_empty() || settings.use_local_engine {
        None
    } else {
        Some(molvi_core::provider::Endpoint::parse(&settings.stt_url)?)
    };
    let groq = if settings.use_local_engine {
        None
    } else if let Some(endpoint) = &custom {
        Some(endpoint_key(endpoint, "stt")?)
    } else {
        credential("GROQ_API_KEY", "groq_api_key")
    };
    let selected_local = local
        .as_ref()
        .as_ref()
        .map(|e| e.for_model(settings.local_asr_model));
    let installed = selected_local.as_ref().is_some_and(|e| e.is_installed());
    let choice = match settings.resolve_stt_engine(installed, groq.is_some()) {
        EngineResolution::Ready(choice) => choice,
        EngineResolution::LocalModelMissing => {
            return Err(anyhow!(
                "Модель {} не установлена. Откройте Настройки → Распознавание.",
                settings.local_asr_model.label()
            ))
        }
        EngineResolution::CloudKeyMissing => {
            return Err(anyhow!(
                "Нет ключа Groq и локальной модели GigaAM. Откройте Настройки → Распознавание."
            ))
        }
    };
    let raw = match choice {
        EngineChoice::Local => {
            let mut prefs = (**settings).clone();
            if prefs.ctc_beam && prefs.fix_terms_by_rules && stages.contains(&Stage::Rules) {
                let scoped = dictionary.resolve(choice, settings)?;
                prefs.vocabulary_text = format!("{scoped}\n{}", prefs.vocabulary_text);
            } else {
                prefs.vocabulary_text.clear();
            }
            transcribe_timed(selected_local, samples, &prefs, Some(ticket)).await?
        }
        EngineChoice::Cloud => {
            if !settings.live_preview {
                let unused_local = local.clone();
                tokio::task::spawn_blocking(move || {
                    if let Some(engine) = unused_local.as_ref() {
                        engine.unload();
                    }
                })
                .await?;
            }
            let wav = encode_wav(&samples, TARGET_SAMPLE_RATE);
            let mut client =
                GroqWhisperClient::new(groq.ok_or_else(|| anyhow!("Не задан ключ STT"))?)
                    .with_model(settings.stt_model.clone())
                    .with_net_config(stt_network(settings));
            if let Some(endpoint) = &custom {
                client = client.with_endpoint(&endpoint.url)?;
                if endpoint.local {
                    let mut net = stt_network(settings);
                    net.proxy = molvi_core::ProxyMode::Direct;
                    client = client.with_net_config(net);
                }
            }
            let lang = (settings.stt_lang != "auto").then_some(settings.stt_lang.as_str());
            client.transcribe(wav, lang, None).await?
        }
    };
    if raw.trim().is_empty() {
        return Err(NoSpeech.into());
    }
    if let Some(command) = crate::windows_commands::recognize(
        settings.windows_commands_enabled,
        mode,
        stages.contains(&Stage::Translate),
        &raw,
    ) {
        anyhow::ensure!(
            ticket.transition(SessionState::Processing),
            "Операция отменена"
        );
        return Ok(Transcript {
            polished: false,
            fallback: None,
            windows_command: Some(command),
            raw: String::new(),
            text: String::new(),
            stt_provider: String::new(),
            llm_provider: String::new(),
        });
    }
    let retained = RecognizedText {
        raw: raw.clone(),
        stt_provider: match choice {
            EngineChoice::Local => settings.local_asr_model.label().into(),
            EngineChoice::Cloud if custom.is_some() => "Custom STT".into(),
            EngineChoice::Cloud => "Groq".into(),
        },
    };
    retain_recognition(retained, async {
        if !ticket.transition(SessionState::Processing) {
            return Err(anyhow!("Сессия устарела"));
        }
        let mut effective = (**settings).clone();
        if stages.contains(&Stage::Polish)
            && ticket.scenario.is_none()
            && !matches!(mode, "POLISH" | "BOTH" | "POLISH_ONLY")
            && !settings.local_llm_enabled
            && settings.llm_url.trim().is_empty()
            && polish_client(settings).is_err()
        {
            stages.retain(|stage| *stage != Stage::Polish);
            tracing::warn!("Optional legacy polish is unavailable; keeping local text rules");
        }
        // The helper has been collecting since capture started. Only wait
        // after STT, once we know which transformations actually need it.
        let context =
            context(mode == "AI" || stages.iter().any(|stage| *stage != Stage::Rules)).await;
        let dictionary = if (stages.contains(&Stage::Rules) && settings.fix_terms_by_rules)
            || (stages.contains(&Stage::Polish) && settings.pass_vocab_to_llm)
        {
            dictionary.resolve(choice, settings)?
        } else {
            String::new()
        };
        if !dictionary.is_empty() {
            effective.vocabulary_text = format!("{dictionary}\n{}", effective.vocabulary_text);
        }
        let mut text = commands::apply(&raw, &mut effective, &stages, mode);
        anyhow::ensure!(
            !text.trim().is_empty(),
            "После голосовых команд не осталось текста"
        );
        let settings = &Arc::new(effective);
        let mut modules = molvi_core::modules::ModuleRegistry::default();
        for &stage in &stages {
            modules.register(ProcessingModule {
                stage,
                settings: settings.clone(),
                guidance: format!(
                    "{}{}",
                    guidance,
                    context.render(
                        settings,
                        match stage {
                            Stage::Polish => !local_polish(settings),
                            Stage::Translate => !settings.translation_backend.is_local(),
                            Stage::Rules => false,
                        }
                    )
                ),
                client: None,
            })?;
        }
        let ids: Vec<_> = stages.iter().map(|stage| stage_id(*stage)).collect();
        modules.enable(&ids)?;
        let mut providers = Vec::new();
        if stages.contains(&Stage::Polish) || mode == "AI" {
            providers.push(if settings.local_llm_enabled {
                "Molvi GGUF".into()
            } else if !settings.llm_url.is_empty() {
                "Custom LLM".to_string()
            } else if credential("ROUTERAI_API_KEY", "routerai_api_key").is_some() {
                "RouterAI".into()
            } else {
                "Groq".into()
            });
        }
        if stages.contains(&Stage::Translate) {
            providers.push(
                if settings.translation_backend == TranslationBackend::Gguf {
                    "Molvi GGUF".into()
                } else if settings.translation_backend.is_local() {
                    "Local translation".into()
                } else {
                    settings.translation_provider.clone()
                },
            );
        }
        let polished = stages.contains(&Stage::Polish);
        for stage in stages {
            let state = match stage {
                Stage::Rules => None,
                Stage::Polish => Some(SessionState::Polishing),
                Stage::Translate => Some(SessionState::Translating),
            };
            if state.is_some_and(|state| !ticket.transition(state)) {
                return Err(anyhow!("Сессия устарела"));
            }
            text = modules
                .transform(stage_id(stage), &text)
                .await
                .map_err(|error| ProcessingFailure::annotate(stage, error))?;
            if text.trim().is_empty() {
                return Err(ProcessingFailure::annotate(
                    stage,
                    anyhow!("После обработки не осталось текста для вставки"),
                ));
            }
        }
        if mode == "AI" {
            if !ticket.transition(SessionState::Polishing) {
                return Err(anyhow!("Сессия устарела"));
            }
            let cloud = !local_polish(settings);
            text = polish_client(settings)?
                .ask_ai(
                    &text,
                    &format!("{}{}", guidance, context.render(settings, cloud)),
                )
                .await?;
        }
        anyhow::ensure!(!text.trim().is_empty(), "Нет текста для вставки");
        Ok(Transcript {
            polished,
            fallback: None,
            windows_command: None,
            raw,
            text,
            stt_provider: match choice {
                EngineChoice::Local => settings.local_asr_model.label().into(),
                EngineChoice::Cloud => {
                    if custom.is_some() {
                        "Custom STT".into()
                    } else {
                        "Groq".into()
                    }
                }
            },
            llm_provider: providers.join(", "),
        })
    })
    .await
}

async fn retain_recognition(
    retained: RecognizedText,
    processing: impl std::future::Future<Output = Result<Transcript>>,
) -> Result<Transcript> {
    match processing.await {
        Ok(result) => Ok(result),
        Err(error) => {
            let Some(&failure) = error.downcast_ref::<ProcessingFailure>() else {
                return Err(error.context(retained));
            };
            // Skip all remaining stages. Never retry STT or send the text to a
            // different provider. The caller still checks the session before output.
            Ok(Transcript {
                polished: false,
                fallback: Some(failure),
                windows_command: None,
                stt_provider: retained.stt_provider,
                llm_provider: String::new(),
                text: retained.raw.clone(),
                raw: retained.raw,
            })
        }
    }
}

static INFERENCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(crate) async fn local_transcribe(
    local: Option<LocalEngine>,
    samples: Vec<f32>,
    settings: &Settings,
) -> Result<String> {
    transcribe_timed(local, samples, settings, None).await
}

async fn transcribe_timed(
    local: Option<LocalEngine>,
    samples: Vec<f32>,
    settings: &Settings,
    ticket: Option<&SessionTicket>,
) -> Result<String> {
    let ctc = settings.ctc_beam
        && matches!(
            settings.local_asr_model,
            molvi_core::LocalAsrModel::GigaAmV4 | molvi_core::LocalAsrModel::V4Fp32
        );
    let lm = (ctc && settings.kenlm_enabled).then(|| settings.kenlm_path.clone());
    let denoise = settings.rnnoise_enabled;
    let terms = ctc.then(|| {
        if settings.fix_terms_by_rules {
            settings.vocabulary_text.clone()
        } else {
            String::new()
        }
    });
    let waiting = std::time::Instant::now();
    let permit = INFERENCE.acquire().await?;
    if let Some(ticket) = ticket {
        ticket.model_acquired(waiting.elapsed());
    }
    let device = settings.local_device;
    let language = settings.local_asr_language.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        local
            .ok_or_else(|| anyhow!("Локальный движок недоступен"))?
            .transcribe_options(
                &samples,
                device,
                &language,
                molvi_core::FinalOptions {
                    terms: terms.as_deref(),
                    kenlm: lm.as_deref(),
                    denoise,
                },
            )
    })
    .await?
}

fn stage_id(stage: Stage) -> &'static str {
    match stage {
        Stage::Rules => "text.rules",
        Stage::Polish => "text.polish",
        Stage::Translate => "text.translate",
    }
}
struct ProcessingModule {
    stage: Stage,
    settings: Arc<Settings>,
    guidance: String,
    client: Option<LlmClient>,
}
impl molvi_core::modules::TextModule for ProcessingModule {
    fn descriptor(&self) -> molvi_core::modules::ModuleDescriptor {
        let (name, description) = match self.stage {
            Stage::Rules => ("Правила текста", "Локальные исправления, словарь и кавычки"),
            Stage::Polish => ("Полировка ИИ", "Обработка текста выбранным LLM"),
            Stage::Translate => ("Перевод", "Локальный или облачный перевод текста"),
        };
        molvi_core::modules::ModuleDescriptor {
            id: stage_id(self.stage),
            name,
            description,
            category: "text",
            dependencies: &[],
        }
    }
    fn start(&mut self) -> Result<()> {
        self.client = match self.stage {
            Stage::Rules => None,
            Stage::Polish => Some(
                polish_client(&self.settings)
                    .map_err(|e| ProcessingFailure::annotate(self.stage, e))?,
            ),
            Stage::Translate => Some(
                translation_client(&self.settings)
                    .map_err(|e| ProcessingFailure::annotate(self.stage, e))?,
            ),
        };
        Ok(())
    }
    fn stop(&mut self) {
        self.client.take();
    }
    fn transform<'a>(
        &'a self,
        input: &'a str,
    ) -> molvi_core::pipeline::BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let result = match self.stage {
                Stage::Rules => Ok(apply_text_rules(
                    input,
                    &self.settings,
                    &self.settings.vocabulary_text,
                )),
                Stage::Polish => {
                    let prompt = format!("{}\n{}", self.settings.ai_prompt, self.guidance);
                    self.client
                        .as_ref()
                        .ok_or_else(|| anyhow!("Модуль не запущен"))?
                        .polish_text_with_vocabulary(
                            input,
                            &prompt,
                            self.settings
                                .pass_vocab_to_llm
                                .then_some(self.settings.vocabulary_text.as_str()),
                        )
                        .await
                }
                Stage::Translate => {
                    self.client
                        .as_ref()
                        .ok_or_else(|| anyhow!("Модуль не запущен"))?
                        .edit_selection(
                            input,
                            &format!(
                                "{}\n{}",
                                translation_instruction(&self.settings),
                                self.guidance
                            ),
                        )
                        .await
                }
            }?;
            Ok(
                if self.settings.protect_code
                    && !molvi_core::code_protection::preserved(input, &result)
                {
                    input.to_string()
                } else {
                    result
                },
            )
        })
    }
}

pub fn translation_credential_name(provider: &str) -> &'static str {
    match provider.to_ascii_lowercase().as_str() {
        "routerai" => "routerai_api_key",
        "groq" => "groq_api_key",
        _ => "openrouter_api_key",
    }
}

pub fn chat_network(settings: &Settings) -> molvi_core::NetConfig {
    let mut config = molvi_core::NetConfig::chat();
    if !settings.use_system_proxy {
        config.proxy = molvi_core::ProxyMode::Direct;
    }
    config
}
fn stt_network(settings: &Settings) -> molvi_core::NetConfig {
    let mut config = molvi_core::NetConfig::stt();
    if !settings.use_system_proxy {
        config.proxy = molvi_core::ProxyMode::Direct;
    }
    config
}

pub(crate) fn warm_preview(local: &Option<LocalEngine>, settings: &Settings) {
    let Some(engine) = local.as_ref() else { return };
    let Ok(permit) = INFERENCE.try_acquire() else {
        return;
    };
    let engine = engine.for_model(settings.local_asr_model);
    let device = settings.local_device;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if let Err(error) = engine.ensure_loaded_on(device) {
            tracing::debug!("Could not warm the local preview: {error}");
        }
    });
}

/// Drafts never queue behind final recognition or change session state.
pub async fn preview_transcribe(
    local: Arc<Option<LocalEngine>>,
    samples: Vec<f32>,
    settings: &Settings,
) -> Result<Option<String>> {
    let Ok(permit) = INFERENCE.try_acquire() else {
        return Ok(None);
    };
    let model = settings.local_asr_model;
    let device = settings.local_device;
    let language = settings.local_asr_language.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        local
            .as_ref()
            .as_ref()
            .ok_or_else(|| anyhow!("Локальная модель недоступна"))?
            .for_model(model)
            .transcribe_samples_with_language(&samples, device, &language)
            .map(Some)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_distinguishes_online_audio_from_online_text() {
        let mut settings = Settings {
            use_local_engine: true,
            stt_url: "https://cloud.example/v1".into(),
            llm_url: "https://cloud.example/v1".into(),
            ..Default::default()
        };
        assert_eq!(
            home_location(&settings, None, "RAW").unwrap(),
            "Диктовка на ПК"
        );
        assert_eq!(
            home_location(&settings, None, "POLISH_ONLY").unwrap(),
            "Текст обрабатывается онлайн"
        );
        settings.use_local_engine = false;
        assert_eq!(
            home_location(&settings, None, "RAW").unwrap(),
            "Онлайн-распознавание"
        );
        settings.stt_url = "http://127.0.0.1:8080/v1".into();
        assert_eq!(
            home_location(&settings, None, "RAW").unwrap(),
            "Диктовка на ПК"
        );
    }

    #[test]
    fn embedded_engine_takes_priority_and_never_uses_saved_cloud_url() {
        let local = Scenario::builtins().remove(3);
        let mut settings = Settings {
            llm_url: "https://cloud.example/v1".into(),
            ..Default::default()
        };
        assert!(!local_polish(&settings));
        assert!(plan(&settings, Some(&local), "AI").is_err());
        settings.local_llm_enabled = true;
        for mode in ["AI", "POLISH"] {
            let route = route_label(&settings, Some(&local), mode);
            assert!(route.contains("ИИ локально") && !route.contains("облако"));
        }
        // A missing model must not instantiate the cloud provider.
        assert!(polish_client(&settings).is_err());
        assert!(local_polish(&settings));
    }

    #[test]
    fn raw_and_partial_overrides_exclude_disabled_stages_even_with_a_scenario() {
        let settings = Settings {
            use_local_engine: true,
            translate_enabled: true,
            ai_polish_enabled: true,
            ..Default::default()
        };
        let mut scenario = Scenario::builtins().remove(2);
        scenario.stages.push(Stage::Translate);
        for scene in [None, Some(&scenario)] {
            assert_eq!(plan(&settings, scene, "RAW").unwrap(), vec![Stage::Rules]);
            assert_eq!(
                plan(&settings, scene, "NO_POLISH").unwrap(),
                vec![Stage::Rules, Stage::Translate]
            );
            assert_eq!(
                plan(&settings, scene, "NO_TRANSLATE").unwrap(),
                vec![Stage::Rules, Stage::Polish]
            );
            assert_eq!(
                route_label(&settings, scene, "RAW"),
                format!("{} · локально → вставка", settings.local_asr_model.label())
            );
            let route = route_label(&settings, scene, "NO_POLISH");
            assert!(route.contains("перевод облако") && !route.contains("ИИ"));
        }
        let mut local = Scenario::builtins().remove(3);
        local.stages.push(Stage::Translate);
        for mode in ["AI", "EN", "POLISH", "RU", "BOTH"] {
            assert!(plan(&settings, Some(&local), mode).is_err());
        }
        assert_eq!(
            plan(&settings, Some(&local), "RAW").unwrap(),
            vec![Stage::Rules]
        );
    }

    #[test]
    fn dictionary_follows_engine_resolution_including_local_fallback() {
        let store = molvi_core::HistoryStore::open_in_memory().unwrap();
        store.import_dictionary(r#"[{"id":0,"source":"молви","replacement":"MolviFlow","language":"ru","application":"editor.exe","enabled":true}]"#).unwrap();
        let mut settings = Settings {
            stt_lang: "auto".into(),
            local_asr_language: "ru".into(),
            local_asr_model: molvi_core::LocalAsrModel::MultilingualV2,
            ..Default::default()
        };
        let vocabulary = || Vocabulary::ForApplication(&store, "editor.exe");
        assert!(vocabulary()
            .resolve(EngineChoice::Cloud, &settings)
            .unwrap()
            .is_empty());
        assert!(vocabulary()
            .resolve(EngineChoice::Local, &settings)
            .unwrap()
            .contains("MolviFlow"));
        settings.local_asr_language = "en".into();
        assert!(vocabulary()
            .resolve(EngineChoice::Local, &settings)
            .unwrap()
            .is_empty());
        settings.local_asr_model = molvi_core::LocalAsrModel::GigaAmV3;
        assert!(vocabulary()
            .resolve(EngineChoice::Local, &settings)
            .unwrap()
            .contains("MolviFlow"));
        settings.fix_terms_by_rules = false;
        assert!(vocabulary()
            .resolve(EngineChoice::Local, &settings)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn optional_module_failure_returns_raw_for_normal_output_only() {
        let raw = "Ровно так, как было сказано";
        for stage in [Stage::Translate, Stage::Polish, Stage::Rules] {
            let failure = ProcessingFailure::annotate(stage, anyhow!("offline"));
            let result = retain_recognition(
                RecognizedText {
                    raw: raw.into(),
                    stt_provider: "GigaAM".into(),
                },
                async { Err(failure) },
            )
            .await;
            if stage == Stage::Rules {
                assert!(result.unwrap_err().is::<RecognizedText>());
            } else {
                let t = result.unwrap();
                assert!(t.fallback.is_some());
                assert_eq!(t.raw, raw);
                assert_eq!(t.text, raw);
                assert!(t.windows_command.is_none());
            }
        }
    }

    #[tokio::test]
    async fn processing_failure_retains_exact_recognition_without_calling_stt_again() {
        let raw = "ну как бы \"тест\" эээ опен аи";
        let result = retain_recognition(
            RecognizedText {
                raw: raw.into(),
                stt_provider: "GigaAM".into(),
            },
            async { Err(anyhow!("Synthetic LLM failure")) },
        )
        .await;
        let error = result.unwrap_err();
        let retained = error.downcast_ref::<RecognizedText>().unwrap();
        assert_eq!(retained.raw, raw);
        assert_eq!(retained.stt_provider, "GigaAM");
        assert_eq!(error.root_cause().to_string(), "Synthetic LLM failure");
        assert!(
            !error.to_string().contains(raw),
            "Error logs must not expose recognized speech"
        );
    }

    #[tokio::test]
    async fn preview_skips_busy_inference_instead_of_queueing() {
        let permit = INFERENCE.acquire().await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            preview_transcribe(Arc::new(None), vec![0.0; 16000], &Settings::default()),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.is_none());
        drop(permit);
        assert!(
            preview_transcribe(Arc::new(None), vec![], &Settings::default())
                .await
                .is_err()
        );
    }

    #[test]
    fn provider_credentials_never_follow_a_custom_or_mismatched_url() {
        assert!(provider_owns_url("RouterAI", "https://routerai.ru/api/v1"));
        assert!(provider_owns_url("Groq", "https://api.groq.com/openai/v1"));
        for url in [
            "https://api.groq.com/openai/v1",
            "http://routerai.ru/api/v1",
            "https://routerai.ru.evil/api/v1",
            "https://routerai.ru@evil/api/v1",
            "https://routerai.ru\\@evil/api/v1",
        ] {
            assert!(!provider_owns_url("RouterAI", url));
        }
    }
    #[test]
    fn local_translation_does_not_accept_external_or_disguised_hosts() {
        for url in [
            "http://localhost:8080/v1",
            "http://127.0.0.1/v1",
            "http://[::1]:8080/v1",
        ] {
            assert!(is_loopback_url(url));
        }
        for url in [
            "https://openrouter.ai/api/v1",
            "http://localhost.evil/v1",
            "http://localhost@evil/v1",
            "http://localhost:80@evil/v1",
            "file://localhost",
            "http://localhost:0",
        ] {
            assert!(!is_loopback_url(url));
        }
        let settings = Settings {
            translation_backend: TranslationBackend::Local,
            ..Settings::default()
        };
        assert!(translation_client(&settings).is_err());
    }

    #[test]
    fn missing_gguf_does_not_use_valid_cloud_configuration() {
        let s = Settings {
            translation_backend: TranslationBackend::Gguf,
            translate_enabled: true,
            ai_polish_enabled: false,
            ..Settings::default()
        };
        assert!(translation_client_with_key(&s, Some("test".into())).is_err());
        assert!(route_label(&s, None, "RU").contains("перевод локально"));
    }
}
