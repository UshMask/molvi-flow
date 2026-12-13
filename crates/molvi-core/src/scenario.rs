//! Versioned, credential-free scenarios. The stage list is the execution plan, not UI metadata.
use crate::Settings;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Rules,
    Polish,
    Translate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub local_only: bool,
    pub stages: Vec<Stage>,
}

impl Scenario {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("Неподдерживаемая версия сценария: {}", self.version);
        }
        if self.id.is_empty()
            || self.id.len() > 80
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("Неверный идентификатор сценария");
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 80 {
            bail!("Название должно содержать от 1 до 80 символов");
        }
        if self.stages.len() > 3 {
            bail!("Этапы не должны повторяться");
        }
        for (index, stage) in self.stages.iter().enumerate() {
            if self.stages[..index].contains(stage) {
                bail!("Этапы не должны повторяться");
            }
        }
        Ok(())
    }
    pub fn from_json(json: &str) -> Result<Self> {
        if json.len() > 64 * 1024 {
            bail!("Файл сценария слишком велик");
        }
        let scenario: Self = serde_json::from_str(json)?;
        scenario.validate()?;
        Ok(scenario)
    }
    pub fn to_json(&self) -> Result<String> {
        self.validate()?;
        Ok(serde_json::to_string_pretty(self)?)
    }
    pub fn apply_privacy(&self, settings: &mut Settings) -> Result<()> {
        self.validate()?;
        if self.local_only {
            settings.use_local_engine = true;
            if self.stages.contains(&Stage::Polish) && !settings.editing_is_local() {
                bail!("Выберите GGUF или локальный сервер в разделе «Редактирование»");
            }
            settings.ai_polish_enabled = self.stages.contains(&Stage::Polish);
            if self.stages.contains(&Stage::Translate) && !settings.translation_backend.is_local() {
                bail!("Для локального перевода выберите GGUF или локальный сервер");
            }
        }
        Ok(())
    }
    pub fn builtins() -> Vec<Self> {
        [
            ("dictation", "Диктовка", false, vec![]),
            (
                "clean",
                "Диктовка с исправлением",
                false,
                vec![Stage::Rules],
            ),
            (
                "polish",
                "Диктовка с ИИ",
                false,
                vec![Stage::Rules, Stage::Polish],
            ),
            ("local", "Полностью локально", true, vec![Stage::Rules]),
            (
                "translate",
                "Перевод речи",
                false,
                vec![Stage::Rules, Stage::Translate],
            ),
        ]
        .into_iter()
        .map(|(id, name, local_only, stages)| Self {
            version: 1,
            id: id.into(),
            name: name.into(),
            local_only,
            stages,
        })
        .collect()
    }
    pub fn legacy(settings: &Settings, translate: bool) -> Vec<Stage> {
        let mut stages = vec![Stage::Rules];
        if translate && settings.pipeline_order == 0 {
            stages.push(Stage::Translate);
        }
        if settings.ai_polish_enabled {
            stages.push(Stage::Polish);
        }
        if translate && settings.pipeline_order == 1 {
            stages.push(Stage::Translate);
        }
        stages
    }
}

impl crate::HistoryStore {
    pub fn scenarios(&self) -> Result<Vec<Scenario>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS scenarios (id TEXT PRIMARY KEY, config TEXT NOT NULL)",
        )?;
        let mut list = Scenario::builtins();
        let mut stmt = conn.prepare("SELECT config FROM scenarios ORDER BY id")?;
        for json in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let item = Scenario::from_json(&json?)?;
            list.retain(|s| s.id != item.id);
            list.push(item);
        }
        Ok(list)
    }
    pub fn save_scenario(&self, scenario: &Scenario) -> Result<()> {
        let json = scenario.to_json()?;
        if Scenario::builtins().iter().any(|s| s.id == scenario.id) {
            bail!("Сначала создайте копию встроенного сценария");
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS scenarios (id TEXT PRIMARY KEY, config TEXT NOT NULL)",
        )?;
        conn.execute("INSERT INTO scenarios(id,config) VALUES (?1,?2) ON CONFLICT(id) DO UPDATE SET config=excluded.config", rusqlite::params![scenario.id, json])?;
        Ok(())
    }
    pub fn delete_scenario(&self, id: &str) -> Result<()> {
        if Scenario::builtins().iter().any(|s| s.id == id) {
            bail!("Встроенный сценарий нельзя удалить");
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM scenarios WHERE id=?1", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scenarios_roundtrip_and_preserve_legacy_settings() {
        let store = crate::HistoryStore::open_in_memory().unwrap();
        let mut s = Scenario::builtins().remove(3);
        s.id = "my-local".into();
        store.save_scenario(&s).unwrap();
        assert!(store.scenarios().unwrap().contains(&s));
        assert_eq!(Scenario::from_json(&s.to_json().unwrap()).unwrap(), s);
        assert_eq!(Settings::load(&store), Settings::default());
        store.delete_scenario(&s.id).unwrap();
        assert!(!store.scenarios().unwrap().contains(&s));
    }
    #[test]
    fn rejects_duplicate_stages_unknown_versions_and_cloud_local_mix() {
        let mut s = Scenario::builtins().remove(3);
        s.stages.push(Stage::Polish);
        let mut prefs = Settings::default();
        assert!(s.apply_privacy(&mut prefs).is_err());
        prefs.local_llm_enabled = true;
        s.apply_privacy(&mut prefs).unwrap();
        assert!(prefs.ai_polish_enabled && prefs.use_local_engine);
        s.stages = vec![Stage::Rules, Stage::Rules];
        assert!(s.validate().is_err());
        s.stages.clear();
        s.version = 2;
        assert!(s.validate().is_err());
    }
    #[test]
    fn local_preset_forces_local_stt_even_with_cloud_settings() {
        let s = Scenario::builtins().remove(3);
        let mut settings = Settings::default();
        s.apply_privacy(&mut settings).unwrap();
        assert!(settings.use_local_engine);
        assert!(!settings.ai_polish_enabled);
    }
}
