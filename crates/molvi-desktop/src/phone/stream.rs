//! One explicitly paired microphone session. PCM never touches disk or a cloud STT path.
//! A fresh challenge binds the readiness reply to the current connection. Each
//! subsequent authenticated packet and ACK contains the expected sequence number.
use super::{open, random, seal, Exchange, LessSafeKey, Reply, OVERHEAD, REQUEST, RESPONSE};
use crate::SettingsWindow;
use anyhow::{anyhow, ensure, Context, Result};
use molvi_core::{caption_buffer::SpeechSegments, EngineChoice, EngineResolution, LocalEngine};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, watch},
    time::timeout,
};

pub(super) const START: u8 = 7;
const AUDIO: u8 = 8;
const END: u8 = 9;
const MAX_PCM: usize = 3200; // 100 ms of mono PCM16LE
const MAX_SAMPLES: usize = 15 * 60 * 16_000;
const IO_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) fn model(exchange: &Exchange) -> Result<LocalEngine> {
    let model = exchange
        .engine
        .as_ref()
        .as_ref()
        .context("Нет локального движка")?
        .for_model(exchange.settings.local_asr_model);
    let mut local = exchange.settings.clone();
    local.use_local_engine = true;
    ensure!(
        local.resolve_stt_engine(model.is_installed(), false)
            == EngineResolution::Ready(EngineChoice::Local),
        "Для микрофона телефона установите локальную модель в настройках распознавания"
    );
    Ok(model)
}

async fn read<S: AsyncRead + Unpin>(stream: &mut S, key: &LessSafeKey) -> Result<(u8, Vec<u8>)> {
    timeout(IO_TIMEOUT, async {
        let n = stream.read_u32().await? as usize;
        ensure!(
            (OVERHEAD..=OVERHEAD + 4 + MAX_PCM).contains(&n),
            "Некорректная длина аудиопакета"
        );
        let mut frame = vec![0; n];
        stream.read_exact(&mut frame).await?;
        let (kind, data) = open(key, REQUEST, &mut frame)?;
        Ok((kind, data.to_vec()))
    })
    .await
    .context("Телефон перестал передавать звук")?
}

async fn respond<S: AsyncWrite + Unpin>(
    stream: &mut S,
    key: &LessSafeKey,
    kind: u8,
    data: &[u8],
) -> Result<()> {
    timeout(
        IO_TIMEOUT,
        stream.write_all(&seal(key, random()?, RESPONSE, kind, data)?),
    )
    .await
    .context("Телефон не принимает ответ")??;
    Ok(())
}

async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    key: &LessSafeKey,
) -> Result<()> {
    let (kind, challenge) = read(stream, key).await?;
    ensure!(
        kind == START && challenge.len() == 16,
        "Выберите режим микрофона на телефоне"
    );
    respond(stream, key, START, &challenge).await
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    key: &LessSafeKey,
    stop: watch::Receiver<bool>,
    tx: mpsc::Sender<Vec<f32>>,
    progress: impl Fn(usize),
) -> Result<()> {
    let mut segments = SpeechSegments::new(4);
    let mut total = 0;
    let result = async {
        for seq in 0u32.. {
            let (kind, payload) = read(stream, key).await?;
            ensure!(
                payload.starts_with(&seq.to_be_bytes()),
                "Нарушена последовательность аудиопакетов"
            );
            let pcm = &payload[4..];
            if kind == AUDIO {
                ensure!(
                    !pcm.is_empty() && pcm.len() % 2 == 0 && pcm.len() <= MAX_PCM,
                    "Неверный формат аудио"
                );
                let values: Vec<_> = pcm
                    .chunks_exact(2)
                    .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
                    .collect();
                total += values.len();
                ensure!(total <= MAX_SAMPLES, "Достигнут предел сеанса");
                for phrase in segments.push(&values) {
                    tx.try_send(phrase).map_err(|_| {
                        anyhow!("Распознавание не успевает за микрофоном. Поток остановлен.")
                    })?;
                }
                if total / 16_000 != (total - values.len()) / 16_000 {
                    progress(total / 16_000);
                }
            } else {
                ensure!(
                    kind == END && pcm.is_empty(),
                    "Ожидается звук или остановка"
                );
            }
            let done = kind == END || *stop.borrow() || total >= MAX_SAMPLES;
            respond(
                stream,
                key,
                if done { END } else { AUDIO },
                &seq.to_be_bytes(),
            )
            .await?;
            if done {
                return Ok(());
            }
        }
        unreachable!()
    }
    .await;
    // On disconnect, keep only the authenticated, in-order audio accepted
    // before the fault. A bogus or partial frame never reaches this buffer.
    if let Some(tail) = segments.finish() {
        tx.send(tail).await.context("Распознавание остановлено")?;
    }
    result
}

pub(super) async fn serve(
    request: Exchange,
    listener: TcpListener,
    key: LessSafeKey,
    weak: slint::Weak<SettingsWindow>,
    generation: i32,
    stop: watch::Receiver<bool>,
) -> Result<Reply> {
    let engine = model(&request)?;
    let (mut client, address) = timeout(Duration::from_secs(300), listener.accept())
        .await
        .context("Время подключения истекло")??;
    drop(listener);
    ensure!(
        matches!(address.ip(),std::net::IpAddr::V4(a) if a.is_private()),
        "Только локальная сеть"
    );
    client.set_nodelay(true)?;
    handshake(&mut client, &key).await?;
    weak.upgrade_in_event_loop(move |ui| {
        if ui.get_phone_generation() == generation {
            ui.set_phone_code("".into());
            ui.set_phone_streaming(true);
            ui.set_phone_status("Микрофон телефона подключён. Жду речь…".into());
        }
    })?;
    let (tx, mut rx) = mpsc::channel(6);
    let input = async {
        let result = receive(&mut client, &key, stop, tx, |elapsed| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_phone_generation() == generation && !ui.get_phone_stopping() {
                    ui.set_phone_status(
                        format!(
                            "Микрофон телефона · {:02}:{:02} · локально",
                            elapsed / 60,
                            elapsed % 60
                        )
                        .into(),
                    );
                }
            });
        })
        .await;
        // Keep draining accepted audio on a broken transport. A recognition
        // error, in contrast, must immediately terminate the microphone stream.
        let failed = result.is_err();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if ui.get_phone_generation() == generation {
                ui.set_phone_stopping(true);
                ui.set_phone_status(
                    if failed {
                        "Связь прервана. Завершаю распознавание полученных фраз…"
                    } else {
                        "Микрофон остановлен. Завершаю распознавание…"
                    }
                    .into(),
                );
            }
        });
        Ok::<_, anyhow::Error>(result)
    };
    let recognition = async {
        let mut text = String::new();
        while let Some(phrase) = rx.recv().await {
            if !molvi_core::audio::has_audio_signal(&phrase) {
                continue;
            }
            let phrase = crate::coordinator::local_transcribe(
                Some(engine.clone()),
                phrase,
                &request.settings,
            )
            .await?;
            let phrase = phrase.trim();
            if phrase.is_empty() {
                continue;
            }
            ensure!(
                text.len() + phrase.len() < 256 * 1024,
                "Превышен размер текста"
            );
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(phrase);
            let current = text.clone();
            weak.upgrade_in_event_loop(move |ui| {
                if ui.get_phone_generation() == generation {
                    ui.set_phone_received(current.into());
                }
            })?;
        }
        Ok::<String, anyhow::Error>(text)
    };
    let result = timeout(Duration::from_secs(15 * 60 + 120), async {
        tokio::try_join!(input, recognition)
    })
    .await
    .context("Время сеанса истекло")?;
    let result = result.and_then(|(transport,text)| {
        transport.context("Связь прервана. Полученная часть текста осталась на ПК. Для продолжения создайте новый код.")?;
        ensure!(!text.is_empty(), "Не удалось распознать речь");
        Ok(text)
    });
    let text = match result {
        Ok(text) => text,
        Err(err) => {
            let _ = respond(
                &mut client,
                &key,
                255,
                "Поток остановлен. Проверьте сообщение на ПК".as_bytes(),
            )
            .await;
            return Err(err);
        }
    };
    let mut status = "Микрофон отключён. Проверьте распознанный текст.".to_owned();
    if respond(
        &mut client,
        &key,
        0,
        "Распознавание завершено на ПК".as_bytes(),
    )
    .await
    .is_err()
    {
        status.push_str(" Телефон не получил подтверждение.");
    }
    Ok(Reply {
        received: text,
        status,
        ..Reply::default()
    })
}

#[cfg(test)]
mod tests {
    use super::super::key;
    use super::*;
    use tokio::io::DuplexStream;

    async fn ack(io: &mut DuplexStream, cipher: &LessSafeKey, expected: u8, payload: &[u8]) {
        let mut bytes = vec![0; io.read_u32().await.unwrap() as usize];
        io.read_exact(&mut bytes).await.unwrap();
        assert_eq!(
            open(cipher, RESPONSE, &mut bytes).unwrap(),
            (expected, payload)
        );
    }

    #[tokio::test]
    async fn protected_duplex_stream_produces_phrases_before_stop_and_flushes_tail() {
        let (mut pc, mut android) = tokio::io::duplex(8192);
        let cipher = key(&[4; 16]);
        let (_stop, receiver) = watch::channel(false);
        let (tx, mut rx) = mpsc::channel(6);
        let server = async {
            handshake(&mut pc, &cipher).await.unwrap();
            receive(&mut pc, &cipher, receiver, tx, |_| {})
                .await
                .unwrap();
        };
        let phone = async {
            let hello = [42; 16];
            android
                .write_all(&seal(&cipher, random().unwrap(), REQUEST, START, &hello).unwrap())
                .await
                .unwrap();
            ack(&mut android, &cipher, START, &hello).await;
            for seq in 0u32..19 {
                let mut data = seq.to_be_bytes().to_vec();
                let kind = if seq == 18 { END } else { AUDIO };
                if kind == AUDIO {
                    let sample: i16 = if (10..14).contains(&seq) { 0 } else { 16384 };
                    data.extend(sample.to_le_bytes().repeat(1600));
                }
                android
                    .write_all(&seal(&cipher, random().unwrap(), REQUEST, kind, &data).unwrap())
                    .await
                    .unwrap();
                ack(&mut android, &cipher, kind, &seq.to_be_bytes()).await;
                if seq == 13 {
                    let phrase = rx.try_recv().unwrap();
                    assert_eq!(phrase.len(), 22_400);
                    assert_eq!(phrase[0], 0.5);
                }
            }
            assert_eq!(rx.recv().await.unwrap().len(), 6400);
        };
        tokio::join!(server, phone);
    }

    #[tokio::test]
    async fn rejects_sequence_gaps_and_malformed_pcm() {
        for data in [
            vec![0, 0, 0, 1, 1, 1],
            vec![0, 0, 0, 0, 1],
            vec![0, 0, 0, 0],
            vec![0; 3206],
        ] {
            let (mut pc, mut android) = tokio::io::duplex(8192);
            let cipher = key(&[9; 16]);
            let (tx, _rx) = mpsc::channel(2);
            android
                .write_all(&seal(&cipher, random().unwrap(), REQUEST, AUDIO, &data).unwrap())
                .await
                .unwrap();
            assert!(
                receive(&mut pc, &cipher, watch::channel(false).1, tx, |_| {})
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn broken_connection_flushes_only_authenticated_pcm() {
        let (mut pc, mut android) = tokio::io::duplex(8192);
        let cipher = key(&[6; 16]);
        let (tx, mut rx) = mpsc::channel(2);
        let mut payload = 0u32.to_be_bytes().to_vec();
        payload.extend(8192i16.to_le_bytes().repeat(1600));
        android
            .write_all(&seal(&cipher, random().unwrap(), REQUEST, AUDIO, &payload).unwrap())
            .await
            .unwrap();
        android.write_all(&[0, 0, 0, 64, 1, 2, 3]).await.unwrap();
        android.shutdown().await.unwrap();
        assert!(
            receive(&mut pc, &cipher, watch::channel(false).1, tx, |_| {})
                .await
                .is_err()
        );
        assert_eq!(rx.recv().await.unwrap(), vec![0.25; 1600]);
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn pc_stop_acknowledges_and_releases_sender() {
        let (mut pc, mut android) = tokio::io::duplex(8192);
        let cipher = key(&[5; 16]);
        let (tx, _rx) = mpsc::channel(2);
        let (stop, receiver) = watch::channel(false);
        stop.send_replace(true);
        android
            .write_all(
                &seal(
                    &cipher,
                    random().unwrap(),
                    REQUEST,
                    AUDIO,
                    &[0, 0, 0, 0, 42, 42],
                )
                .unwrap(),
            )
            .await
            .unwrap();
        receive(&mut pc, &cipher, receiver, tx, |_| {})
            .await
            .unwrap();
        ack(&mut android, &cipher, END, &[0; 4]).await;
    }
}
