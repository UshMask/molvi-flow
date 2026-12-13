//! Session-only notes. The only write path is explicit create-new Markdown export.
use crate::CaptionsWindow;
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const MAX_LINES: usize = 12_000;
const MARKS: [&str; 4] = ["Реплика", "В конспект", "Решение", "Задача"];

#[derive(Clone)]
struct Line {
    seconds: u64,
    text: String,
    speaker: String,
    voice: usize,
    manual: bool,
    mark: usize,
}

impl Line {
    fn label(&self) -> String {
        let t = self.seconds;
        let mut label = format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60);
        if self.mark > 0 {
            label.push_str(" · ");
            label.push_str(MARKS[self.mark]);
        }
        if !self.speaker.is_empty() {
            label.push_str(" · ");
            label.push_str(&self.speaker);
            if self.voice > 0 && !self.manual {
                label.push_str(" · авто");
            }
        }
        label.push_str("   ");
        label.push_str(&self.text);
        label
    }
}

fn default_speaker(names: &BTreeMap<usize, String>, voice: usize) -> String {
    if voice == 0 {
        return String::new();
    }
    names
        .get(&voice)
        .cloned()
        .unwrap_or_else(|| format!("Голос {voice}"))
}

// Renaming a cluster never overwrites a correction made to one individual line.
// The line selected for the group operation explicitly rejoins that group.
fn annotate(
    lines: &mut [Line],
    names: &mut BTreeMap<usize, String>,
    index: usize,
    name: &str,
    mark: usize,
    group: bool,
) -> Vec<usize> {
    let Some(line) = lines.get_mut(index) else {
        return Vec::new();
    };
    line.mark = mark.min(MARKS.len() - 1);
    let voice = line.voice;
    if !group || voice == 0 {
        if line.speaker != name {
            line.manual = true;
            line.speaker = name.to_string();
        }
        return vec![index];
    }
    if name.is_empty() {
        names.remove(&voice);
    } else {
        names.insert(voice, name.to_string());
    }
    let updated = default_speaker(names, voice);
    let mut changed = Vec::new();
    for (i, other) in lines.iter_mut().enumerate() {
        if other.voice == voice && (!other.manual || i == index) {
            other.speaker.clone_from(&updated);
            other.manual = false;
            changed.push(i);
        }
    }
    changed
}

// Select verbatim passages with vocabulary recurring across different segments.
// No participant, decision or task is inferred from a model's guess.
fn highlights(lines: &[Line]) -> Vec<usize> {
    let marked: Vec<_> = (0..lines.len()).filter(|&i| lines[i].mark == 1).collect();
    if !marked.is_empty() {
        return marked;
    }
    let terms = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|s| s.chars().count() > 4)
            .map(str::to_lowercase)
            .collect::<BTreeSet<_>>()
    };
    let mut frequency = BTreeMap::<String, usize>::new();
    for line in lines {
        for word in terms(&line.text) {
            *frequency.entry(word).or_default() += 1;
        }
    }
    let mut seen = BTreeSet::new();
    let mut scores: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| seen.insert(l.text.to_lowercase()))
        .map(|(i, line)| {
            let score: usize = terms(&line.text).iter().map(|w| frequency[w] - 1).sum();
            (std::cmp::Reverse(score), i)
        })
        .collect();
    scores.sort_unstable();
    let mut indices: Vec<_> = scores.into_iter().take(5).map(|(_, i)| i).collect();
    indices.sort_unstable();
    indices
}

fn escaped(s: &str) -> String {
    let mut result = String::new();
    for ch in s.chars() {
        if ch.is_ascii_punctuation() {
            result.push('\\');
        }
        result.push(if ch.is_control() { ' ' } else { ch });
    }
    result
}

fn markdown(lines: &[Line]) -> String {
    let mut out = String::from(
        "# Встреча\n\nИсточник — системный звук. Решения и задачи отмечены вручную.\n",
    );
    if lines.iter().any(|line| line.voice > 0 && !line.manual) {
        out.push_str("Голоса с пометкой «авто» сгруппированы экспериментально. Проверьте авторство реплик.\n");
    }
    let participants: BTreeSet<_> = lines
        .iter()
        .map(|l| l.speaker.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if !participants.is_empty() {
        out.push_str("\n## Участники\n\n");
        for name in participants {
            out.push_str(&format!("- {}\n", escaped(name)));
        }
    }
    out.push_str(if lines.iter().any(|l| l.mark == 1) {
        "\n## Конспект\n\n"
    } else {
        "\n## Автоматическая подборка цитат\n\n"
    });
    for i in highlights(lines) {
        out.push_str(&format!("- {}\n", escaped(&lines[i].label())));
    }
    for (heading, mark, prefix) in [("Решения", 2, "- "), ("Задачи", 3, "- [ ] ")] {
        out.push_str(&format!("\n## {heading}\n\n"));
        if !lines.iter().any(|l| l.mark == mark) {
            out.push_str("Нет отметок\n");
        }
        for line in lines.iter().filter(|l| l.mark == mark) {
            out.push_str(&format!("{prefix}{}\n", escaped(&line.label())));
        }
    }
    out.push_str("\n## Стенограмма\n\n");
    for line in lines {
        out.push_str(&format!("- {}\n", escaped(&line.label())));
    }
    out
}

fn export(folder: &Path, time: u64, lines: &[Line]) -> io::Result<PathBuf> {
    let body = markdown(lines);
    let path = folder.join(format!("MolviFlow-Meeting-{time}.md"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    Ok(path)
}

pub(super) fn connect(ui: &CaptionsWindow) {
    let lines = Rc::new(RefCell::new(Vec::<Line>::new()));
    let labels = Rc::new(VecModel::<SharedString>::default());
    let names = Rc::new(RefCell::new(BTreeMap::<usize, String>::new()));
    ui.set_lines(labels.clone().into());
    ui.set_marks(Rc::new(VecModel::from(MARKS.map(SharedString::from).to_vec())).into());
    ui.on_received({
        let lines = lines.clone();
        let labels = labels.clone();
        let names = names.clone();
        move |seconds, text, voice| {
            let voice = voice.max(0) as usize;
            let line = Line {
                seconds: seconds.max(0) as u64,
                text: text.to_string(),
                speaker: default_speaker(&names.borrow(), voice),
                voice,
                manual: false,
                mark: 0,
            };
            let label = line.label();
            lines.borrow_mut().push(line);
            labels.push(label.into());
        }
    });
    ui.on_pick({
        let weak = ui.as_weak();
        let lines = lines.clone();
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let lines = lines.borrow();
            if let Some(line) = lines.get(index as usize) {
                ui.set_selected(index);
                ui.set_selected_voice(line.voice as i32);
                ui.set_rename_group(false);
                ui.set_speaker(line.speaker.as_str().into());
                ui.set_mark(line.mark as i32);
                ui.set_quote(line.text.as_str().into());
                ui.set_confirm_clear(false);
            }
        }
    });
    ui.on_annotate({
        let weak = ui.as_weak();
        let lines = lines.clone();
        let labels = labels.clone();
        let names = names.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_exporting() {
                return;
            }
            let index = ui.get_selected() as usize;
            let mut lines = lines.borrow_mut();
            if index < lines.len() {
                let name = ui.get_speaker();
                if name.chars().count() > 80 {
                    ui.set_notice("Имя участника должно содержать до 80 символов".into());
                    return;
                }
                let changed = annotate(
                    &mut lines,
                    &mut names.borrow_mut(),
                    index,
                    name.trim(),
                    ui.get_mark() as usize,
                    ui.get_rename_group(),
                );
                for i in changed {
                    labels.set_row_data(i, lines[i].label().into());
                }
                ui.set_rename_group(false);
                ui.set_speaker(lines[index].speaker.as_str().into());
                ui.set_notice("Отметка сохранена в памяти встречи".into());
            }
        }
    });
    ui.on_clear_notes({
        let weak = ui.as_weak();
        let lines = lines.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_running() || ui.get_exporting() || !ui.get_confirm_clear() {
                return;
            }
            lines.borrow_mut().clear();
            names.borrow_mut().clear();
            labels.set_vec(Vec::new());
            ui.set_confirm_clear(false);
            ui.set_selected(-1);
            ui.set_selected_voice(0);
            ui.set_rename_group(false);
            ui.set_mark(0);
            ui.set_speaker("".into());
            ui.set_quote("".into());
            ui.set_transcript("".into());
            ui.set_notice("".into());
            ui.set_status("Встреча очищена".into());
        }
    });
    ui.on_export_notes({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_running() || ui.get_exporting() || lines.borrow().is_empty() {
                return;
            }
            let Some(home) = std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            else {
                ui.set_notice("Папка пользователя недоступна".into());
                return;
            };
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let lines = lines.borrow().clone();
            let weak = weak.clone();
            ui.set_exporting(true);
            ui.set_confirm_clear(false);
            ui.set_notice("Сохраняю Markdown…".into());
            tokio::spawn(async move {
                let status =
                    match tokio::task::spawn_blocking(move || export(&home, timestamp, &lines))
                        .await
                    {
                        Ok(Ok(path)) => format!("Сохранено в {}", path.display()),
                        Ok(Err(err)) => format!("Ошибка экспорта — {err}"),
                        Err(_) => "Не удалось завершить экспорт".to_string(),
                    };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_exporting(false);
                    ui.set_notice(status.into());
                });
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line(seconds: u64, text: &str, mark: usize) -> Line {
        Line {
            seconds,
            text: text.into(),
            speaker: "Иван".into(),
            voice: 0,
            manual: true,
            mark,
        }
    }

    #[test]
    fn speaker_corrections_override_current_and_later_group_renames() {
        let mut names = BTreeMap::new();
        let mut lines: Vec<_> = [1, 1, 2]
            .into_iter()
            .map(|voice| Line {
                voice,
                manual: false,
                speaker: default_speaker(&names, voice),
                ..line(1, "Слова", 0)
            })
            .collect();
        assert_eq!(
            annotate(&mut lines, &mut names, 0, "Алёна", 1, true),
            [0, 1]
        );
        assert_eq!(annotate(&mut lines, &mut names, 1, "Иван", 2, false), [1]);
        assert_eq!(annotate(&mut lines, &mut names, 0, "Анна", 3, true), [0]);
        assert_eq!(default_speaker(&names, 1), "Анна");
        assert_eq!(lines[1].speaker, "Иван");
        assert_eq!(lines[1].mark, 2);
        assert_eq!(lines[2].speaker, "Голос 2");
        assert!(lines[0].label().contains("авто"));
        assert!(!lines[1].label().contains("авто"));
        assert!(markdown(&lines).contains("экспериментально"));
    }

    #[test]
    fn manual_notes_tasks_and_labels_are_preserved_without_active_markdown() {
        let lines = [
            line(3701, "Тема", 1),
            line(3702, "Согласовано", 2),
            line(3789, "Отдать\n<img>", 3),
        ];
        let doc = markdown(&lines);
        assert!(doc.contains("## Конспект"));
        assert!(doc.contains("Согласовано"));
        assert!(doc.contains("- [ ] 01\\:03\\:09 · Задача · Иван"));
        assert!(!doc.contains("<img>"));
        assert_eq!(highlights(&lines), [0]);
    }

    #[test]
    fn summary_deduplicates_and_preserves_order() {
        let mut lines: Vec<_> = (0..10)
            .map(|i| line(i, &format!("вопрос {i}"), 0))
            .collect();
        lines.push(line(10, "вопрос 9", 0));
        assert_eq!(highlights(&lines), [0, 1, 2, 3, 4]);
        assert!(markdown(&lines).contains("Нет отметок"));
    }

    #[test]
    fn export_cannot_replace_existing_file() {
        let folder = std::env::temp_dir();
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let path = export(&folder, id, &[line(1, "Сохранить", 0)]).unwrap();
        let err = export(&folder, id, &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("Сохранить"));
        std::fs::remove_file(path).unwrap();
    }
}
