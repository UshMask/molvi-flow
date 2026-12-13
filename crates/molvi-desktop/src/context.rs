//! App-Awareness: Detection of foreground active application and context-based prompt tailoring.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppCategory {
    Coding,
    Chat,
    Office,
    #[default]
    General,
}

impl AppCategory {
    pub fn prompt_guidance(&self) -> &'static str {
        match self {
            Self::Coding => {
                "Контекст: редактор кода или терминал разработчика. \
                Сохраняй английские термины, названия функций, флаги командной строки, camelCase/snake_case переменные. \
                Не используй лишней вводной вежливости, формулируй кратко и технически точно."
            }
            Self::Chat => {
                "Контекст: мессенджер / быстрый чат. \
                Пиши живым, естественным разговорным языком без канцеляризмов. \
                Исправляй опечатки и ослышки, сохраняя непринужденный тон."
            }
            Self::Office => {
                "Контекст: деловой документ, таблица или электронное письмо. \
                Используй строгий деловой стиль, безупречную пунктуацию, правильные абзацы и оформление списков."
            }
            Self::General => {
                "Исправь ошибки распознавания речи, расставь знаки препинания, сохрани оригинальный смысл автора."
            }
        }
    }
}

#[derive(Clone)]
pub struct ActiveAppContext {
    pub snapshot: Option<
        tokio::sync::watch::Receiver<Option<std::sync::Arc<molvi_core::context::WindowContext>>>,
    >,
    pub process_name: String,
    pub category: AppCategory,
}

impl ActiveAppContext {
    pub fn begin_snapshot(
        &mut self,
        target: molvi_core::target::TargetWindow,
        settings: &molvi_core::Settings,
    ) {
        let (tx, rx) = tokio::sync::watch::channel(None);
        self.snapshot = Some(rx);
        let settings = settings.clone();
        let process = self.process_name.clone();
        tokio::spawn(async move {
            let context = crate::window_context::collect(target, &settings, &process).await;
            let _ = tx.send(Some(std::sync::Arc::new(context)));
        });
    }
    pub async fn window_snapshot(&self) -> molvi_core::context::WindowContext {
        let Some(mut rx) = self.snapshot.clone() else {
            return Default::default();
        };
        let wait = async {
            loop {
                if let Some(context) = rx.borrow().clone() {
                    return (*context).clone();
                }
                if rx.changed().await.is_err() {
                    return Default::default();
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), wait)
            .await
            .unwrap_or_default()
    }

    pub fn for_process(process: u32) -> Self {
        #[cfg(target_os = "windows")]
        {
            let proc_name =
                get_windows_process_name(process).unwrap_or_else(|| "unknown.exe".to_string());
            let category = classify_process(&proc_name);
            Self {
                snapshot: None,
                process_name: proc_name,
                category,
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = process;
            Self {
                snapshot: None,
                process_name: "default".to_string(),
                category: AppCategory::General,
            }
        }
    }
}

pub fn classify_process(name: &str) -> AppCategory {
    let lower = name.to_lowercase();
    if lower.contains("code")
        || lower.contains("devenv")
        || lower.contains("idea")
        || lower.contains("clion")
        || lower.contains("pycharm")
        || lower.contains("cursor")
        || lower.contains("sublime")
        || lower.contains("terminal")
        || lower.contains("powershell")
        || lower.contains("cmd.exe")
        || lower.contains("wezterm")
        || lower.contains("alacritty")
    {
        AppCategory::Coding
    } else if lower.contains("telegram")
        || lower.contains("discord")
        || lower.contains("slack")
        || lower.contains("whatsapp")
        || lower.contains("vk")
        || lower.contains("viber")
    {
        AppCategory::Chat
    } else if lower.contains("word")
        || lower.contains("excel")
        || lower.contains("powerpnt")
        || lower.contains("outlook")
        || lower.contains("onenote")
        || lower.contains("notion")
        || lower.contains("obsidian")
    {
        AppCategory::Office
    } else {
        AppCategory::General
    }
}

#[cfg(target_os = "windows")]
fn get_windows_process_name(pid: u32) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        if pid == 0 {
            return None;
        }

        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }

        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;

        let success =
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);

        if success != 0 && size > 0 {
            let full_path = OsString::from_wide(&buf[..size as usize]);
            let path_str = full_path.to_string_lossy().to_string();
            let file_name = Path::new(&path_str)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or(path_str);
            Some(file_name)
        } else {
            None
        }
    }
}
