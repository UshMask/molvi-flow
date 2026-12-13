//! Validate and confirm retention changes before writing any preferences or credentials.
use anyhow::{ensure, Result};
use molvi_core::HistoryStore;

fn days(value: &str) -> Result<u32> {
    let n = value.trim().parse::<u32>().ok();
    ensure!(
        matches!(n, Some(0..=3650)),
        "Срок хранения от 0 до 3650 дней. 0 — бессрочно."
    );
    Ok(n.unwrap())
}

pub fn validate(store: &HistoryStore, value: &str, old: u32) -> Result<u32> {
    let new = days(value)?;
    if new != old && new > 0 {
        let count = store.count_expired(new)?;
        if count > 0 {
            ensure!(confirm(&format!("Удалить записи старше {new} дн. при сохранении? Количество записей — {count}. Отменить удаление нельзя.")), "Сохранение отменено");
        }
    }
    Ok(new)
}

#[cfg(windows)]
pub fn confirm(question: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO,
    };
    let text = question.encode_utf16().chain([0]).collect::<Vec<_>>();
    let title = "Molvi Flow".encode_utf16().chain([0]).collect::<Vec<_>>();
    // Native modal UI. Closing or pressing Enter must not approve data loss.
    unsafe {
        MessageBoxW(
            crate::find_hwnd_by_title(crate::SETTINGS_TITLE),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

#[cfg(not(windows))]
pub fn confirm(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_values_instead_of_silently_truncating_history() {
        for value in ["", " ", "-1", "3,5", "3651", "no", "99999999999"] {
            assert!(days(value).is_err());
        }
        assert_eq!(days(" 0 ").unwrap(), 0);
        assert_eq!(days("3650").unwrap(), 3650);
    }
}
