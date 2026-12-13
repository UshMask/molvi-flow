//! Validated, endpoint-scoped OpenAI-compatible provider configuration.
use anyhow::{ensure, Result};

pub struct Endpoint {
    pub url: String,
    pub local: bool,
}
impl Endpoint {
    pub fn parse(value: &str) -> Result<Self> {
        let url = reqwest::Url::parse(value.trim())?;
        let local = matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "URL провайдера не должен содержать логин, пароль, query или fragment"
        );
        ensure!(
            url.scheme() == "https" || (local && url.scheme() == "http"),
            "Для облачного провайдера требуется HTTPS; HTTP разрешён только для localhost"
        );
        ensure!(url.host_str().is_some(), "В URL отсутствует сервер");
        Ok(Self {
            url: url.as_str().trim_end_matches('/').to_string(),
            local,
        })
    }
    pub fn credential_name(&self, purpose: &str) -> String {
        format!(
            "{purpose}_{}",
            crate::model_manager::sha256_hex(self.url.as_bytes())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoints_reject_credentials_and_bind_secrets_to_service() {
        for invalid in [
            "http://cloud.example/v1",
            "https://user:secret@example.com/v1",
            "https://example.com/v1?token=secret",
            "file:///tmp/x",
        ] {
            assert!(Endpoint::parse(invalid).is_err());
        }
        let a = Endpoint::parse("http://127.0.0.1:8080/v1/").unwrap();
        assert!(a.local);
        assert!(
            !Endpoint::parse("https://localhost.attacker.example/v1")
                .unwrap()
                .local
        );
        assert_ne!(a.credential_name("stt"), a.credential_name("llm"));
        assert_ne!(
            a.credential_name("stt"),
            Endpoint::parse("http://127.0.0.1:8081/v1")
                .unwrap()
                .credential_name("stt")
        );
    }
}
