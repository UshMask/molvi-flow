//! Only changed by an explicit settings action; never registers during a build or test.
use anyhow::Result;
fn command(path: &std::path::Path) -> Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Путь приложения не поддерживается"))?;
    anyhow::ensure!(
        !path.contains(['"', '\r', '\n']),
        "Неверный путь приложения"
    );
    Ok(format!("\"{path}\""))
}
#[cfg(windows)]
pub fn apply(enabled: bool) -> Result<()> {
    use windows_sys::Win32::System::Registry::*;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let value = if enabled {
        Some(wide(&command(&std::env::current_exe()?)?))
    } else {
        None
    };
    let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("Molviflow");
    unsafe {
        let mut key = std::ptr::null_mut();
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        anyhow::ensure!(code == 0, "Не удалось открыть автозапуск Windows: {code}");
        let code = if let Some(value) = value {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        anyhow::ensure!(
            code == 0 || (!enabled && code == 2),
            "Не удалось изменить автозапуск: {code}"
        );
    }
    Ok(())
}
#[cfg(not(windows))]
pub fn apply(enabled: bool) -> Result<()> {
    anyhow::ensure!(!enabled, "Автозапуск поддерживается только в Windows");
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn quotes_executable_path_without_shell_interpretation() {
        assert_eq!(
            super::command(std::path::Path::new(
                r"C:\Program Files\Molviflow\molvi.exe"
            ))
            .unwrap(),
            r#""C:\Program Files\Molviflow\molvi.exe""#
        );
        assert!(super::command(std::path::Path::new("bad\"path")).is_err());
    }
}
