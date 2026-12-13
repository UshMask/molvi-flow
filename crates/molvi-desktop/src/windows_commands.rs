//! Optional, exact microphone commands. No arbitrary paths, command lines,
//! process names or arguments can be supplied by a transcript or a model.
use crate::application::Completion;
use molvi_core::session::{SessionState, SessionTicket};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    Notepad,
    Calculator,
    Explorer,
}

impl Launch {
    fn title(self) -> &'static str {
        match self {
            Self::Notepad => "Блокнот",
            Self::Calculator => "Калькулятор",
            Self::Explorer => "Проводник",
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Notepad => "notepad.exe",
            Self::Calculator => "calc.exe",
            Self::Explorer => "explorer.exe",
        }
    }
}

pub fn recognize(enabled: bool, mode: &str, translating: bool, raw: &str) -> Option<Launch> {
    if !enabled
        || translating
        || !matches!(
            mode,
            "RU" | "RAW" | "NO_POLISH" | "NO_TRANSLATE" | "POLISH" | "POLISH_ONLY"
        )
    {
        return None;
    }
    let lower = raw.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let mut words = lower.split_whitespace();
    if !matches!(words.next()?, "компьютер" | "компьютер,") || words.next()? != "открой"
    {
        return None;
    }
    match (words.next()?, words.next()) {
        ("блокнот", None) => Some(Launch::Notepad),
        ("калькулятор", None) => Some(Launch::Calculator),
        ("проводник", None) => Some(Launch::Explorer),
        _ => None,
    }
}

#[cfg(windows)]
fn confirm(command: Launch) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO,
    };
    let question = format!("Открыть «{}» по голосовой команде?", command.title())
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let title: Vec<_> = "Molvi Flow".encode_utf16().chain([0]).collect();
    // The blocking worker owns this dialog. No Slint or target-window handles
    // are touched, and an API failure or the default answer always declines.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            question.as_ptr(),
            title.as_ptr(),
            MB_ICONQUESTION | MB_DEFBUTTON2 | MB_YESNO | MB_SETFOREGROUND,
        ) == IDYES
    }
}

#[cfg(windows)]
fn system_directory(command: Launch) -> std::io::Result<std::path::PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemDirectoryW, GetSystemWindowsDirectoryW,
    };

    let mut buffer = vec![0u16; 32768];
    // Both Win32 APIs take an output buffer and a length in UTF-16 code units.
    let len = unsafe {
        let capacity = buffer.len() as u32;
        match command {
            Launch::Explorer => GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), capacity),
            _ => GetSystemDirectoryW(buffer.as_mut_ptr(), capacity),
        }
    } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(std::io::Error::last_os_error());
    }
    let base = PathBuf::from(OsString::from_wide(&buffer[..len]));
    if !base.is_absolute() {
        return Err(std::io::Error::other(
            "Не удалось определить системную папку Windows",
        ));
    }
    Ok(base)
}

#[cfg(windows)]
fn launch(command: Launch) -> std::io::Result<()> {
    let base = system_directory(command)?;
    std::process::Command::new(base.join(command.program()))
        .current_dir(base)
        .spawn()?;
    Ok(())
}

#[cfg(not(windows))]
fn confirm(_: Launch) -> bool {
    false
}
#[cfg(not(windows))]
fn launch(_: Launch) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn dispatch(
    ticket: &SessionTicket,
    command: Launch,
    ask: impl FnOnce(Launch) -> bool,
    open: impl FnOnce(Launch) -> std::io::Result<()>,
) -> Completion {
    // Cancellation remains possible throughout confirmation. The transition
    // after it checks generation and atomically claims the output slot.
    let approved = ticket.state() == Some(SessionState::Processing) && ask(command);
    if !ticket.transition(SessionState::Outputting) || !approved {
        return Completion {
            message: "Запуск отменён".into(),
            success: true,
        };
    }
    match open(command) {
        Ok(()) => Completion {
            message: format!("Запрос на запуск «{}» отправлен", command.title()),
            success: true,
        },
        Err(error) => Completion {
            message: format!("Не удалось открыть «{}». {error}", command.title()),
            success: false,
        },
    }
}

pub async fn execute(ticket: SessionTicket, command: Launch) -> Completion {
    tokio::task::spawn_blocking(move || dispatch(&ticket, command, confirm, launch))
        .await
        .unwrap_or_else(|_| Completion {
            message: "Не удалось выполнить команду Windows".into(),
            success: false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use molvi_core::{session::SessionCoordinator, Settings};

    #[test]
    fn exact_commands_only_and_no_arbitrary_paths_or_extra_arguments() {
        for (text, expected, file) in [
            ("Компьютер, открой Блокнот.", Launch::Notepad, "notepad.exe"),
            (
                "компьютер открой калькулятор",
                Launch::Calculator,
                "calc.exe",
            ),
            (
                "компьютер открой Проводник!",
                Launch::Explorer,
                "explorer.exe",
            ),
        ] {
            assert_eq!(recognize(true, "RU", false, text), Some(expected));
            assert_eq!(expected.program(), file);
        }
        for text in [
            "открой блокнот",
            "компьютер открой файл",
            "компьютер открой C:\\блокнот",
            "пример компьютер открой блокнот",
            "компьютер открой блокнот файл",
            "компьютер открой блокнот.exe",
            "компьютер открой блокнот; калькулятор",
        ] {
            assert_eq!(recognize(true, "RU", false, text), None);
        }
    }

    #[test]
    fn disabled_translated_and_background_commands_are_ordinary_text() {
        let command = "компьютер открой блокнот";
        assert!(recognize(false, "RU", false, command).is_none());
        assert!(recognize(true, "RU", true, command).is_none());
        for mode in [
            "CAPTIONS",
            "REWIND",
            "AI",
            "EN",
            "BOTH",
            "TRANSLATE_ONLY",
            "PHONE",
            "unknown",
        ] {
            assert!(recognize(true, mode, false, command).is_none());
        }
    }

    #[test]
    #[cfg(windows)]
    fn windows_directory_resolution_is_absolute_and_programs_cannot_escape_it() {
        for command in [Launch::Notepad, Launch::Calculator, Launch::Explorer] {
            let base = system_directory(command).unwrap();
            let program = base.join(command.program());
            assert!(program.is_absolute());
            assert_eq!(program.parent(), Some(base.as_path()));
            assert_eq!(program.file_name().unwrap(), command.program());
        }
    }

    fn pending() -> (SessionCoordinator, SessionTicket) {
        let sessions = SessionCoordinator::default();
        let ticket = sessions.begin(Settings::default()).unwrap();
        for state in [
            SessionState::Stopping,
            SessionState::Transcribing,
            SessionState::Processing,
        ] {
            assert!(ticket.transition(state));
        }
        (sessions, ticket)
    }

    #[test]
    fn decline_or_stale_confirmation_never_opens_any_program() {
        let (_, ticket) = pending();
        let result = dispatch(&ticket, Launch::Explorer, |_| false, |_| panic!("declined"));
        assert!(result.message.contains("отменён"));
        let (sessions, ticket) = pending();
        dispatch(
            &ticket,
            Launch::Explorer,
            |_| sessions.cancel(),
            |_| panic!("stale"),
        );
        assert_eq!(ticket.state(), Some(SessionState::Cancelled));
    }

    #[test]
    fn approved_action_is_committed_only_once_even_after_launch_failure() {
        let (_, ticket) = pending();
        let result = dispatch(
            &ticket,
            Launch::Calculator,
            |_| true,
            |command| {
                assert_eq!(command, Launch::Calculator);
                Err(std::io::ErrorKind::NotFound.into())
            },
        );
        assert!(!result.success);
        dispatch(
            &ticket,
            Launch::Calculator,
            |_| panic!("already answered"),
            |_| panic!("duplicate"),
        );
    }
}
