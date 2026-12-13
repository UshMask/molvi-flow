//! Unified HTTP layer: one configured client per call profile, per-call timeouts,
//! proxy policy, and a single mapping from failures to typed errors with actionable
//! Russian text for the UI.
//!
//! The desktop app builds clients through the NetConfig presets: NetConfig::stt
//! (120 s), NetConfig::chat (20 s), NetConfig::key_check (20 s), NetConfig::probe
//! (15 s). NetClient::new builds the underlying reqwest::Client once; every request
//! through that client shares the same timeout and proxy policy, so a proxy setting
//! reaches every network call of the app.
//!
//! Errors are classified by HTTP status code, never by response text: a provider may
//! reword its messages any day, the status code is the contract.

use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::multipart::Form;
use serde_json::Value;

/// Longest pause we are willing to make between retries. A server's numeric
/// Retry-After is capped by this value, so a hostile or confused response cannot
/// stall the UI for minutes.
pub const MAX_RETRY_WAIT: Duration = Duration::from_secs(5);

/// Default pause between attempts when the response carried no Retry-After.
pub const DEFAULT_RETRY_WAIT: Duration = Duration::from_millis(500);

/// How the HTTP client reaches the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxyMode {
    /// Use the operating system proxy configuration (Windows system/PAC proxy,
    /// HTTP(S)_PROXY environment variables). This is reqwest's default behavior.
    #[default]
    System,
    /// Ignore the system proxy and connect directly. A misconfigured corporate proxy
    /// blocks the app as effectively as a missing one, so "direct" is a real need.
    Direct,
}

/// Per-call network policy: a request timeout plus a proxy mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetConfig {
    /// Total request budget (connect + headers + body), applied by the shared client.
    pub timeout: Duration,
    /// Proxy policy for this client.
    pub proxy: ProxyMode,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            proxy: ProxyMode::System,
        }
    }
}

impl NetConfig {
    /// Speech recognition: Whisper of a whole dictation may take a long time (120 s,
    /// as in the old Voica GroqClient.TranscribeTimeout).
    pub fn stt() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            ..Self::default()
        }
    }

    /// Chat / text post-processing: a dictation must not hang for longer than 20 s.
    pub fn chat() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            ..Self::default()
        }
    }

    /// API-key validation: a user is waiting for the answer in Settings (20 s).
    pub fn key_check() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            ..Self::default()
        }
    }

    /// Cheap reachability probe (15 s).
    pub fn probe() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            ..Self::default()
        }
    }
}

/// What exactly went wrong, as far as the UI and retry policy are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetErrorKind {
    /// The request exceeded its budget (connect, TTFB, or body read).
    Timeout,
    /// 401 - the API key was rejected.
    Auth,
    /// 403 - the key or model is not allowed for this account/organization.
    Forbidden,
    /// 413 - the payload (usually the audio file) is too large.
    TooLarge,
    /// 429 - the provider's rate limit was hit.
    RateLimited,
    /// 400 (and other client-side 4xx statuses) - the request itself is wrong.
    BadRequest,
    /// 5xx - the provider failed on its side.
    Server,
    /// DNS/connect/TLS/request-send failure - the network is down or unreachable.
    Network,
    /// Anything that does not fit the categories above.
    Other,
}

/// A failed network request. kind is classified from the HTTP status code (or the
/// transport failure), status is the HTTP code when there was a response, and
/// message is a short technical description for logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError {
    pub kind: NetErrorKind,
    pub status: Option<u16>,
    pub message: String,
}

impl NetError {
    /// Whether retrying the same request could plausibly succeed.
    pub fn is_retryable(&self) -> bool {
        is_retryable(&self.kind)
    }

    /// An actionable Russian sentence for the UI. The wording says what the person
    /// can do, not which HTTP status arrived.
    pub fn user_message(&self) -> String {
        match self.kind {
            NetErrorKind::Auth => {
                "Неверный API-ключ. Проверьте ключ в Настройках и повторите.".to_string()
            }
            NetErrorKind::Forbidden => concat!(
                "Доступ запрещён: ключ или модель не разрешены для вашей организации. ",
                "Проверьте настройки провайдера."
            )
            .to_string(),
            NetErrorKind::TooLarge => {
                "Файл слишком большой для сервера. Сократите запись или разбейте её на части."
                    .to_string()
            }
            NetErrorKind::RateLimited => {
                "Превышен лимит запросов. Подождите немного и повторите.".to_string()
            }
            NetErrorKind::Timeout => {
                "Сервер не ответил вовремя (таймаут). Проверьте соединение и повторите.".to_string()
            }
            NetErrorKind::Network => {
                "Нет сети или сервер недоступен. Проверьте интернет-соединение и настройки прокси."
                    .to_string()
            }
            NetErrorKind::BadRequest => {
                "Сервер отклонил запрос. Проверьте настройки модели и повторите.".to_string()
            }
            NetErrorKind::Server => {
                "Ошибка на стороне сервера. Повторите попытку позже.".to_string()
            }
            NetErrorKind::Other => {
                "Не удалось выполнить запрос. Проверьте соединение и повторите.".to_string()
            }
        }
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "HTTP {status}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for NetError {}

/// Maps an HTTP status code to an error category. This is the only place where a
/// status becomes a decision; success statuses are never passed here.
pub fn classify_status(status: u16) -> NetErrorKind {
    match status {
        401 => NetErrorKind::Auth,
        403 => NetErrorKind::Forbidden,
        413 => NetErrorKind::TooLarge,
        429 => NetErrorKind::RateLimited,
        400..=499 => NetErrorKind::BadRequest,
        500..=599 => NetErrorKind::Server,
        // 1xx/2xx/3xx should not reach here; if they do, it is not a known failure shape.
        _ => NetErrorKind::Other,
    }
}

/// Whether a transient failure is worth another attempt. Never retry
/// 401/403/413/400-style failures: repeating them only wastes the user's time.
pub fn is_retryable(kind: &NetErrorKind) -> bool {
    matches!(
        kind,
        NetErrorKind::Timeout
            | NetErrorKind::Network
            | NetErrorKind::RateLimited
            | NetErrorKind::Server
    )
}

/// Parses a numeric Retry-After value (seconds) and caps it at MAX_RETRY_WAIT.
/// The HTTP-date form is ignored (it is not used by the providers we call).
pub fn parse_retry_after_value(value: &str) -> Option<Duration> {
    let seconds: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_WAIT))
}

/// A shared HTTP client with a fixed timeout and proxy policy.
#[derive(Debug, Clone)]
pub struct NetClient {
    client: reqwest::Client,
    config: NetConfig,
}

impl NetClient {
    /// Builds the underlying reqwest::Client once. All requests made through this
    /// instance inherit the configured timeout and proxy mode.
    pub fn new(config: NetConfig) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(config.timeout)
            .redirect(reqwest::redirect::Policy::none());
        if config.proxy == ProxyMode::Direct {
            // no_proxy() also disables reqwest's automatic system proxy detection.
            builder = builder.no_proxy();
        }
        let client = builder.build().context("не удалось создать HTTP-клиент")?;
        Ok(Self { client, config })
    }

    /// Bounded downloads for signed distribution files and the loopback readiness check.
    /// No redirects, and no credentials for public channels.
    pub async fn get_limited(
        &self,
        url: &str,
        token: Option<&str>,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let request = self.client.get(url);
        let request = match token {
            Some(key) => request.bearer_auth(key),
            None => request,
        };
        let map = |err: reqwest::Error| anyhow::anyhow!("{}", transport_error(&err).user_message());
        let mut response = request.send().await.map_err(map)?;
        let status = response.status();
        anyhow::ensure!(
            status == reqwest::StatusCode::OK,
            "HTTP {}",
            status.as_u16()
        );
        anyhow::ensure!(
            response.content_length().unwrap_or_default() <= limit as u64,
            "Слишком большой ответ"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map)? {
            anyhow::ensure!(chunk.len() <= limit - bytes.len(), "Слишком большой ответ");
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// The policy this client was built with.
    pub fn config(&self) -> &NetConfig {
        &self.config
    }

    /// Sends a JSON body (POST) and parses a JSON response.
    ///
    /// Transient failures (timeout, network, 429, 5xx) are retried up to
    /// max_retries times. A numeric Retry-After is honoured, capped at
    /// MAX_RETRY_WAIT. Authentication, permission, payload-size and malformed
    /// request failures are returned immediately.
    pub async fn post_json(
        &self,
        url: &str,
        api_key: &str,
        body: &Value,
        max_retries: u32,
    ) -> Result<Value, NetError> {
        let mut attempt = 0u32;
        loop {
            match self.post_json_once(url, api_key, body).await {
                Ok(value) => return Ok(value),
                Err(failure) => {
                    if attempt >= max_retries || !failure.error.is_retryable() {
                        return Err(failure.error);
                    }
                    attempt += 1;
                    let wait = failure
                        .retry_after
                        .unwrap_or(DEFAULT_RETRY_WAIT)
                        .min(MAX_RETRY_WAIT);
                    tracing::warn!(
                        attempt,
                        max_retries,
                        wait_ms = wait.as_millis() as u64,
                        error = %failure.error,
                        "HTTP request failed with a transient error; retrying"
                    );
                    wait_before_retry(wait).await;
                }
            }
        }
    }

    /// Sends a multipart form (POST) and parses a JSON response.
    ///
    /// reqwest::multipart::Form owns its payload and is single-use, so a failed
    /// multipart request cannot be replayed: the request is attempted exactly once
    /// and max_retries is accepted for API symmetry only. Speech recognition does
    /// not retry in the old Voica either - one 120-second budget covers the call -
    /// and a caller that does want retries can rebuild its form and call again.
    pub async fn post_multipart(
        &self,
        url: &str,
        api_key: &str,
        form: Form,
        max_retries: u32,
    ) -> Result<Value, NetError> {
        let _ = max_retries; // see the note above: a consumed Form cannot be resent
        let response = self
            .client
            .post(url)
            .bearer_auth(api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|error| transport_error(&error))?;

        Self::parse_json_response(response)
            .await
            .map_err(|failure| failure.error)
    }

    async fn post_json_once(
        &self,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> std::result::Result<Value, AttemptFailure> {
        let response = self
            .client
            .post(url)
            .bearer_auth(api_key)
            .json(body)
            .send()
            .await
            .map_err(|error| AttemptFailure {
                error: transport_error(&error),
                retry_after: None,
            })?;

        Self::parse_json_response(response).await
    }

    /// Reads the body safely and turns a non-success status into a typed error.
    async fn parse_json_response(
        response: reqwest::Response,
    ) -> std::result::Result<Value, AttemptFailure> {
        let status = response.status();
        let retry_after = parse_retry_after(response.headers());

        let body = response.text().await.map_err(|error| AttemptFailure {
            error: transport_error(&error),
            retry_after: None,
        })?;

        if !status.is_success() {
            return Err(AttemptFailure {
                error: NetError::from_status(status.as_u16(), &body),
                retry_after,
            });
        }

        serde_json::from_str(&body).map_err(|error| AttemptFailure {
            error: NetError {
                kind: NetErrorKind::Other,
                status: Some(status.as_u16()),
                message: format!("не удалось разобрать JSON ответа: {error}"),
            },
            retry_after: None,
        })
    }
}

/// A single failed attempt plus the wait the server asked for, if any.
struct AttemptFailure {
    error: NetError,
    retry_after: Option<Duration>,
}

impl NetError {
    fn from_status(status: u16, body: &str) -> Self {
        let mut message = short_body_message(body);
        if message.is_empty() {
            message = format!("ответ без описания (HTTP {status})");
        }
        Self {
            kind: classify_status(status),
            status: Some(status),
            message,
        }
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()
        .and_then(parse_retry_after_value)
}

fn transport_error(error: &reqwest::Error) -> NetError {
    let kind = if error.is_timeout() {
        NetErrorKind::Timeout
    } else if error.is_connect() || error.is_request() {
        NetErrorKind::Network
    } else {
        NetErrorKind::Other
    };
    NetError {
        kind,
        status: error.status().map(|status| status.as_u16()),
        message: error.to_string(),
    }
}

/// Pulls a short human-readable message out of an error body: an OpenAI-style
/// {"error":{"message":...}} first, then a plain string error, then the raw
/// (truncated) text. Never returns more than 300 characters.
fn short_body_message(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if let Some(message) = json_error_message(&value) {
            return truncate_chars(&message, 300);
        }
    }
    truncate_chars(trimmed, 300)
}

fn json_error_message(value: &Value) -> Option<String> {
    let field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };

    if let Some(error) = value.get("error") {
        if let Some(message) = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(message.to_string());
        }
        if let Some(code) = error
            .get("code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(code.to_string());
        }
        if let Some(message) = error
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(message.to_string());
        }
    }

    field("message")
        .or_else(|| field("detail"))
        .or_else(|| field("error_description"))
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// Never block unit tests: the retry path is only exercised by real requests.
async fn wait_before_retry(wait: Duration) {
    #[cfg(not(test))]
    {
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
    #[cfg(test)]
    {
        let _ = wait;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_status_codes_by_the_code_not_the_body() {
        assert_eq!(classify_status(200), NetErrorKind::Other);
        assert_eq!(classify_status(400), NetErrorKind::BadRequest);
        assert_eq!(classify_status(401), NetErrorKind::Auth);
        assert_eq!(classify_status(403), NetErrorKind::Forbidden);
        assert_eq!(classify_status(413), NetErrorKind::TooLarge);
        assert_eq!(classify_status(429), NetErrorKind::RateLimited);
        assert_eq!(classify_status(500), NetErrorKind::Server);
        assert_eq!(classify_status(503), NetErrorKind::Server);
        assert_eq!(classify_status(404), NetErrorKind::BadRequest);
        assert_eq!(classify_status(302), NetErrorKind::Other);
    }

    #[test]
    fn only_transient_failures_are_retryable() {
        assert!(is_retryable(&NetErrorKind::Timeout));
        assert!(is_retryable(&NetErrorKind::Network));
        assert!(is_retryable(&NetErrorKind::RateLimited));
        assert!(is_retryable(&NetErrorKind::Server));

        assert!(!is_retryable(&NetErrorKind::Auth));
        assert!(!is_retryable(&NetErrorKind::Forbidden));
        assert!(!is_retryable(&NetErrorKind::TooLarge));
        assert!(!is_retryable(&NetErrorKind::BadRequest));
        assert!(!is_retryable(&NetErrorKind::Other));
    }

    #[test]
    fn net_error_method_matches_free_function() {
        let error = NetError {
            kind: NetErrorKind::Timeout,
            status: None,
            message: "timed out".to_string(),
        };
        assert!(error.is_retryable());

        let error = NetError {
            kind: NetErrorKind::Auth,
            status: Some(401),
            message: "unauthorized".to_string(),
        };
        assert!(!error.is_retryable());
    }

    #[test]
    fn every_kind_has_an_actionable_russian_message() {
        let kinds = [
            NetErrorKind::Timeout,
            NetErrorKind::Auth,
            NetErrorKind::Forbidden,
            NetErrorKind::TooLarge,
            NetErrorKind::RateLimited,
            NetErrorKind::BadRequest,
            NetErrorKind::Server,
            NetErrorKind::Network,
            NetErrorKind::Other,
        ];
        for kind in kinds {
            let error = NetError {
                kind,
                status: None,
                message: String::new(),
            };
            let message = error.user_message();
            assert!(
                !message.trim().is_empty(),
                "empty user message for {kind:?}"
            );
            assert!(
                message
                    .chars()
                    .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
                "user message for {kind:?} is not Russian: {message}"
            );
        }

        let auth = NetError {
            kind: NetErrorKind::Auth,
            status: Some(401),
            message: "invalid api key".to_string(),
        };
        assert!(auth.user_message().starts_with("Неверный API-ключ"));
    }

    #[test]
    fn net_error_is_a_std_error() {
        fn takes_error(_: &dyn std::error::Error) {}
        let error = NetError {
            kind: NetErrorKind::Network,
            status: None,
            message: "connection refused".to_string(),
        };
        takes_error(&error);
        assert_eq!(error.to_string(), "connection refused");
    }

    #[test]
    fn config_presets_match_the_service_budgets() {
        let stt = NetConfig::stt();
        assert_eq!(stt.timeout, Duration::from_secs(120));
        assert_eq!(stt.proxy, ProxyMode::System);

        assert_eq!(NetConfig::chat().timeout, Duration::from_secs(20));
        assert_eq!(NetConfig::key_check().timeout, Duration::from_secs(20));
        assert_eq!(NetConfig::probe().timeout, Duration::from_secs(15));

        let default = NetConfig::default();
        assert_eq!(default.timeout, Duration::from_secs(20));
        assert_eq!(default.proxy, ProxyMode::System);
    }

    #[test]
    fn direct_proxy_config_builds_a_client() {
        let config = NetConfig {
            timeout: Duration::from_secs(5),
            proxy: ProxyMode::Direct,
        };
        let client = NetClient::new(config.clone()).expect("direct client must build");
        assert_eq!(client.config(), &config);
    }

    #[test]
    fn system_proxy_config_builds_a_client() {
        let config = NetConfig {
            timeout: Duration::from_secs(1),
            proxy: ProxyMode::System,
        };
        assert!(NetClient::new(config).is_ok());
    }

    #[test]
    fn net_client_is_clone_and_thread_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<NetClient>();

        let client = NetClient::new(NetConfig::chat()).expect("client must build");
        let clone = client.clone();
        assert_eq!(clone.config(), client.config());
    }

    #[test]
    fn retry_after_value_is_parsed_and_capped() {
        assert_eq!(parse_retry_after_value("2"), Some(Duration::from_secs(2)));
        assert_eq!(
            parse_retry_after_value("  1  "),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            parse_retry_after_value("42"),
            Some(MAX_RETRY_WAIT),
            "a hostile Retry-After must be capped"
        );
        assert_eq!(parse_retry_after_value("soon"), None);
        assert_eq!(parse_retry_after_value(""), None);
    }

    #[test]
    fn error_body_json_message_is_preferred() {
        assert_eq!(
            short_body_message(r#"{"error":{"message":"model not found"}}"#),
            "model not found"
        );
        assert_eq!(
            short_body_message(r#"{"error":"invalid request"}"#),
            "invalid request"
        );
        assert_eq!(
            short_body_message(r#"{"message":"rate limited"}"#),
            "rate limited"
        );
    }

    #[test]
    fn error_body_plain_text_is_truncated_to_300_chars() {
        let body = "x".repeat(1000);
        let message = short_body_message(&body);
        assert_eq!(message.chars().count(), 300);
        assert!(message.ends_with('…'));
        assert_eq!(short_body_message("  short  "), "short");
        assert_eq!(short_body_message(""), "");
    }

    #[test]
    fn status_errors_carry_the_status_and_the_short_message() {
        let error = NetError::from_status(401, r#"{"error":{"message":"bad key"}}"#);
        assert_eq!(error.kind, NetErrorKind::Auth);
        assert_eq!(error.status, Some(401));
        assert_eq!(error.message, "bad key");
        assert_eq!(error.to_string(), "HTTP 401: bad key");

        let error = NetError::from_status(503, "");
        assert_eq!(error.kind, NetErrorKind::Server);
        assert!(!error.message.is_empty());
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn configured_endpoint_cannot_redirect_private_payload() {
        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", origin.local_addr().unwrap());
        let location = format!("http://{}", destination.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = origin.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await.unwrap();
            stream.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        });
        let client = NetClient::new(NetConfig {
            timeout: Duration::from_secs(2),
            proxy: ProxyMode::Direct,
        })
        .unwrap();
        assert!(client
            .post_json(
                &url,
                "test-only",
                &serde_json::json!({"text":"local-only"}),
                0
            )
            .await
            .is_err());
        server.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), destination.accept())
                .await
                .is_err()
        );
    }
}
