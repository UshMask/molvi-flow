//! Shared settings and connection tests for translation and editing.
use crate::{coordinator, SettingsWindow};
use anyhow::{ensure, Result};
use molvi_core::{
    provider::Endpoint,
    settings::{translation_direction, TRANSLATION_LANGUAGES},
    Settings, TranslationBackend,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::sync::{Arc, Mutex};

fn provider(url: &str) -> &'static str {
    match url.trim().trim_end_matches('/') {
        "" => "Auto",
        "https://api.groq.com/openai/v1" => "Groq",
        "https://routerai.ru/api/v1" => "RouterAI",
        "https://openrouter.ai/api/v1" => "OpenRouter",
        _ => "Custom",
    }
}

fn languages(code: &str, source: bool) -> (ModelRc<SharedString>, i32) {
    let options = &TRANSLATION_LANGUAGES[usize::from(!source)..];
    let index = options
        .iter()
        .position(|(id, _, _)| *id == code)
        .unwrap_or(options.len());
    let names = options
        .iter()
        .map(|(_, label, _)| SharedString::from(*label))
        .chain(std::iter::once("Другой язык…".into()))
        .collect::<Vec<_>>();
    (ModelRc::new(VecModel::from(names)), index as i32)
}

pub fn load(ui: &SettingsWindow, s: &Settings) {
    let (sources, from) = languages(&s.translation_source, true);
    let (targets, to) = languages(&s.translation_target, false);
    ui.set_translation_sources(sources);
    ui.set_translation_targets(targets);
    ui.set_translation_source_index(from);
    ui.set_translation_target_index(to);
    ui.set_translation_backend(s.translation_backend.index() as i32);
    ui.set_translation_gguf_path(s.translation_gguf_path.clone().into());
    ui.set_local_llm_path(s.local_llm_path.clone().into());
    ui.set_custom_llm_key("".into());
    ui.set_edit_server_key("".into());
    ui.set_translation_server_key("".into());
    let local = Endpoint::parse(&s.llm_url).is_ok_and(|e| e.local);
    ui.set_edit_backend(if s.local_llm_enabled {
        2
    } else {
        i32::from(local)
    });
    if local {
        ui.set_edit_server_url(s.llm_url.clone().into());
        ui.set_edit_server_model(s.llm_model.clone().into());
        ui.set_llm_url("".into());
        ui.set_edit_provider("Auto".into());
    } else {
        ui.set_llm_url(s.llm_url.clone().into());
        ui.set_llm_model(s.llm_model.clone().into());
        ui.set_edit_provider(provider(&s.llm_url).into());
    }
    if s.translation_backend == TranslationBackend::Local
        || (s.translation_backend == TranslationBackend::Gguf
            && Endpoint::parse(&s.translation_url).is_ok_and(|e| e.local))
    {
        ui.set_translation_server_url(s.translation_url.clone().into());
        ui.set_translation_server_model(s.translate_model.clone().into());
        // A loopback address must never become the destination of a cloud credential.
        let defaults = Settings::default();
        ui.set_translation_provider(defaults.translation_provider.into());
        ui.set_translation_url(defaults.translation_url.into());
        ui.set_translate_model(defaults.translate_model.into());
        ui.set_router_key("".into());
    } else {
        ui.set_translation_provider(s.translation_provider.clone().into());
        ui.set_translation_url(s.translation_url.clone().into());
        ui.set_translate_model(s.translate_model.clone().into());
    }
}

fn server(url: &str, model: &str) -> Result<String> {
    let endpoint = Endpoint::parse(url)?;
    ensure!(
        endpoint.local,
        "Локальный сервер должен работать на localhost, 127.0.0.1 или [::1]"
    );
    ensure!(!model.trim().is_empty(), "Укажите название модели сервера");
    Ok(endpoint.url)
}

pub fn translation_key(ui: &SettingsWindow) -> SharedString {
    match ui.get_translation_backend() {
        1 => ui.get_translation_server_key(),
        2 => SharedString::default(),
        _ if ui.get_translation_provider() == "Groq" => ui.get_groq_key(),
        _ => ui.get_router_key(),
    }
}

pub fn read_translation(ui: &SettingsWindow, s: &mut Settings) -> Result<()> {
    s.translation_backend = TranslationBackend::from_index(ui.get_translation_backend().into());
    s.translation_gguf_path = ui.get_translation_gguf_path().trim().into();
    (s.translation_source, s.translation_target) =
        translation_direction(&ui.get_translation_source(), &ui.get_translation_target())?;
    match s.translation_backend {
        TranslationBackend::Gguf => {
            molvi_core::local_llm::model_path(&s.translation_gguf_path)?;
        }
        TranslationBackend::Local => {
            s.translate_model = ui.get_translation_server_model().trim().into();
            s.translation_url = server(&ui.get_translation_server_url(), &s.translate_model)?;
            s.translation_provider = "Custom".into();
        }
        TranslationBackend::Cloud => {
            s.translation_url = ui.get_translation_url().trim().into();
            s.translation_provider = ui.get_translation_provider().to_string();
            s.translate_model = ui.get_translate_model().trim().into();
            ensure!(!s.translate_model.is_empty(), "Укажите модель перевода");
            Endpoint::parse(&s.translation_url)?;
        }
    }
    Ok(())
}

pub fn read_editing(ui: &SettingsWindow, s: &mut Settings) -> Result<SharedString> {
    s.local_llm_enabled = ui.get_edit_backend() == 2;
    s.local_llm_path = ui.get_local_llm_path().trim().into();
    match ui.get_edit_backend() {
        2 => {
            molvi_core::local_llm::model_path(&s.local_llm_path)?;
            Ok(SharedString::default())
        }
        1 => {
            s.llm_model = ui.get_edit_server_model().trim().into();
            s.llm_url = server(&ui.get_edit_server_url(), &s.llm_model)?;
            Ok(ui.get_edit_server_key())
        }
        _ if ui.get_edit_provider() == "Auto" => {
            s.llm_url.clear();
            Ok(SharedString::default())
        }
        _ => {
            s.llm_url = Endpoint::parse(&ui.get_llm_url())?.url;
            s.llm_model = ui.get_llm_model().trim().into();
            ensure!(!s.llm_model.is_empty(), "Укажите модель редактирования");
            Ok(ui.get_custom_llm_key())
        }
    }
}

pub fn connect(ui: &SettingsWindow, state: Arc<Mutex<Settings>>) {
    let weak = ui.as_weak();
    ui.on_choose_gguf(move |translation| {
        let Some(ui) = weak.upgrade() else { return };
        match crate::model_controls::choose_gguf() {
            Ok(Some(path)) => {
                let value = path.to_string_lossy().as_ref().into();
                if translation {
                    ui.set_translation_gguf_path(value);
                } else {
                    ui.set_local_llm_path(value);
                }
            }
            Ok(None) => {}
            Err(e) => ui.set_settings_status(e.to_string().into()),
        }
    });
    let weak = ui.as_weak();
    ui.on_check_local_llm(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_local_llm_busy() {
            return;
        }
        let mut s = state.lock().unwrap().clone();
        let key = match read_editing(&ui, &mut s) {
            Ok(key) => key.to_string(),
            Err(e) => {
                ui.set_local_llm_status(e.to_string().into());
                return;
            }
        };
        s.use_system_proxy = ui.get_use_system_proxy();
        let weak = ui.as_weak();
        ui.set_local_llm_busy(true);
        ui.set_local_llm_status("Проверяем на коротком примере…".into());
        tokio::spawn(async move {
            let result: Result<String> =
                async {
                    if !s.local_llm_enabled && !s.llm_url.is_empty() {
                        coordinator::probe_custom(&s, false, key.clone()).await?;
                        return Ok("Сервер ответил на тестовый запрос".into());
                    }
                    let reply = coordinator::polish_client(&s)?.complete_custom_prompt(
                    "Исправь пунктуацию и орфографию. Верни только исправленное предложение.",
                    "привет как дела", 0.0, 160).await?;
                    Ok(format!(
                        "Ответ модели — {}",
                        reply.chars().take(100).collect::<String>()
                    ))
                }
                .await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_local_llm_busy(false);
                    let mut current = s.clone();
                    if read_editing(&ui, &mut current).is_ok_and(|k| k.as_str() == key)
                        && current == s
                    {
                        ui.set_local_llm_status(result.unwrap_or_else(|e| e.to_string()).into());
                    } else {
                        ui.set_local_llm_status("".into());
                    }
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translation_choices_roundtrip_and_have_an_explicit_custom_option() {
        use slint::Model;
        for &(code, _, _) in TRANSLATION_LANGUAGES {
            let (sources, index) = languages(code, true);
            let label = sources.row_data(index as usize).unwrap();
            assert_eq!(translation_direction(&label, "ru").unwrap().0, code);
            if code != "auto" {
                let (targets, index) = languages(code, false);
                let label = targets.row_data(index as usize).unwrap();
                assert_eq!(translation_direction("auto", &label).unwrap().1, code);
            }
        }
        let (targets, index) = languages("pt-BR", false);
        assert_eq!(index as usize, targets.row_count() - 1);
        assert_eq!(languages("auto", false).1, index);
    }

    #[test]
    fn loopback_is_required_before_saving_or_testing_a_local_server() {
        assert!(server("http://127.0.0.1:8080/v1", "m").is_ok());
        assert!(server("https://example.com/v1", "m").is_err());
        assert!(server("", "m").is_err());
        assert!(server("http://localhost:9000/v1", "").is_err());
    }

    // This fixture contains exactly one quantity and one deadline. English
    // translations can use a 12-hour clock, but may not change either value.
    fn keeps_sample_numbers(text: &str, target: &str) -> bool {
        let digits: Vec<_> = text
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .collect();
        let normalized = text.to_ascii_lowercase().replace('.', "");
        let words: Vec<_> = normalized
            .split(|c: char| !c.is_alphanumeric() && c != ':')
            .filter(|s| !s.is_empty())
            .collect();
        if words.contains(&"am") {
            return false;
        }
        match digits.as_slice() {
            ["12", "15", "00"] => words.contains(&"15:00") && !words.contains(&"pm"),
            ["12", "3" | "03", "00"] if target == "en" => {
                words
                    .windows(2)
                    .any(|w| matches!(w, ["3:00" | "03:00", "pm"]))
                    || words.iter().any(|w| matches!(*w, "3:00pm" | "03:00pm"))
            }
            _ => false,
        }
    }

    #[test]
    fn translation_sample_accepts_equivalent_deadlines_only() {
        assert!(keeps_sample_numbers("12 макетов до 15:00.", "ru"));
        assert!(keeps_sample_numbers("12 layouts by 3:00 PM.", "en"));
        assert!(keeps_sample_numbers("12 layouts by 3:00 p.m.", "en"));
        for bad in [
            "112 by 15:00",
            "12 by 3:00 AM",
            "12 by 3:01 PM",
            "12 by 13:00 PM",
            "12 by 3:00",
        ] {
            assert!(!keeps_sample_numbers(bad, "en"));
        }
    }

    #[tokio::test]
    #[ignore = "requires an explicit local translation server and model"]
    async fn local_translation_pair() {
        let model = std::env::var("MOLVI_TEST_LOCAL_MODEL").unwrap();
        let url = server(&std::env::var("MOLVI_TEST_LOCAL_URL").unwrap(), &model).unwrap();
        let mut settings = Settings {
            translation_backend: TranslationBackend::Local,
            translation_provider: "Custom".into(),
            translation_url: url,
            translate_model: model,
            translation_source: "auto".into(),
            ..Default::default()
        };
        let client = coordinator::translation_client(&settings).unwrap();
        for (target, input) in [
            ("en", "Пожалуйста, отправьте 12 макетов до 15:00."),
            ("ru", "Please send 12 designs by 15:00."),
        ] {
            settings.translation_target = target.into();
            let result = client
                .edit_selection(input, &coordinator::translation_instruction(&settings))
                .await
                .unwrap();
            println!("{target} — {result}");
            assert!(keeps_sample_numbers(&result, target));
            let cyrillic = result.chars().any(|c| ('А'..='я').contains(&c));
            assert_eq!(cyrillic, target == "ru");
            assert!(result.chars().filter(|c| c.is_alphabetic()).count() >= 8);
        }
    }
}
