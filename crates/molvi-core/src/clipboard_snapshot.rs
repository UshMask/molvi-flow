//! Owned clipboard bytes, bounded before mutation. No native clipboard is touched by unit tests.
use anyhow::{ensure, Result};
const MAX_BYTES: usize = 64 * 1024 * 1024;
#[derive(Default)]
pub struct Snapshot {
    pub sequence: u32,
    pub formats: Vec<(u32, Vec<u8>)>,
}
fn can_copy(format: u32, has_dib: bool) -> Result<bool> {
    if format == 2 && has_dib {
        return Ok(false);
    } // Windows synthesizes CF_BITMAP from DIB.
    ensure!(
        !matches!(format, 2|3|9|14|0x80..=0x83|0x200..=0x3ff),
        "Неподдерживаемый handle-формат буфера: {format}"
    );
    Ok(true)
}
#[cfg(windows)]
struct OpenClipboardGuard;

#[cfg(windows)]
impl OpenClipboardGuard {
    fn acquire(owner: windows_sys::Win32::Foundation::HWND) -> Result<Self> {
        // Shell clipboard listeners may briefly open it immediately after a copy.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        loop {
            if unsafe { windows_sys::Win32::System::DataExchange::OpenClipboard(owner) } != 0 {
                return Ok(Self);
            }
            ensure!(std::time::Instant::now() < deadline, "Буфер обмена занят");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[cfg(windows)]
impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
        }
    }
}

#[cfg(windows)]
impl Snapshot {
    pub fn capture() -> Result<Self> {
        use windows_sys::Win32::{
            Foundation::{GetLastError, SetLastError},
            System::{DataExchange::*, Memory::*},
        };
        unsafe {
            let _clipboard = OpenClipboardGuard::acquire(std::ptr::null_mut())?;
            let sequence = GetClipboardSequenceNumber();
            let mut ids = Vec::new();
            let mut id = 0;
            loop {
                SetLastError(0);
                id = EnumClipboardFormats(id);
                if id == 0 {
                    ensure!(GetLastError() == 0, "Не удалось перечислить форматы буфера");
                    break;
                }
                ids.push(id);
                ensure!(ids.len() <= 128, "Слишком много форматов буфера");
            }
            let has_dib = ids.contains(&8) || ids.contains(&17);
            let mut formats = Vec::new();
            let mut total = 0usize;
            for id in ids {
                if !can_copy(id, has_dib)? {
                    continue;
                }
                let handle = GetClipboardData(id);
                ensure!(!handle.is_null(), "Формат {id} недоступен");
                let size = GlobalSize(handle);
                ensure!(
                    size > 0 && size <= MAX_BYTES - total,
                    "Формат {id} не поддерживается или буфер превышает 64 МБ"
                );
                let ptr = GlobalLock(handle);
                ensure!(!ptr.is_null(), "Не удалось прочитать формат {id}");
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
                GlobalUnlock(handle);
                total += size;
                formats.push((id, bytes));
            }
            Ok(Self { sequence, formats })
        }
    }
    /// Sequence is checked under the same native lock as restoration; a newer copy wins.
    pub fn restore(&self, owned: u32) -> Result<bool> {
        Ok(self.write_owned(owned)?.is_some())
    }
    pub fn publish_text(&self, text: &str) -> Result<u32> {
        let bytes = text
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let replacement = Self {
            sequence: self.sequence,
            formats: vec![(13, bytes)],
        };
        replacement
            .write_owned(self.sequence)?
            .ok_or_else(|| anyhow::anyhow!("Буфер изменился до вставки"))
    }
    fn write_owned(&self, owned: u32) -> Result<Option<u32>> {
        use windows_sys::Win32::{
            Foundation::GlobalFree,
            System::{DataExchange::*, Memory::*},
            UI::WindowsAndMessaging::*,
        };
        unsafe {
            struct Blocks(Vec<(u32, *mut std::ffi::c_void)>);
            impl Drop for Blocks {
                fn drop(&mut self) {
                    for (_, ptr) in &self.0 {
                        if !ptr.is_null() {
                            unsafe {
                                GlobalFree(*ptr);
                            }
                        }
                    }
                }
            }
            let mut blocks = Blocks(Vec::new());
            for (id, bytes) in &self.formats {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                ensure!(
                    !memory.is_null(),
                    "Недостаточно памяти для восстановления буфера"
                );
                blocks.0.push((*id, memory));
                let ptr = GlobalLock(memory);
                ensure!(!ptr.is_null(), "Не удалось подготовить буфер");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                GlobalUnlock(memory);
            }
            let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
            let owner = CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            ensure!(!owner.is_null(), "Не удалось создать владельца буфера");
            struct Owner(windows_sys::Win32::Foundation::HWND);
            impl Drop for Owner {
                fn drop(&mut self) {
                    unsafe {
                        DestroyWindow(self.0);
                    }
                }
            }
            let _owner = Owner(owner);
            let _clipboard = OpenClipboardGuard::acquire(owner)?;
            if !owns_sequence(owned, GetClipboardSequenceNumber()) {
                return Ok(None);
            }
            ensure!(EmptyClipboard() != 0, "Не удалось восстановить буфер");
            for (id, ptr) in &mut blocks.0 {
                ensure!(
                    !SetClipboardData(*id, *ptr).is_null(),
                    "Не удалось восстановить формат {id}"
                );
                *ptr = std::ptr::null_mut();
            }
            Ok(Some(GetClipboardSequenceNumber()))
        }
    }
}
pub fn owns_sequence(owned: u32, current: u32) -> bool {
    owned == current
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rich_formats_and_native_handles_are_distinguished() {
        for format in [1, 7, 8, 13, 15, 16, 17, 0xc001, 0xc002] {
            assert!(can_copy(format, true).unwrap());
        }
        assert!(!can_copy(2, true).unwrap());
        assert!(can_copy(2, false).is_err());
        assert!(can_copy(14, false).is_err());
    }
    #[test]
    fn newer_clipboard_cannot_be_overwritten() {
        assert!(owns_sequence(10, 10));
        assert!(!owns_sequence(10, 11));
        assert!(!owns_sequence(u32::MAX, 0));
    }
}
