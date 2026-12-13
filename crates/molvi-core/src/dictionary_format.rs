//! Portable dictionary formats, with no silent loss of scope or enabled state.
use crate::dictionary::DictionaryEntry;
use anyhow::{ensure, Result};
fn extension(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("json")
        .to_ascii_lowercase()
}
pub fn import(path: &str, text: &str) -> Result<String> {
    ensure!(text.len() <= 2_000_000, "Максимум 2 МБ");
    let entries: Vec<DictionaryEntry> = match extension(path).as_str() {
        "json" => serde_json::from_str(text)?,
        "txt" => text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|line| {
                let (source, replacement) = line
                    .split_once("=>")
                    .ok_or_else(|| anyhow::anyhow!("TXT: используйте слово => замена"))?;
                Ok(DictionaryEntry {
                    id: 0,
                    kind: "correction".into(),
                    source: source.trim().into(),
                    replacement: replacement.trim().into(),
                    language: String::new(),
                    application: String::new(),
                    enabled: true,
                })
            })
            .collect::<Result<_>>()?,
        "csv" => {
            let rows = csv_rows(text)?;
            ensure!(
                rows.first().is_some_and(|r| r
                    == &[
                        "source",
                        "replacement",
                        "language",
                        "application",
                        "enabled",
                        "kind"
                    ]),
                "CSV: заголовок source,replacement,language,application,enabled,kind"
            );
            rows.into_iter()
                .skip(1)
                .map(|r| {
                    ensure!(r.len() == 6, "CSV: ожидается 6 столбцов");
                    let enabled = match r[4].as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => anyhow::bail!("CSV: enabled должен быть true/false"),
                    };
                    Ok(DictionaryEntry {
                        id: 0,
                        source: r[0].clone(),
                        replacement: r[1].clone(),
                        language: r[2].clone(),
                        application: r[3].clone(),
                        enabled,
                        kind: r[5].clone(),
                    })
                })
                .collect::<Result<_>>()?
        }
        _ => anyhow::bail!("Поддерживаются JSON, CSV и TXT"),
    };
    ensure!(entries.len() <= 5000, "Максимум 5000 записей");
    for entry in &entries {
        entry.validate()?;
    }
    Ok(serde_json::to_string(&entries)?)
}
pub fn export(path: &str, entries: &[DictionaryEntry]) -> Result<String> {
    for entry in entries {
        entry.validate()?;
    }
    Ok(match extension(path).as_str() {
        "json" => serde_json::to_string_pretty(entries)?,
        "txt" => {
            ensure!(
                entries.iter().all(|e| e.enabled
                    && e.language.is_empty()
                    && e.application.is_empty()
                    && e.kind == "correction"),
                "TXT не сохраняет тип и ограничения. Используйте JSON или CSV."
            );
            entries
                .iter()
                .map(|e| format!("{} => {}\n", e.source, e.replacement))
                .collect()
        }
        "csv" => {
            let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            let mut text = "source,replacement,language,application,enabled,kind\r\n".to_string();
            for e in entries {
                text.push_str(
                    &[
                        quote(&e.source),
                        quote(&e.replacement),
                        quote(&e.language),
                        quote(&e.application),
                        e.enabled.to_string(),
                        quote(&e.kind),
                    ]
                    .join(","),
                );
                text.push_str("\r\n");
            }
            text
        }
        _ => anyhow::bail!("Поддерживаются JSON, CSV и TXT"),
    })
}
fn csv_rows(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut closed = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    closed = true;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() && !closed => quoted = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                    closed = false;
                }
                '\r' | '\n' => {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    closed = false;
                    if row.len() != 1 || !row[0].is_empty() {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => {
                    ensure!(!closed && c != '"', "CSV: неверные кавычки");
                    field.push(c);
                }
            }
        }
    }
    ensure!(!quoted, "CSV: незакрытые кавычки");
    if !field.is_empty() || !row.is_empty() || closed {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_roundtrip_unicode_quotes_and_reject_lossy_export() {
        let entries = vec![DictionaryEntry {
            id: 0,
            kind: "correction".into(),
            source: "молви".into(),
            replacement: "Молви \"Next\"".replace("\\", ""),
            language: String::new(),
            application: String::new(),
            enabled: true,
        }];
        for format in ["x.json", "x.csv", "x.txt"] {
            let serialized = export(format, &entries).unwrap();
            let back: Vec<DictionaryEntry> =
                serde_json::from_str(&import(format, &serialized).unwrap()).unwrap();
            assert_eq!(back, entries);
        }
        let mut scoped = entries;
        scoped[0].application = "code.exe".into();
        assert!(export("x.txt", &scoped).is_err());
        assert!(import(
            "x.csv",
            "source,replacement,language,application,enabled,kind\n\"bad"
        )
        .is_err());
    }
}
