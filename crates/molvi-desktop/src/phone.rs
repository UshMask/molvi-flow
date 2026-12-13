//! User-initiated one-shot transfer to/from Android. No listener on startup.
//! Only the selected payload may cross the boundary. Never send provider settings,
//! insert incoming content, or apply a remote profile automatically.
mod stream;
use crate::SettingsWindow;
use anyhow::{anyhow, ensure, Context, Result};
use molvi_core::{
    dictionary::DictionaryEntry, scenario::Scenario, HistoryStore, LocalEngine, Settings,
};
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    io::Write,
    net::Ipv4Addr,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const REQUEST: &[u8] = b"molviflow/1/request";
const RESPONSE: &[u8] = b"molviflow/1/response";
const MAX: usize = 16 * 1024 * 1024;
const MAX_WAV: usize = 44 + 120 * 32000;
const OVERHEAD: usize = 12 + 1 + 16;

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("Ошибка генерации ключа"))?;
    Ok(bytes)
}
fn key(secret: &[u8; 16]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&aead::AES_128_GCM, secret).expect("AES-128 key size"))
}

fn seal(
    key: &LessSafeKey,
    nonce: [u8; 12],
    aad: &[u8],
    kind: u8,
    payload: &[u8],
) -> Result<Vec<u8>> {
    ensure!(payload.len() <= MAX, "Превышен размер пакета");
    let mut frame = Vec::with_capacity(payload.len() + OVERHEAD + 4);
    frame.extend_from_slice(&((payload.len() + OVERHEAD) as u32).to_be_bytes());
    frame.extend_from_slice(&nonce);
    frame.push(kind);
    frame.extend_from_slice(payload);
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut frame[16..],
        )
        .map_err(|_| anyhow!("Ошибка шифрования"))?;
    frame.extend_from_slice(tag.as_ref());
    Ok(frame)
}
fn open<'a>(key: &LessSafeKey, aad: &[u8], frame: &'a mut [u8]) -> Result<(u8, &'a [u8])> {
    ensure!(
        (OVERHEAD..=MAX + OVERHEAD).contains(&frame.len()),
        "Некорректный размер пакета"
    );
    let (nonce, body) = frame.split_at_mut(12);
    let data = key
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).unwrap(),
            Aad::from(aad),
            body,
        )
        .map_err(|_| anyhow!("Проверьте код подключения"))?;
    Ok((data[0], &data[1..]))
}
fn samples(bytes: &[u8]) -> Result<Vec<f32>> {
    let template = molvi_core::encode_wav(&[], 16000);
    ensure!(
        (44 + 8000..=MAX_WAV).contains(&bytes.len())
            && bytes.len().is_multiple_of(2)
            && bytes[..4] == template[..4]
            && bytes[8..40] == template[8..40]
            && bytes[4..8] == ((bytes.len() - 8) as u32).to_le_bytes()
            && bytes[40..44] == ((bytes.len() - 44) as u32).to_le_bytes(),
        "Нужен WAV PCM16, моно, 16 кГц, от 0,25 до 120 с"
    );
    Ok(bytes[44..]
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
        .collect())
}
fn dictionary(bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(bytes.len() <= 2_000_000, "Максимум 2 МБ");
    let entries: Vec<DictionaryEntry> = serde_json::from_slice(bytes)?;
    ensure!(entries.len() <= 5000, "Максимум 5000 записей");
    for e in &entries {
        e.validate()?;
    }
    Ok(serde_json::to_vec(&entries)?)
}
struct Exchange {
    kind: u8,
    settings: Settings,
    store: Arc<HistoryStore>,
    engine: Arc<Option<LocalEngine>>,
}

#[derive(Default)]
struct Reply {
    kind: u8,
    payload: Vec<u8>,
    received: String,
    status: String,
}
impl Exchange {
    async fn process(&self, kind: u8, bytes: &[u8]) -> Result<Reply> {
        ensure!(kind == self.kind, "Неверный тип операции");
        let mut reply = Reply::default();
        match kind {
            1 => {
                ensure!(bytes.len() <= 256 * 1024, "Максимум 256 КБ");
                reply.received = std::str::from_utf8(bytes)?.to_owned();
            }
            2 => {
                let audio = samples(bytes)?;
                let model = self
                    .engine
                    .as_ref()
                    .as_ref()
                    .context("Нет локального движка")?
                    .for_model(self.settings.local_asr_model);
                ensure!(model.is_installed(), "Установите локальную модель");
                reply.received =
                    crate::coordinator::local_transcribe(Some(model), audio, &self.settings)
                        .await?;
            }
            3 | 4 => {
                let (name, data) = if kind == 3 {
                    ("dictionary", dictionary(bytes)?)
                } else {
                    (
                        "scenario",
                        Scenario::from_json(std::str::from_utf8(bytes)?)?
                            .to_json()?
                            .into_bytes(),
                    )
                };
                let suffix = u64::from_le_bytes(random()?);
                let path = crate::dirs_next().join(format!("Molvi-{name}-{suffix:x}.json"));
                let mut file = std::fs::File::create_new(&path)?;
                file.write_all(&data)?;
                file.sync_all()?;
                reply.status = format!("Для ручного импорта сохранён файл {}", path.display());
            }
            5 | 6 => {
                ensure!(bytes.is_empty(), "Ожидался пустой запрос");
                reply.kind = kind - 2;
                reply.payload = if kind == 5 {
                    dictionary(&serde_json::to_vec(&self.store.dictionary_entries()?)?)?
                } else {
                    self.store
                        .scenarios()?
                        .into_iter()
                        .find(|s| s.id == self.settings.active_scenario)
                        .context("Выберите сценарий на ПК")?
                        .to_json()?
                        .into_bytes()
                };
                reply.status = "Данные переданы на телефон".into();
            }
            _ => anyhow::bail!("Неизвестный тип данных"),
        }
        if kind <= 2 {
            ensure!(
                !reply.received.trim().is_empty() && !reply.received.contains('\0'),
                "Нет текста"
            );
            reply.status = "Результат получен. Проверьте текст ниже.".into();
        }
        if reply.kind == 0 {
            reply.payload = "Получено на ПК".as_bytes().into();
        }
        Ok(reply)
    }

    async fn serve(&self, listener: TcpListener, key: LessSafeKey) -> Result<Reply> {
        let (mut client, address) = listener.accept().await?;
        drop(listener);
        ensure!(
            matches!(address.ip(),std::net::IpAddr::V4(a) if a.is_private() || a.is_loopback()),
            "Только локальная сеть"
        );
        let mut frame = timeout(Duration::from_secs(30), read_frame(&mut client)).await??;
        let (kind, payload) = open(&key, REQUEST, &mut frame)?;
        let result = self.process(kind, payload).await;
        let response = match &result {
            Ok(reply) => seal(&key, random()?, RESPONSE, reply.kind, &reply.payload)?,
            Err(_) => seal(
                &key,
                random()?,
                RESPONSE,
                255,
                "Проверьте режим и сообщение на ПК".as_bytes(),
            )?,
        };
        let written = timeout(Duration::from_secs(5), client.write_all(&response)).await;
        let mut reply = result?;
        if !matches!(written, Ok(Ok(()))) {
            if kind >= 5 {
                anyhow::bail!("Не удалось передать файл")
            }
            reply.status.push_str(" Телефон не получил подтверждение.");
        }
        Ok(reply)
    }
}

async fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let n = stream.read_u32().await? as usize;
    ensure!(
        (OVERHEAD..=MAX_WAV + OVERHEAD).contains(&n),
        "Неверный размер пакета"
    );
    let mut frame = vec![0; n];
    stream.read_exact(&mut frame).await?;
    Ok(frame)
}

// Ask Windows for a local route. UDP connect selects a source address without sending packets.
fn suggested_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 168, 1, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if ip.is_private() => Some(ip),
        _ => None,
    }
}

pub fn connect(
    ui: &SettingsWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
    engine: Arc<Option<LocalEngine>>,
) {
    let job = Rc::new(RefCell::new(None::<tokio::task::JoinHandle<()>>));
    let stop = RefCell::new(None::<tokio::sync::watch::Sender<bool>>);
    let weak = ui.as_weak();
    ui.on_phone_detect(move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_phone_address().is_empty() {
                if let Some(ip) = suggested_address() {
                    ui.set_phone_address(ip.to_string().into());
                }
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_phone_transfer(move || {
        let Some(ui)=weak.upgrade() else {return};
        if ui.get_phone_streaming() && !ui.get_phone_stopping() {
            if let Some(stop) = stop.borrow_mut().take() {
                stop.send_replace(true);
                ui.set_phone_stopping(true);
                ui.set_phone_status("Останавливаю микрофон и завершаю распознавание…".into());
                return;
            }
        }
        if let Some(task)=job.borrow_mut().take(){task.abort();}
        stop.borrow_mut().take();
        ui.set_phone_streaming(false);
        ui.set_phone_stopping(false);
        ui.set_phone_code("".into());
        ui.set_phone_generation(ui.get_phone_generation().wrapping_add(1));
        if ui.get_phone_running() {
            ui.set_phone_running(false);
            ui.set_phone_status("Обмен остановлен".into());
            return;
        }
        let Ok(ip)=ui.get_phone_address().trim().parse::<Ipv4Addr>() else {
            ui.set_phone_status("Введите IPv4 компьютера в домашней сети".into()); return;
        };
        if !ip.is_private(){ui.set_phone_status("Выберите частный адрес домашней сети".into());return;}
        let kind=(ui.get_phone_kind()+1) as u8;
        if matches!(kind,5|6) && !crate::retention::confirm(if kind==5 {
            "Разрешить передачу всего структурированного словаря устройству с одноразовым кодом?"
        } else {"Передать активный сценарий устройству с одноразовым кодом?"}) {return}
        let request=Exchange{kind, settings:state.lock().unwrap().clone(),store:store.clone(),engine:engine.clone()};
        if matches!(kind,1|2|stream::START) && !ui.get_phone_received().is_empty() {
                ui.set_phone_status("Сначала перенесите или очистите предыдущий текст с телефона.".into());
                return;
        }
        if kind == stream::START {
            if let Err(err) = stream::model(&request) {
                ui.set_phone_status(err.to_string().into());
                return;
            }
        }
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        if kind == stream::START { *stop.borrow_mut() = Some(stop_tx); }
        let generation=ui.get_phone_generation();
        ui.set_phone_running(true);
        ui.set_phone_status("Открываю подключение…".into());
        let weak=weak.clone();
        let task=tokio::spawn(async move {
            let result=async {
                let listener=TcpListener::bind((ip,0)).await?;
                let secret=random::<16>()?;
                let hex=secret.iter().map(|b|format!("{b:02x}")).collect::<String>();
                let code=format!("{}/{hex}",listener.local_addr()?);
                let prompt=weak.clone();
                let _=slint::invoke_from_event_loop(move || {
                    if let Some(ui)=prompt.upgrade().filter(|ui|ui.get_phone_generation()==generation) {
                        ui.set_phone_code(code.into());
                        ui.set_phone_status("Введите код на телефоне. Доступ на один обмен, до 5 минут.".into());
                    }
                });
                if kind == stream::START {
                    stream::serve(request, listener, key(&secret), weak.clone(), generation, stop_rx).await
                } else {
                    timeout(Duration::from_secs(300), request.serve(listener,key(&secret))).await.context("Время подключения истекло")?
                }
            }.await;
            let _=slint::invoke_from_event_loop(move || {
                let Some(ui)=weak.upgrade().filter(|ui|ui.get_phone_generation()==generation) else {return};
                ui.set_phone_code("".into());
                ui.set_phone_running(false);
                ui.set_phone_streaming(false);
                ui.set_phone_stopping(false);
                match result {
                    Ok(reply)=>{
                        if !reply.received.is_empty(){ui.set_phone_received(reply.received.into());}
                        ui.set_phone_status(reply.status.into());
                    }
                    Err(e)=>ui.set_phone_status(e.to_string().into()),
                }
            });
        });
        *job.borrow_mut()=Some(task);
    });
    let weak = ui.as_weak();
    ui.on_phone_accept(move || {
        if let Some(ui) = weak.upgrade() {
            if ui.get_phone_running() || ui.get_phone_received().is_empty() {
                return;
            }
            crate::recovery::remember(
                &ui.get_phone_received(),
                "С телефона",
                crate::recovery::Delivery::Complete,
                "",
                false,
            );
            ui.set_phone_received("".into());
            ui.set_active_tab(9);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }
    #[test]
    fn phone_wire_matches_android_vectors_and_rejects_changes() {
        let session = key(&std::array::from_fn(|i| i as u8));
        let mut frame=bytes("00000029101112131415161718191A1BC5FE9C7E8F9F0E3FA50DE824453EAFDC346533683114E908A0CCB27704");
        let (kind, data) = open(&session, REQUEST, &mut frame.clone()[4..])
            .map(|(k, p)| (k, p.to_vec()))
            .unwrap();
        assert_eq!((kind, data), (1, "Привет".as_bytes().to_vec()));
        assert!(open(&session, RESPONSE, &mut frame.clone()[4..]).is_err());
        frame[17] ^= 1;
        assert!(open(&session, REQUEST, &mut frame[4..]).is_err());
        assert_eq!(
            seal(
                &session,
                std::array::from_fn(|i| 28 + i as u8),
                RESPONSE,
                0,
                b"OK"
            )
            .unwrap(),
            bytes("0000001F1C1D1E1F202122232425262759A6554A61990D5AB7EFC9374758F1E8FE8CF1")
        );
    }
    #[test]
    fn wav_requires_the_phone_format() {
        let wav = molvi_core::encode_wav(&[0.5; 4000], 16000);
        assert_eq!(samples(&wav).unwrap().len(), 4000);
        assert!(samples(&wav[1..]).is_err());
        assert!(samples(&molvi_core::encode_wav(&[0.5; 4000], 44100)).is_err());
        assert!(samples(&[0; 44]).is_err());
    }
    #[tokio::test]
    async fn encrypted_local_roundtrip_no_side_effects() {
        let exchange = Exchange {
            kind: 1,
            settings: Settings::default(),
            store: Arc::new(HistoryStore::open_in_memory().unwrap()),
            engine: Arc::new(None),
        };
        assert!(exchange.process(5, &[]).await.is_err());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let secret = random().unwrap();
        let peer = async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket
                .write_all(
                    &seal(
                        &key(&secret),
                        random().unwrap(),
                        REQUEST,
                        1,
                        "тест".as_bytes(),
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
            let mut response = read_frame(&mut socket).await.unwrap();
            assert_eq!(open(&key(&secret), RESPONSE, &mut response).unwrap().0, 0);
        };
        let (reply, ()) = tokio::join!(exchange.serve(listener, key(&secret)), peer);
        assert_eq!(reply.unwrap().received, "тест");
        assert_eq!(exchange.store.history_count().unwrap(), 0);
    }
}
