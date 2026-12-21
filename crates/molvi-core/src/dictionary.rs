//! Persistent, scoped dictionary entries. Import validates the entire batch before writing.
use crate::HistoryStore;
use anyhow::{ensure, Result};
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DictionaryEntry {
    pub id: i64,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub source: String,
    pub replacement: String,
    pub language: String,
    pub application: String,
    pub enabled: bool,
}
fn default_kind() -> String {
    "correction".into()
}
impl DictionaryEntry {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            ["word", "pronunciation", "correction"].contains(&self.kind.as_str()),
            "Неизвестный тип записи словаря"
        );
        ensure!(self.id >= 0, "Неверный ID");
        for value in [&self.source, &self.replacement] {
            ensure!(
                !value.trim().is_empty()
                    && value.chars().count() <= 160
                    && !value.contains(['\r', '\n', '=', '>', ',', ';', '|']),
                "Термин и замена: 1–160 символов, без переводов строки и =>"
            );
        }
        ensure!(
            self.language.len() <= 16 && self.application.len() <= 160,
            "Слишком длинное ограничение словаря"
        );
        Ok(())
    }
}
impl HistoryStore {
    fn dictionary_schema(&self) -> Result<()> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute_batch("CREATE TABLE IF NOT EXISTS dictionary_entries(id INTEGER PRIMARY KEY, source TEXT NOT NULL, replacement TEXT NOT NULL, language TEXT NOT NULL, application TEXT NOT NULL, enabled INTEGER NOT NULL);")?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let columns = conn
            .prepare("PRAGMA table_info(dictionary_entries)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|c| c == "kind") {
            conn.execute(
                "ALTER TABLE dictionary_entries ADD COLUMN kind TEXT NOT NULL DEFAULT 'correction'",
                [],
            )?;
        }
        Ok(())
    }
    pub fn dictionary_entries(&self) -> Result<Vec<DictionaryEntry>> {
        self.dictionary_schema()?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare("SELECT id,source,replacement,language,application,enabled,kind FROM dictionary_entries ORDER BY id")?;
        let result = stmt
            .query_map([], |r| {
                Ok(DictionaryEntry {
                    id: r.get(0)?,
                    kind: r.get(6)?,
                    source: r.get(1)?,
                    replacement: r.get(2)?,
                    language: r.get(3)?,
                    application: r.get(4)?,
                    enabled: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    pub fn save_dictionary_entry(&self, entry: &DictionaryEntry) -> Result<i64> {
        entry.validate()?;
        self.dictionary_schema()?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let query = if entry.id == 0 {
            "INSERT INTO dictionary_entries(id,source,replacement,language,application,enabled,kind) VALUES(NULLIF(?1,0),?2,?3,?4,?5,?6,?7)"
        } else {
            "UPDATE dictionary_entries SET source=?2,replacement=?3,language=?4,application=?5,enabled=?6,kind=?7 WHERE id=?1"
        };
        let changed = conn.execute(
            query,
            params![
                entry.id,
                entry.source.trim(),
                entry.replacement.trim(),
                entry.language.trim(),
                entry.application.trim(),
                entry.enabled,
                entry.kind
            ],
        )?;
        ensure!(changed == 1, "Запись удалена. Обновите словарь.");
        Ok(if entry.id == 0 {
            conn.last_insert_rowid()
        } else {
            entry.id
        })
    }
    /// Only remove the exact rule that was just confirmed. A stale notice
    /// must never discard subsequent changes made in the dictionary editor.
    pub fn undo_dictionary_addition(&self, entry: &DictionaryEntry) -> Result<()> {
        self.dictionary_schema()?;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let changed = conn.execute(
            "DELETE FROM dictionary_entries
             WHERE id=?1 AND source=?2 AND replacement=?3 AND language=?4
             AND application=?5 AND enabled=?6 AND kind=?7",
            params![
                entry.id,
                entry.source,
                entry.replacement,
                entry.language,
                entry.application,
                entry.enabled,
                entry.kind
            ],
        )?;
        ensure!(
            changed == 1,
            "Правило уже изменено или удалено. Проверьте словарь."
        );
        Ok(())
    }

    pub fn delete_dictionary_entry(&self, id: i64) -> Result<()> {
        self.dictionary_schema()?;
        let changed = self
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .execute("DELETE FROM dictionary_entries WHERE id=?1", [id])?;
        ensure!(changed == 1, "Запись уже удалена");
        Ok(())
    }
    pub fn import_dictionary(&self, json: &str) -> Result<usize> {
        ensure!(json.len() <= 2_000_000, "Словарь превышает 2 МБ");
        let entries: Vec<DictionaryEntry> = serde_json::from_str(json)?;
        ensure!(entries.len() <= 5000, "Максимум 5000 записей");
        for entry in &entries {
            entry.validate()?;
        }
        self.dictionary_schema()?;
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        for entry in &entries {
            tx.execute("INSERT INTO dictionary_entries(source,replacement,language,application,enabled,kind) SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(SELECT 1 FROM dictionary_entries WHERE source=?1 AND replacement=?2 AND language=?3 AND application=?4 AND kind=?6)",params![entry.source.trim(),entry.replacement.trim(),entry.language.trim(),entry.application.trim(),entry.enabled,entry.kind])?;
        }
        tx.commit()?;
        Ok(entries.len())
    }
    pub fn dictionary_vocabulary(&self, application: &str, language: &str) -> Result<String> {
        // A more specific correction may override a general one. Equally
        // specific but conflicting rows are ambiguous; never pick by row ID.
        use std::collections::BTreeMap;
        let mut selected: BTreeMap<String, (u8, DictionaryEntry, bool)> = BTreeMap::new();
        for entry in self.dictionary_entries()? {
            if !entry.enabled
                || !(entry.application.is_empty()
                    || entry.application.eq_ignore_ascii_case(application))
                || !(entry.language.is_empty() || entry.language.eq_ignore_ascii_case(language))
            {
                continue;
            }
            let key = entry
                .source
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            let priority =
                2 * u8::from(!entry.application.is_empty()) + u8::from(!entry.language.is_empty());
            if let Some((best, other, conflict)) = selected.get_mut(&key) {
                if priority == *best && other.replacement != entry.replacement {
                    *conflict = true;
                }
                if priority <= *best {
                    continue;
                }
            }
            selected.insert(key, (priority, entry, false));
        }
        Ok(selected
            .into_values()
            .filter(|(_, _, conflict)| !conflict)
            .map(|(_, e, _)| format!("{} => {}", e.source, e.replacement))
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn specific_terms_beat_global_and_conflicting_rows_are_not_guessed() {
        let store = HistoryStore::open_in_memory().unwrap();
        let add = |app: &str, lang: &str, term: &str| {
            store
                .save_dictionary_entry(&DictionaryEntry {
                    id: 0,
                    kind: "correction".into(),
                    source: "молви".into(),
                    replacement: term.into(),
                    language: lang.into(),
                    application: app.into(),
                    enabled: true,
                })
                .unwrap()
        };
        add("", "", "Molvi");
        add("", "ru", "Молви");
        add("ide.exe", "", "MolviProject");
        add("ide.exe", "ru", "MolviFlow");
        let conflicting = add("ide.exe", "ru", "MolviFlowRU");
        assert_eq!(
            store.dictionary_vocabulary("browser.exe", "ru").unwrap(),
            "молви => Молви"
        );
        assert_eq!(
            store.dictionary_vocabulary("ide.exe", "en").unwrap(),
            "молви => MolviProject"
        );
        assert!(store
            .dictionary_vocabulary("ide.exe", "ru")
            .unwrap()
            .is_empty());
        store.delete_dictionary_entry(conflicting).unwrap();
        assert!(store.delete_dictionary_entry(conflicting).is_err());
        assert_eq!(
            store.dictionary_vocabulary("IDE.exe", "ru").unwrap(),
            "молви => MolviFlow"
        );
    }

    #[test]
    fn scoped_dictionary_import_is_atomic_and_repeatable() {
        let store = HistoryStore::open_in_memory().unwrap();
        let entry = DictionaryEntry {
            id: 0,
            kind: default_kind(),
            source: "молви".into(),
            replacement: "Molviflow".into(),
            language: "ru".into(),
            application: "editor.exe".into(),
            enabled: true,
        };
        let json = serde_json::to_string(&vec![entry.clone()]).unwrap();
        store.import_dictionary(&json).unwrap();
        store.import_dictionary(&json).unwrap();
        assert_eq!(store.dictionary_entries().unwrap().len(), 1);
        assert!(store
            .dictionary_vocabulary("other.exe", "ru")
            .unwrap()
            .is_empty());
        assert!(store
            .dictionary_vocabulary("editor.exe", "en")
            .unwrap()
            .is_empty());
        assert!(store
            .dictionary_vocabulary("EDITOR.EXE", "ru")
            .unwrap()
            .contains("Molviflow"));
        let mut invalid = entry.clone();
        invalid.replacement = "".into();
        assert!(store
            .import_dictionary(&serde_json::to_string(&vec![entry, invalid]).unwrap())
            .is_err());
        let mut saved = store.dictionary_entries().unwrap().remove(0);
        saved.enabled = false;
        store.save_dictionary_entry(&saved).unwrap();
        assert!(store
            .dictionary_vocabulary("editor.exe", "ru")
            .unwrap()
            .is_empty());
        store.delete_dictionary_entry(saved.id).unwrap();
        assert!(store.dictionary_entries().unwrap().is_empty());
    }
}
