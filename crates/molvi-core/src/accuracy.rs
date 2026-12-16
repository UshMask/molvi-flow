//! Explicit, process-local accuracy session. No WAV files or persistent switch.
use crate::HistoryStore;
use std::collections::BTreeMap;
use std::sync::Arc;
#[derive(Default)]
pub(crate) struct Trial {
    generation: u64,
    active: bool,
    clips: BTreeMap<i64, (Arc<[f32]>, bool)>,
}
pub struct TrialClip {
    pub audio: Arc<[f32]>,
    pub reference: String,
    pub app: String,
}
impl HistoryStore {
    pub fn trial_start(&self, active: bool) {
        let mut t = self.trial.lock().unwrap();
        t.generation = t.generation.wrapping_add(1);
        t.active = active;
        t.clips.clear();
    }
    pub fn trial_generation(&self) -> Option<u64> {
        let t = self.trial.lock().unwrap();
        t.active.then_some(t.generation)
    }
    pub fn trial_store(&self, generation: u64, id: i64, audio: Arc<[f32]>) {
        let db = self.conn.lock().unwrap();
        let mut t = self.trial.lock().unwrap();
        if t.active
            && t.generation == generation
            && t.clips.len() < 50
            && audio.len() <= 16_000 * 30
            && db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM history WHERE id=?1)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false)
        {
            t.clips.insert(id, (audio, false));
        }
    }
    pub fn trial_mark(&self, id: i64) -> Option<bool> {
        let mut t = self.trial.lock().unwrap();
        let (_, yes) = t.clips.get_mut(&id)?;
        *yes = !*yes;
        Some(*yes)
    }
    pub fn trial_counts(&self) -> (usize, usize) {
        let t = self.trial.lock().unwrap();
        (t.clips.len(), t.clips.values().filter(|v| v.1).count())
    }
    pub fn trial_samples(&self) -> anyhow::Result<Vec<TrialClip>> {
        let db = self.conn.lock().unwrap();
        let t = self.trial.lock().unwrap();
        let mut result = Vec::new();
        for (id, (audio, marked)) in &t.clips {
            if !marked {
                continue;
            }
            let (reference, app) = db.query_row(
                "SELECT final_text,target_app FROM history WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            result.push(TrialClip {
                audio: audio.clone(),
                reference,
                app,
            });
        }
        Ok(result)
    }
}
impl Trial {
    pub(crate) fn remove(&mut self, id: i64) {
        self.clips.remove(&id);
    }
    pub(crate) fn clear(&mut self) {
        self.clips.clear();
    }
}
use serde_json::{json, Value};
pub fn distance<T: PartialEq>(reference: &[T], actual: &[T]) -> usize {
    let mut row: Vec<_> = (0..=actual.len()).collect();
    for (i, expected) in reference.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, token) in actual.iter().enumerate() {
            let substitution = previous + usize::from(expected != token);
            previous = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(previous + 1);
        }
    }
    row[actual.len()]
}

#[derive(Default)]
pub struct Metrics {
    words: usize,
    word_errors: usize,
    chars: usize,
    char_errors: usize,
}

impl Metrics {
    pub fn add(&mut self, reference: &str, text: &str) {
        let expected = reference.to_lowercase();
        let actual = text.to_lowercase();
        let words = |s: &str| {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let chars = |s: &str| {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<Vec<_>>()
        };
        let expected_words = words(&expected);
        let expected_chars = chars(&expected);
        self.words += expected_words.len();
        self.chars += expected_chars.len();
        self.word_errors += distance(&expected_words, &words(&actual));
        self.char_errors += distance(&expected_chars, &chars(&actual));
    }

    pub fn result(&self) -> Value {
        json!({"wer": self.word_errors as f64 / self.words as f64,
            "cer": self.char_errors as f64 / self.chars as f64,
            "word_errors":self.word_errors,"char_errors":self.char_errors,
            "word_count":self.words,"char_count":self.chars})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_trial_references_follow_edits_and_deletions() -> anyhow::Result<()> {
        let store = HistoryStore::open_in_memory()?;
        assert!(store.trial_generation().is_none());
        store.trial_start(true);
        let g = store.trial_generation().unwrap();
        let id = store.insert_entry("abc", "abc", "RU", "app", 1.)?;
        store.trial_store(g, id, Arc::from([0.3]));
        assert!(store.trial_samples()?.is_empty());
        store.trial_mark(id);
        store.update_history_text(id, "abc", "xyz")?;
        assert_eq!(store.trial_samples()?[0].reference, "xyz");
        store.delete_entry(id)?;
        assert_eq!(store.trial_counts(), (0, 0));
        store.trial_start(false);
        let id = store.insert_entry("abc", "abc", "RU", "app", 1.)?;
        store.trial_store(g, id, Arc::from([0.3]));
        assert!(store.trial_samples()?.is_empty());
        Ok(())
    }
}
