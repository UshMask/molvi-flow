//! Deterministic application profiles; domains are used only when a source supplied one.
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Email,
    WorkChat,
    PersonalChat,
    Document,
    ProjectManagement,
    Developer,
    Support,
    Social,
    #[default]
    General,
}
impl Family {
    pub fn guidance(self) -> &'static str {
        match self {
            Self::Email => "Электронное письмо: ясная структура, уместное обращение.",
            Self::WorkChat => "Рабочий чат: кратко, по делу, без лишних приветствий.",
            Self::PersonalChat => "Личный чат: сохраняй разговорный тон автора.",
            Self::Document => "Документ: связные абзацы, аккуратная пунктуация.",
            Self::ProjectManagement => "Задача проекта: конкретные действия и критерии результата.",
            Self::Developer => {
                "Разработка: сохраняй код, термины, camelCase, snake_case и команды."
            }
            Self::Support => "Поддержка: вежливо, точно, с понятными шагами.",
            Self::Social => "Социальная публикация: сохраняй авторский стиль и смысл.",
            Self::General => "Сохраняй смысл и тон автора.",
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    pub process: String,
    pub domain: String,
    pub domain_suffix: bool,
    pub title_contains: String,
    pub family: Family,
    pub style: String,
    pub scenario: String,
}
pub fn parse_rules(json: &str) -> anyhow::Result<Vec<Rule>> {
    anyhow::ensure!(json.len() <= 64 * 1024, "Правила приложений слишком велики");
    let rules: Vec<Rule> = serde_json::from_str(if json.trim().is_empty() { "[]" } else { json })?;
    anyhow::ensure!(rules.len() <= 100, "Допускается не более 100 правил");
    for rule in &rules {
        anyhow::ensure!(
            rule.scenario.len() <= 80
                && rule
                    .scenario
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Неверный ID сценария"
        );
        anyhow::ensure!(
            !rule.process.trim().is_empty()
                || !rule.domain.trim().is_empty()
                || !rule.title_contains.trim().is_empty(),
            "Укажите приложение, домен или маркер заголовка"
        );
        anyhow::ensure!(
            rule.process.len() <= 160
                && rule.domain.len() <= 253
                && rule.title_contains.chars().count() <= 160
                && rule.style.chars().count() <= 400,
            "Правило слишком длинное"
        );
    }
    Ok(rules)
}
/// Process-only scene selection is resolved before recording starts; title/domain rules
/// cannot accidentally match without those independently collected sources.
pub fn scene_for_process(rules: &[Rule], process: &str) -> Option<String> {
    rules
        .iter()
        .find(|r| {
            !r.process.is_empty()
                && r.process.eq_ignore_ascii_case(process)
                && r.domain.is_empty()
                && r.title_contains.is_empty()
        })
        .and_then(|r| (!r.scenario.is_empty()).then(|| r.scenario.clone()))
}
fn domain_match(actual: Option<&str>, expected: &str, suffix: bool) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    actual.eq_ignore_ascii_case(expected)
        || (suffix
            && actual
                .to_ascii_lowercase()
                .ends_with(&format!(".{}", expected.to_ascii_lowercase())))
}
pub fn resolve(
    rules: &[Rule],
    process: &str,
    title: Option<&str>,
    domain: Option<&str>,
) -> (Family, String) {
    // User rules have priority; every specified selector must match. First matching rule wins.
    for rule in rules {
        if (!rule.process.is_empty() && !rule.process.eq_ignore_ascii_case(process))
            || (!rule.domain.is_empty() && !domain_match(domain, &rule.domain, rule.domain_suffix))
            || (!rule.title_contains.is_empty()
                && !title.is_some_and(|t| {
                    t.to_lowercase()
                        .contains(&rule.title_contains.to_lowercase())
                }))
        {
            continue;
        }
        return (rule.family, rule.style.clone());
    }
    let family = match process.to_ascii_lowercase().as_str() {
        "outlook.exe" | "thunderbird.exe" => Family::Email,
        "slack.exe" | "ms-teams.exe" | "teams.exe" => Family::WorkChat,
        "telegram.exe" | "whatsapp.exe" | "discord.exe" | "viber.exe" => Family::PersonalChat,
        "winword.exe" | "excel.exe" | "powerpnt.exe" | "obsidian.exe" | "notion.exe" => {
            Family::Document
        }
        "code.exe"
        | "cursor.exe"
        | "devenv.exe"
        | "idea64.exe"
        | "pycharm64.exe"
        | "clion64.exe"
        | "windowsterminal.exe"
        | "powershell.exe"
        | "pwsh.exe"
        | "cmd.exe" => Family::Developer,
        _ => Family::General,
    };
    (family, String::new())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn user_rule_priority_and_real_domain_boundary() {
        let rules = parse_rules(r#"[{"process":"code.exe","family":"email"},{"domain":"example.com","domain_suffix":true,"family":"support"}]"#).unwrap();
        assert_eq!(resolve(&rules, "CODE.EXE", None, None).0, Family::Email);
        assert_eq!(
            resolve(&rules, "browser.exe", None, Some("app.example.com")).0,
            Family::Support
        );
        assert_eq!(
            resolve(&rules, "browser.exe", None, Some("fakeexample.com")).0,
            Family::General
        );
        assert_eq!(
            resolve(&rules, "browser.exe", Some("example.com"), None).0,
            Family::General
        );
        assert_eq!(resolve(&[], "decode.exe", None, None).0, Family::General);
        assert!(parse_rules("[{}]").is_err());
        let scenes = parse_rules(r#"[{"process":"code.exe","scenario":"local"}]"#).unwrap();
        assert_eq!(scene_for_process(&scenes, "CODE.EXE"), Some("local".into()));
        assert_eq!(scene_for_process(&scenes, "other.exe"), None);
    }
}
