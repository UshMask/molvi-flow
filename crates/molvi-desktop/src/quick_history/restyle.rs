//! One-shot transformations of the displayed final dictation. Never edit the
//! database row, issue a paste or change the style of the next recording.
use super::diff;
use crate::{coordinator, history, styles, IslandWindow, QuickHistoryWindow};
use anyhow::{ensure, Context, Result};
use molvi_core::{clipboard::clipboard_sequence, ClipboardInjector, HistoryStore, Settings};
use slint::{ComponentHandle, Model};
use std::sync::{Arc, Mutex};

fn source(store: &HistoryStore, id: i64, text: &str, settings: &Settings) -> Result<()> {
    let entry = store.history_entry(id)?.context("Запись удалена")?;
    ensure!(
        entry.final_text == text,
        "Запись изменилась. Откройте её заново."
    );
    if !coordinator::local_polish(settings) {
        ensure!(
            !history::private_record(store, settings, &history::record(entry))?,
            "Эту запись можно обработать только локально."
        );
    }
    Ok(())
}

async fn process(store: &HistoryStore, id: i64, text: &str, config: &Settings) -> Result<String> {
    source(store, id, text, config)?;
    let result = coordinator::polish_client(config)?
        .polish_text_with_vocabulary(
            text,
            &config.ai_prompt,
            config
                .pass_vocab_to_llm
                .then_some(config.vocabulary_text.as_str()),
        )
        .await?;
    ensure!(
        !result.trim().is_empty(),
        "Модель вернула пустой результат."
    );
    ensure!(
        !config.protect_code || molvi_core::code_protection::preserved(text, &result),
        "Модель изменила защищённый код. Исходный текст сохранён."
    );
    source(store, id, text, config)?;
    Ok(result)
}

fn deliver(
    p: &QuickHistoryWindow,
    request: i32,
    seq: u32,
    result: Result<(String, diff::Runs)>,
    copy: impl FnOnce(&str) -> Result<()>,
) {
    if request != p.get_request() || !p.get_busy() {
        return;
    }
    p.set_busy(false);
    match result {
        Err(err) => {
            p.set_active_style(-1);
            p.set_problem(err.to_string().chars().take(128).collect::<String>().into());
        }
        Ok((text, runs)) => {
            p.set_result(text.as_str().into());
            diff::show(p, &runs);
            p.set_view(1);
            if clipboard_sequence() != seq {
                p.set_problem("Буфер уже изменился. Скопируйте результат вручную.".into());
            } else if copy(&text).is_err() {
                p.set_problem("Не удалось скопировать. Попробуйте ещё раз.".into());
            } else {
                p.set_status("Результат скопирован".into());
            }
        }
    }
}

pub(super) fn connect(
    p: &QuickHistoryWindow,
    w: &IslandWindow,
    store: Arc<HistoryStore>,
    state: Arc<Mutex<Settings>>,
) {
    let weak = p.as_weak();
    let island = w.as_weak();
    p.on_apply_style(move |slot| {
        let (Some(p), Some(w)) = (weak.upgrade(), island.upgrade()) else {
            return;
        };
        if p.get_busy() || !super::allowed(&w) || !w.get_history_open() {
            return;
        }
        let Some(row) = p.get_records().row_data(p.get_current() as usize) else {
            return;
        };
        let Ok(id) = row.id.parse::<i64>() else {
            return;
        };
        let mut config = state.lock().unwrap().clone();
        let Some(style) = config
            .dictation_styles
            .iter()
            .filter(|s| s.pinned)
            .nth(slot as usize)
        else {
            return;
        };
        if !config.history_enabled
            || p.get_styles()
                .row_data(slot as usize)
                .is_none_or(|s| s.name.as_str() != style.name)
        {
            return;
        }
        styles::apply(&mut config, slot);
        p.set_busy(true);
        p.set_status("".into());
        p.set_problem("".into());
        let request = p.get_request().wrapping_add(1);
        p.set_request(request);
        if !coordinator::local_polish(&config)
            && !crate::retention::confirm(
                "Передать текст этой диктовки выбранной облачной модели для обработки?",
            )
        {
            p.set_busy(false);
            return;
        }
        if p.get_request() != request {
            return;
        }
        p.set_active_style(slot);
        let seq = clipboard_sequence();
        let text = row.body.to_string();
        let (store, weak, island) = (store.clone(), weak.clone(), island.clone());
        tokio::spawn(async move {
            let result = process(&store, id, &text, &config).await.map(|output| {
                let runs = diff::compare(&text, &output);
                (output, runs)
            });
            let _ = slint::invoke_from_event_loop(move || {
                let (Some(p), Some(w)) = (weak.upgrade(), island.upgrade()) else {
                    return;
                };
                if !super::allowed(&w) || !w.get_history_open() {
                    return;
                }
                deliver(&p, request, seq, result, ClipboardInjector::copy_text);
            });
        });
    });
}

#[cfg(test)]
pub(super) fn check_delivery(p: &QuickHistoryWindow) {
    let n = p.get_request();
    let seq = clipboard_sequence();
    let original = p.get_records().row_data(0).unwrap().body;
    let compared = |s: &str| Ok((s.to_string(), diff::compare(&original, s)));
    deliver(p, n - 1, seq, compared("Отменено"), |_| {
        panic!("stale")
    });
    assert!(p.get_busy() && p.get_result().is_empty());
    deliver(
        p,
        n,
        seq.wrapping_add(1),
        compared("Не перезаписывать"),
        |_| panic!("clipboard changed"),
    );
    assert!(!p.get_problem().is_empty());
    p.set_problem("".into());
    p.set_busy(true);
    let result = "Добрый день! Перенесём встречу на пятницу, 15:00? Пришлите новый план до четверга включительно.";
    let mut copied = String::new();
    deliver(p, n, clipboard_sequence(), compared(result), |s| {
        copied = s.into();
        Ok(())
    });
    assert_eq!(copied, result);
    assert_eq!(p.get_result().as_str(), result);
    assert_eq!(p.get_view(), 1);
    assert!(!p.get_busy());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_changed_or_deleted_entries_are_protected() {
        let db = HistoryStore::open_in_memory().unwrap();
        let id = db
            .insert_with_metadata(
                true,
                "raw",
                "итог",
                "RU",
                "Editor.exe",
                1.0,
                "ok",
                &molvi_core::storage::HistoryMetadata {
                    local_only: true,
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        let mut settings = Settings::default();
        assert!(source(&db, id, "итог", &settings).is_err());
        settings.llm_url = "http://127.0.0.1:8080/v1".into();
        assert!(source(&db, id, "итог", &settings).is_ok());
        assert!(source(&db, id, "изменено", &settings).is_err());
        db.delete_entry(id).unwrap();
        assert!(source(&db, id, "итог", &settings).is_err());
    }

    #[tokio::test]
    #[ignore = "requires a running local model and explicit test style file"]
    async fn local_history_restyle() {
        let db = HistoryStore::open_in_memory().unwrap();
        let text = "Нужно проверить 12 макетов, отправить их Анне и заказать 300 значков.";
        let id = db.insert_entry("raw", text, "RU", "Demo", 1.).unwrap();
        let file = std::env::var("MOLVI_TEST_STYLE_FILE").unwrap();
        let mut cfg = Settings {
            llm_url: std::env::var("MOLVI_TEST_LOCAL_URL").unwrap(),
            llm_model: std::env::var("MOLVI_TEST_LOCAL_MODEL").unwrap(),
            dictation_styles: serde_json::from_str(
                std::fs::read_to_string(file)
                    .unwrap()
                    .trim_start_matches('\u{feff}'),
            )
            .unwrap(),
            ..Default::default()
        };
        assert!(coordinator::local_polish(&cfg));
        let slot = cfg
            .dictation_styles
            .iter()
            .filter(|s| s.pinned)
            .position(|s| s.icon == "list")
            .unwrap();
        styles::apply(&mut cfg, slot as i32);
        let result = process(&db, id, text, &cfg).await.unwrap();
        println!("{result}");
        assert!(result.lines().count() >= 3 && result.contains("12") && result.contains("300"));
        assert_eq!(db.history_entry(id).unwrap().unwrap().final_text, text);
    }
}
