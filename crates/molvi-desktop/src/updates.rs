//! Opt-in, signed, Windows x64 executable channel. Automatic checks never install.
use crate::{retention, SettingsWindow};
use anyhow::{anyhow, ensure, Context, Result};
use molvi_core::{provider::Endpoint, session::SessionCoordinator, NetClient, Settings};
use ring::{digest, signature};
use slint::ComponentHandle;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
};

const MAX_EXE: usize = 128 * 1024 * 1024;
const VERSION: &str = env!("CARGO_PKG_VERSION");
type Prefs = Arc<Mutex<Settings>>;

fn hex<const N: usize>(s: &str) -> Result<[u8; N]> {
    ensure!(
        s.len() == 2 * N && s.is_ascii(),
        "Неверная длина ключа или подписи"
    );
    let mut bytes = [0; N];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .context("Неверная запись ключа или подписи")?;
    }
    Ok(bytes)
}
fn version(raw: &str) -> Result<[u32; 3]> {
    let mut parts = raw.split('.');
    let mut values = [0; 3];
    for v in &mut values {
        let part = parts.next().context("Неполная версия")?;
        *v = part.parse().context("Неверная версия")?;
        ensure!(v.to_string() == part, "Неверная версия");
    }
    ensure!(parts.next().is_none(), "Неверная версия");
    Ok(values)
}

struct Release {
    label: String,
    size: usize,
    sha: [u8; 32],
}
impl Release {
    fn parse(bytes: &[u8], key: &str) -> Result<Self> {
        let json: serde_json::Value =
            serde_json::from_slice(bytes).context("Ошибка чтения latest.json")?;
        let label = json["version"].as_str().context("Нет версии")?;
        version(label)?;
        let size = usize::try_from(json["size"].as_u64().context("Не указан размер")?)?;
        ensure!(
            (2..=MAX_EXE).contains(&size),
            "Недопустимый размер обновления"
        );
        let hash = json["sha256"].as_str().context("Нет SHA-256")?;
        let sha = hex::<32>(hash)?;
        let sign = hex::<64>(json["signature"].as_str().context("Нет подписи")?)?;
        let msg = format!("molviflow-windows-x64-v1\n{label}\n{size}\n{hash}\n");
        signature::UnparsedPublicKey::new(&signature::ED25519, hex::<32>(key)?)
            .verify(msg.as_bytes(), &sign)
            .map_err(|_| anyhow!("Подпись издателя не подтверждена"))?;
        Ok(Self {
            label: label.into(),
            size,
            sha,
        })
    }
    fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() == self.size
                && bytes.starts_with(b"MZ")
                && digest::digest(&digest::SHA256, bytes).as_ref() == self.sha,
            "Файл не совпадает с подписанным обновлением"
        );
        Ok(())
    }
}

const OFFICIAL_CHANNEL: &str = "https://ushmask.github.io/molvi-flow/updates";
const OFFICIAL_KEY: &str = include_str!("update-public.hex");

// Empty fields select the built-in pair. Never mix a custom server with
// a missing key, or fall back to the public server after a custom error.
fn source<'a>(channel: &'a str, key: &'a str) -> (&'a str, &'a str) {
    if channel.is_empty() && key.is_empty() {
        (OFFICIAL_CHANNEL, OFFICIAL_KEY.trim())
    } else {
        (channel, key)
    }
}

pub fn validate(channel: &str, key: &str) -> Result<()> {
    let (channel, key) = source(channel, key);
    ensure!(
        !channel.is_empty() && !key.is_empty(),
        "Укажите канал обновлений и открытый ключ издателя"
    );
    hex::<32>(key)?;
    if channel.starts_with("https://") {
        Endpoint::parse(channel)?;
    } else {
        ensure!(
            Path::new(channel).is_absolute() && !channel.starts_with(['\\', '/']),
            "Нужен адрес HTTPS или папка на локальном диске"
        );
    }
    Ok(())
}

async fn read(settings: &Settings, name: &str, limit: usize) -> Result<Vec<u8>> {
    let (channel, _) = source(&settings.update_channel, &settings.update_public_key);
    if channel.starts_with("https://") {
        let base = Endpoint::parse(channel)?.url;
        let mut cfg = crate::coordinator::chat_network(settings);
        cfg.timeout = std::time::Duration::from_secs(120);
        NetClient::new(cfg)?
            .get_limited(&format!("{base}/{name}"), None, limit)
            .await
    } else {
        let path = Path::new(channel).join(name);
        tokio::task::spawn_blocking(move || {
            let file = fs::File::open(&path)
                .with_context(|| format!("Не удалось открыть {}", path.display()))?;
            ensure!(file.metadata()?.is_file(), "Нужен обычный файл");
            let mut data = Vec::new();
            file.take(limit as u64 + 1).read_to_end(&mut data)?;
            ensure!(data.len() <= limit, "Слишком большой файл обновления");
            Ok(data)
        })
        .await?
    }
}

async fn check(settings: &Settings) -> Result<Option<Release>> {
    validate(&settings.update_channel, &settings.update_public_key)?;
    let bytes = read(settings, "latest.json", 16384).await?;
    let (_, key) = source(&settings.update_channel, &settings.update_public_key);
    let release = Release::parse(&bytes, key)?;
    Ok((version(&release.label)? > version(VERSION)?).then_some(release))
}

fn replace(exe: &Path, release: &Release, bytes: &[u8]) -> Result<()> {
    release.verify(bytes)?;
    ensure!(
        version(&release.label)? > version(VERSION)?,
        "Версия уже установлена"
    );
    let backup = exe.with_extension(format!("previous-{VERSION}.exe"));
    let stage = exe.with_extension(format!("update-{}.part", std::process::id()));
    ensure!(
        !backup.try_exists()?,
        "Резервная копия уже есть. Перезапустите программу"
    );
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage)
        .context("Не удалось создать временный файл рядом с программой")?;
    let result = (|| -> Result<()> {
        output.write_all(bytes)?;
        output.sync_all()?;
        drop(output);
        release.verify(&fs::read(&stage)?)?;
        // Never run an executable from the download directory. Retain the old image.
        swap(exe, &stage, &backup)
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

#[cfg(windows)]
fn swap(exe: &Path, stage: &Path, backup: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (a, b, c) = (wide(exe), wide(stage), wide(backup));
    // The paths stay alive throughout the call and refer to siblings on the same volume.
    let ok = unsafe {
        ReplaceFileW(
            a.as_ptr(),
            b.as_ptr(),
            c.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        if !exe.try_exists()? && backup.try_exists()? {
            fs::rename(backup, exe)
                .with_context(|| format!("Восстановите файл {}", backup.display()))?;
        }
        return Err(error).context("Не удалось заменить программу. Проверьте права на папку");
    }
    Ok(())
}

#[cfg(not(windows))]
fn swap(_exe: &Path, _stage: &Path, _backup: &Path) -> Result<()> {
    anyhow::bail!("Обновление предназначено для Windows x64")
}

fn same_channel(ui: &SettingsWindow, prefs: &Prefs, original: &Settings) -> bool {
    let saved = prefs.lock().unwrap();
    saved.update_channel == original.update_channel
        && saved.update_public_key == original.update_public_key
        && ui.get_update_channel().trim() == original.update_channel
        && ui.get_update_public_key().trim() == original.update_public_key
}

fn start(ui: &SettingsWindow, prefs: Prefs, sessions: SessionCoordinator, manual: bool) {
    if ui.get_update_busy() {
        return;
    }
    let settings = prefs.lock().unwrap().clone();
    if !same_channel(ui, &prefs, &settings) {
        ui.set_update_status("Сначала сохраните канал и ключ".into());
        return;
    }
    ui.set_update_available(false);
    ui.set_update_busy(true);
    ui.set_update_status("Проверяем подпись…".into());
    let weak = ui.as_weak();
    tokio::spawn(async move {
        let result = check(&settings).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_update_busy(false);
            if !same_channel(&ui, &prefs, &settings) {
                ui.set_update_status("Канал изменён".into());
                return;
            }
            let release = match result {
                Ok(Some(r)) => r,
                Ok(None) => {
                    ui.set_update_status("Установлена актуальная версия".into());
                    return;
                }
                Err(e) => {
                    ui.set_update_status(e.to_string().into());
                    return;
                }
            };
            ui.set_update_status(format!("Доступна версия {}", release.label).into());
            ui.set_update_available(true);
            if !manual {
                return;
            }
            if sessions.is_busy() {
                ui.set_update_status("Завершите текущую диктовку".into());
                return;
            }
            let question = format!(
                "Загрузить и установить Molvi Flow {}? Предыдущий EXE останется рядом. Изменения вступят в силу при следующем запуске.",
                release.label
            );
            if !retention::confirm(&question) {
                return;
            }
            ui.set_update_busy(true);
            ui.set_update_status("Загрузка и проверка файла…".into());
            let weak = ui.as_weak();
            tokio::spawn(async move {
                let result = async {
                    let bytes = read(
                        &settings,
                        &format!("molvi-desktop-{}.exe", release.label),
                        release.size,
                    )
                    .await?;
                    let exe = std::env::current_exe()?;
                    tokio::task::spawn_blocking(move || {
                        ensure!(
                            !sessions.is_busy(),
                            "Завершите текущую диктовку и повторите проверку"
                        );
                        let current = prefs.lock().unwrap().clone();
                        ensure!(
                            current.update_channel == settings.update_channel
                                && current.update_public_key == settings.update_public_key,
                            "Канал изменён"
                        );
                        replace(&exe, &release, &bytes)
                    })
                    .await?
                }
                .await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_update_busy(false);
                        match result {
                            Ok(()) => {
                                ui.set_update_available(false);
                                ui.set_update_status(
                                    "Обновление установлено. Перезапустите Molvi Flow".into(),
                                );
                            }
                            Err(e) => ui.set_update_status(e.to_string().into()),
                        }
                    }
                });
            });
        });
    });
}

pub fn connect(ui: &SettingsWindow, prefs: Prefs, sessions: SessionCoordinator) {
    if prefs.lock().unwrap().auto_update_enabled {
        start(ui, prefs.clone(), sessions.clone(), false);
    }
    let weak = ui.as_weak();
    ui.on_check_updates(move || {
        if let Some(ui) = weak.upgrade() {
            start(&ui, prefs.clone(), sessions.clone(), true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    fn encode(data: &[u8]) -> String {
        data.iter().map(|b| format!("{b:02x}")).collect()
    }
    #[test]
    fn built_in_updates_are_opt_in_and_custom_sources_must_be_complete() {
        let defaults = Settings::default();
        assert!(!defaults.auto_update_enabled);
        let (url, key) = source(&defaults.update_channel, &defaults.update_public_key);
        assert_eq!(url, OFFICIAL_CHANNEL);
        assert_eq!(key, OFFICIAL_KEY.trim());
        validate("", "").unwrap();
        assert!(validate("", key).is_err());
        assert!(validate("https://example.com", "").is_err());
        let custom = "ab".repeat(32);
        assert_eq!(
            source("https://example.com", &custom),
            ("https://example.com", custom.as_str())
        );
    }

    #[tokio::test]
    #[ignore = "reads the public beta channel and verifies its signed payload"]
    async fn official_channel_matches_this_release() {
        let settings = Settings::default();
        let data = read(&settings, "latest.json", 16384).await.unwrap();
        let release = Release::parse(&data, OFFICIAL_KEY.trim()).unwrap();
        assert_eq!(release.label, VERSION);
        let bytes = read(
            &settings,
            &format!("molvi-desktop-{VERSION}.exe"),
            release.size,
        )
        .await
        .unwrap();
        release.verify(&bytes).unwrap();
    }

    #[test]
    fn rejects_downgrades_wrong_key_and_tampering() {
        let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
        let data = b"MZsigned";
        let hash = encode(digest::digest(&digest::SHA256, data).as_ref());
        let signed = key.sign(format!("molviflow-windows-x64-v1\n0.0.1\n8\n{hash}\n").as_bytes());
        let public = encode(key.public_key().as_ref());
        let mut manifest = serde_json::json!({"version":"0.0.1","size":8,"sha256":hash,"signature":encode(signed.as_ref())});
        let bytes = manifest.to_string();
        let release = Release::parse(bytes.as_bytes(), &public).unwrap();
        release.verify(data).unwrap();
        assert!(replace(Path::new("absent"), &release, data).is_err());
        assert!(release.verify(b"MZsigneD").is_err());
        assert!(Release::parse(bytes.as_bytes(), &"00".repeat(32)).is_err());
        manifest["version"] = "1.2.3".into();
        assert!(Release::parse(manifest.to_string().as_bytes(), &public).is_err());
        assert!(validate("http://insecure", &public).is_err());
        assert!(validate("https://me:password@host/", &public).is_err());
        for v in ["0.0.01", "..", "1.2.3/../../", "1.2.3.4", "+1.2.3"] {
            assert!(version(v).is_err());
        }
        assert!(version("1.10.0").unwrap() > version("1.9.9").unwrap());
    }
    #[tokio::test]
    #[ignore = "requires a test channel from sign-update.py"]
    async fn publisher_channel_integration() {
        let dir = std::env::var("MOLVI_TEST_UPDATE_CHANNEL").unwrap();
        let root = Path::new(&dir);
        let prefs = Settings {
            update_channel: dir.clone(),
            update_public_key: fs::read_to_string(root.join("public.txt"))
                .unwrap()
                .trim()
                .into(),
            ..Settings::default()
        };
        let r = check(&prefs).await.unwrap().unwrap();
        let bytes = read(&prefs, &format!("molvi-desktop-{}.exe", r.label), r.size)
            .await
            .unwrap();
        let tmp = root.join(format!("test-install-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let exe = tmp.join("molvi-desktop.exe");
        fs::write(&exe, b"old").unwrap();
        replace(&exe, &r, &bytes).unwrap();
        assert_eq!(
            fs::read(exe.with_extension(format!("previous-{VERSION}.exe"))).unwrap(),
            b"old"
        );
        r.verify(&fs::read(&exe).unwrap()).unwrap();
        assert!(replace(&exe, &r, &bytes).is_err());
    }
}
