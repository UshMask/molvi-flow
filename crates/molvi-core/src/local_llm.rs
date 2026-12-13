//! Managed GGUF engine. One authenticated, loopback-only process per request.
//! No transcript on the command line, in log files or on a remote endpoint.
use crate::{NetClient, NetConfig, ProxyMode};
use anyhow::{anyhow, ensure, Context, Result};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use std::{
    io::Read,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::Mutex,
    time::{sleep, timeout},
};

static ENGINE: Mutex<()> = Mutex::const_new(());

pub fn model_path(path: &str) -> Result<PathBuf> {
    let path = Path::new(path.trim());
    ensure!(
        path.is_absolute()
            && !path.to_string_lossy().starts_with(['\\', '/'])
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("gguf")),
        "Укажите полный путь на диске к файлу модели GGUF"
    );
    Ok(path.to_owned())
}

fn server() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("MOLVI_TEST_LLAMA_SERVER") {
        return Ok(path.into());
    }
    let path = std::env::current_exe()?
        .with_file_name("local-ai")
        .join("llama-server.exe");
    ensure!(
        path.is_file(),
        "Движок не установлен. Нужна папка local-ai рядом с Molvi Flow"
    );
    Ok(path)
}

fn random_id() -> Result<String> {
    let mut bytes = [0u8; 24];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("Ошибка генерации ключа встроенного ИИ"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn attach_job(child: &tokio::process::Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    let process = child.raw_handle().context("Процесс ИИ закрыт")?;
    // Only this application owns the job. Windows closes it even on a crash.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        ensure!(!handle.is_null(), "Не удалось создать группу процессов ИИ");
        let job = OwnedHandle::from_raw_handle(handle);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ensure!(
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32
            ) != 0
                && AssignProcessToJobObject(handle, process) != 0,
            "Не удалось ограничить время работы ИИ"
        );
        Ok(job)
    }
}

fn identifies(bytes: &[u8], alias: &str) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .is_some_and(|v| {
            v["data"]
                .as_array()
                .is_some_and(|models| models.iter().any(|m| m["id"].as_str() == Some(alias)))
        })
}

/// Local readiness check only. Call on a worker thread, never load the model here.
pub fn check_installation(path: &Path) -> Result<PathBuf> {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .context("Не удалось открыть выбранную модель GGUF")?;
    ensure!(&magic == b"GGUF", "Файл не является моделью GGUF");
    server()
}

pub(crate) async fn complete(path: &Path, mut request: Value) -> Result<Value> {
    let _lock = timeout(Duration::from_secs(30), ENGINE.lock())
        .await
        .context("Встроенный ИИ занят")?;
    let path = path.to_owned();
    let (path, exe) =
        tokio::task::spawn_blocking(move || check_installation(&path).map(|exe| (path, exe)))
            .await??;
    let key = random_id()?;
    let alias = random_id()?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}/v1");
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().context("Некорректный путь к движку")?)
        .args([
            "--offline",
            "--no-webui",
            "--no-slots",
            "--no-warmup",
            "--log-disable",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--alias",
            &alias,
            "--api-key",
            &key,
            "--parallel",
            "1",
            "-c",
            "4096",
            "-t",
            "4",
            "-ngl",
            "0",
            "-m",
        ])
        .arg(path)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Don't inherit provider keys, model download settings or proxy configuration.
    cmd.env_clear();
    for name in [
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "LOCALAPPDATA",
        "USERPROFILE",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.spawn().context("Не удалось запустить встроенный ИИ")?;
    #[cfg(windows)]
    let _job = attach_job(&child)?;
    let net = NetClient::new(NetConfig {
        timeout: Duration::from_secs(75),
        proxy: ProxyMode::Direct,
    })?;
    timeout(Duration::from_secs(30), async {
        loop {
            ensure!(
                child.try_wait()?.is_none(),
                "Не удалось загрузить модель. Проверьте формат GGUF и доступную память"
            );
            if let Ok(bytes) = net
                .get_limited(&format!("{url}/models"), Some(&key), 128 * 1024)
                .await
            {
                // A stale local listener cannot receive the user's prompt.
                ensure!(
                    identifies(&bytes, &alias),
                    "Не удалось подтвердить запуск встроенного ИИ"
                );
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("Встроенный ИИ не запустился за 30 секунд")??;
    request["model"] = alias.into();
    request["chat_template_kwargs"] = serde_json::json!({"enable_thinking":false});
    let answer = net
        .post_json(&format!("{url}/chat/completions"), &key, &request, 0)
        .await;
    let _ = child.kill().await;
    answer.map_err(|e| anyhow!("Встроенный ИИ — {}", e.user_message()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_arbitrary_paths_and_foreign_listeners() {
        for value in [
            "relative.gguf",
            r"\\remote\share\file.gguf",
            "https://site/model.gguf",
            r"C:\a.exe",
        ] {
            assert!(model_path(value).is_err());
        }
        let data = br#"{"data":[{"id":"test"}]}"#;
        assert!(identifies(data, "test"));
        assert!(!identifies(data, "other"));
        assert!(!identifies(b"invalid", "test"));
    }
    #[tokio::test]
    #[ignore = "requires local GGUF and packaged llama-server"]
    async fn local_gguf_real_response() {
        let path = std::env::var("MOLVI_TEST_GGUF").unwrap();
        let reply = crate::LlmClient::gguf(&path)
            .unwrap()
            .complete_custom_prompt(
                "Исправь пунктуацию и орфографию. Верни только исправленное предложение.",
                "привет как дела",
                0.0,
                160,
            )
            .await
            .unwrap();
        println!("GGUF: {reply}");
        assert!(reply.to_lowercase().contains("привет") && reply.contains('?'));
    }
}
