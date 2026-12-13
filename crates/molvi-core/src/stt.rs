//! Speech-to-text engine abstraction, WAV encoder, and Groq Whisper client.

use crate::net::{NetClient, NetConfig, NetError};
use anyhow::{anyhow, Result};
use reqwest::multipart::{Form, Part};
use serde_json::Value;

const TRANSCRIPTIONS_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const TRANSLATIONS_URL: &str = "https://api.groq.com/openai/v1/audio/translations";

pub trait SttEngine: Send + Sync {
    fn name(&self) -> &str;
}

/// Encodes 16kHz mono float32 audio samples into a standard 16-bit PCM WAV byte buffer
pub fn encode_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    let num_samples = samples.len() as u32;
    let byte_rate = sample_rate * 2; // 16-bit mono = 2 bytes per sample
    let data_chunk_size = num_samples * 2;
    let riff_chunk_size = 36 + data_chunk_size;

    // RIFF Header
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    // "fmt " Subchunk
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // Subchunk1Size (16 for PCM)
    wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat (1 = PCM)
    wav.extend_from_slice(&1u16.to_le_bytes()); // NumChannels (1 = Mono)
    wav.extend_from_slice(&sample_rate.to_le_bytes()); // SampleRate
    wav.extend_from_slice(&byte_rate.to_le_bytes()); // ByteRate
    wav.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign
    wav.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample

    // "data" Subchunk
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_chunk_size.to_le_bytes());

    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0) as i16;
        wav.extend_from_slice(&pcm.to_le_bytes());
    }

    wav
}

/// Groq Whisper client sharing the app-wide HTTP policy: one client with the 120 s
/// speech-recognition budget, JSON error bodies mapped to typed errors with actionable
/// Russian text for the UI.
pub struct GroqWhisperClient {
    /// Built once per client; an initialization failure is reported when a request is
    /// made instead of panicking in the constructor.
    net: Result<NetClient, String>,
    api_key: String,
    model: String,
    transcriptions_url: String,
    translations_url: String,
}

impl GroqWhisperClient {
    pub fn with_net_config(mut self, config: NetConfig) -> Self {
        self.net = NetClient::new(config).map_err(|error| format!("{error:#}"));
        self
    }

    pub fn new(api_key: String) -> Self {
        Self {
            net: NetClient::new(NetConfig::stt()).map_err(|error| format!("{error:#}")),
            api_key,
            model: "whisper-large-v3-turbo".to_string(),
            transcriptions_url: TRANSCRIPTIONS_URL.into(),
            translations_url: TRANSLATIONS_URL.into(),
        }
    }

    pub fn with_model(mut self, model: String) -> Self {
        self.model = model;
        self
    }

    pub fn with_endpoint(mut self, endpoint: &str) -> Result<Self> {
        let endpoint = crate::provider::Endpoint::parse(endpoint)?;
        self.transcriptions_url = format!("{}/audio/transcriptions", endpoint.url);
        self.translations_url = format!("{}/audio/translations", endpoint.url);
        Ok(self)
    }

    pub async fn transcribe(
        &self,
        wav_bytes: Vec<u8>,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<String> {
        self.transcribe_parts(&self.transcriptions_url, wav_bytes, language, prompt)
            .await
    }

    pub async fn translate_to_english(
        &self,
        wav_bytes: Vec<u8>,
        prompt: Option<&str>,
    ) -> Result<String> {
        self.transcribe_parts(&self.translations_url, wav_bytes, None, prompt)
            .await
    }

    async fn transcribe_parts(
        &self,
        url: &str,
        wav: Vec<u8>,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<String> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        let net = self.net_client()?;
        let mut pending = std::collections::VecDeque::from([(wav, 0u8)]);
        let mut text = Vec::new();
        while let Some((wav, depth)) = pending.pop_front() {
            let form = self.build_form(wav.clone(), language, prompt)?;
            match tokio::time::timeout_at(deadline, net.post_multipart(url, &self.api_key, form, 0))
                .await
                .map_err(|_| anyhow!("Распознавание превысило общий таймаут 120 секунд"))?
            {
                Ok(value) => text.push(extract_text(&value)?),
                Err(error) if error.status == Some(413) && depth < 8 => {
                    let Some((left, right)) = split_pcm_wav(&wav) else {
                        return Err(map_net_error("STT API", error));
                    };
                    // Depth-first, left before right: output order matches the recording.
                    pending.push_front((right, depth + 1));
                    pending.push_front((left, depth + 1));
                }
                Err(error) => return Err(map_net_error("STT API", error)),
            }
        }
        Ok(text
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "))
    }

    fn build_form(
        &self,
        wav_bytes: Vec<u8>,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<Form> {
        let file_part = Part::bytes(wav_bytes)
            .file_name("audio.wav")
            .mime_str("audio/wav")?;

        let mut form = Form::new()
            .part("file", file_part)
            .text("model", self.model.clone())
            .text("response_format", "json");

        if let Some(lang) = language {
            form = form.text("language", lang.to_string());
        }

        if let Some(p) = prompt {
            if !p.is_empty() {
                form = form.text("prompt", p.to_string());
            }
        }

        Ok(form)
    }

    fn net_client(&self) -> Result<&NetClient> {
        self.net
            .as_ref()
            .map_err(|message| anyhow!("HTTP-клиент недоступен: {message}"))
    }
}

/// Only split our canonical PCM WAV; arbitrary formats must not be corrupted.
fn split_pcm_wav(wav: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if wav.len() < 44
        || &wav[..4] != b"RIFF"
        || &wav[8..16] != b"WAVEfmt "
        || &wav[36..40] != b"data"
        || wav[20..24] != [1, 0, 1, 0]
        || wav[32..36] != [2, 0, 16, 0]
    {
        return None;
    }
    let rate = u32::from_le_bytes(wav[24..28].try_into().ok()?);
    let length = u32::from_le_bytes(wav[40..44].try_into().ok()?) as usize;
    if rate == 0
        || length != wav.len() - 44
        || !length.is_multiple_of(2)
        || length < rate as usize * 4
    {
        return None;
    }
    let middle = (length / 4) * 2;
    let make = |pcm: &[u8]| {
        let mut part = wav[..44].to_vec();
        part[4..8].copy_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        part[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
        part.extend_from_slice(pcm);
        part
    };
    Some((make(&wav[44..44 + middle]), make(&wav[44 + middle..])))
}

fn extract_text(value: &Value) -> Result<String> {
    value
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.trim().to_string())
        .ok_or_else(|| anyhow!("Groq response did not contain text"))
}

/// Turns a typed network failure into an anyhow error whose top-level Display is the
/// actionable Russian sentence (the UI prints exactly that), with the technical
/// provider detail kept in the error chain for logs and `{:#}`.
fn map_net_error(api: &str, error: NetError) -> anyhow::Error {
    let technical = match error.status {
        Some(status) => format!("{api} error (HTTP {status}): {}", error.message),
        None => format!("{api} error: {}", error.message),
    };
    anyhow!("{technical}").context(error.user_message())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn payload_too_large_retries_halves_in_order() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut sizes = Vec::new();
            for (status, body) in [
                ("413 Payload Too Large", "{}"),
                ("200 OK", r#"{"text":"first"}"#),
                ("200 OK", r#"{"text":"second"}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                loop {
                    let mut block = [0; 8192];
                    let n = stream.read(&mut block).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&block[..n]);
                    if let Some(end) = request.windows(4).position(|x| x == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length: usize = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let riff = request.windows(4).position(|x| x == b"RIFF").unwrap();
                sizes.push(u32::from_le_bytes(
                    request[riff + 40..riff + 44].try_into().unwrap(),
                ));
                write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            sizes
        });
        let mut config = NetConfig::stt();
        config.proxy = crate::net::ProxyMode::Direct;
        let text = GroqWhisperClient::new("synthetic".into())
            .with_endpoint(&format!("http://{address}/v1"))
            .unwrap()
            .with_net_config(config)
            .transcribe(encode_wav(&vec![0.0; 64000], 16000), None, None)
            .await
            .unwrap();
        assert_eq!(text, "first second");
        assert_eq!(server.join().unwrap(), vec![128000, 64000, 64000]);
    }

    #[test]
    fn splitting_preserves_every_pcm_byte_and_order() {
        let wav = encode_wav(
            &(0..64001)
                .map(|i| (i % 101) as f32 / 101.0)
                .collect::<Vec<_>>(),
            16000,
        );
        let (a, b) = split_pcm_wav(&wav).unwrap();
        assert_eq!([&a[44..], &b[44..]].concat(), wav[44..]);
        assert_eq!(
            u32::from_le_bytes(a[40..44].try_into().unwrap()) as usize,
            a.len() - 44
        );
        assert!(split_pcm_wav(&encode_wav(&[0.0; 100], 16000)).is_none());
        let mut invalid = wav;
        invalid[20] = 3;
        assert!(split_pcm_wav(&invalid).is_none());
    }
    #[tokio::test]
    async fn custom_endpoint_receives_selected_model_and_synthetic_audio() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            loop {
                let mut block = [0; 4096];
                let count = stream.read(&mut block).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&block[..count]);
                if let Some(end) = request.windows(4).position(|x| x == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                    let length: usize = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let body = r#"{"text":"synthetic result"}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            request
        });
        let mut config = NetConfig::stt();
        config.proxy = crate::net::ProxyMode::Direct;
        let result = GroqWhisperClient::new("synthetic-key".into())
            .with_endpoint(&format!("http://{address}/custom/v1"))
            .unwrap()
            .with_model("selected-model".into())
            .with_net_config(config)
            .transcribe(encode_wav(&[0.0; 100], 16000), Some("ru"), None)
            .await
            .unwrap();
        assert_eq!(result, "synthetic result");
        let request = server.join().unwrap();
        let text = String::from_utf8_lossy(&request);
        assert!(text.starts_with("POST /custom/v1/audio/transcriptions "));
        assert!(text.contains("selected-model"));
        assert!(text.contains("RIFF"));
    }
    use super::*;

    #[test]
    fn builds_a_client_without_network() {
        let client = GroqWhisperClient::new("test-key".to_string());
        assert_eq!(client.api_key, "test-key");
        assert_eq!(client.model, "whisper-large-v3-turbo");

        let client = client.with_model("whisper-large-v3".to_string());
        assert_eq!(client.model, "whisper-large-v3");
    }

    #[test]
    fn extracts_and_trims_the_text_field() {
        let value: Value = serde_json::from_str("{\"text\":\"  привет  \"}").unwrap();
        assert_eq!(extract_text(&value).unwrap(), "привет");
    }

    #[test]
    fn missing_text_field_is_an_error() {
        let value: Value = serde_json::from_str("{\"language\":\"ru\"}").unwrap();
        let error = extract_text(&value).unwrap_err();
        assert!(error.to_string().contains("did not contain text"));
    }

    #[test]
    fn encode_wav_writes_a_valid_riff_header() {
        let wav = encode_wav(&[0.0, 0.5, -0.5], 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + 3 * 2);
    }
}
