//! Layout-independent Windows virtual-key chords; parsing never installs a hook.
use anyhow::{bail, ensure, Result};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub key: u16,
    pub modifiers: u8,
}
pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;
pub const CTRL_WIN: Chord = Chord {
    key: 0x5b,
    modifiers: CTRL,
};
impl Chord {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.trim().to_ascii_lowercase();
        let legacy = match value.as_str() {
            "right alt" | "rightalt" | "alt right" => Some(0xa5),
            "left alt" | "leftalt" | "alt" => Some(0xa4),
            "right ctrl" | "right control" | "rightctrl" => Some(0xa3),
            "left ctrl" | "left control" | "ctrl" | "control" => Some(0xa2),
            "caps lock" | "capslock" => Some(0x14),
            _ => None,
        };
        if let Some(key) = legacy {
            return Ok(Self { key, modifiers: 0 });
        }
        let parts = value.split('+').map(str::trim).collect::<Vec<_>>();
        if matches!(
            parts.as_slice(),
            ["ctrl" | "control", "win" | "windows"] | ["win" | "windows", "ctrl" | "control"]
        ) {
            return Ok(CTRL_WIN);
        }
        let mut modifiers = 0;
        for part in &parts[..parts.len() - 1] {
            let flag = match *part {
                "ctrl" | "control" => CTRL,
                "alt" => ALT,
                "shift" => SHIFT,
                "win" => WIN,
                _ => bail!("Неизвестный модификатор: {part}"),
            };
            ensure!(modifiers & flag == 0, "Модификатор повторяется");
            modifiers |= flag;
        }
        let last = parts[parts.len() - 1];
        let key = if let Some(f) = last
            .strip_prefix('f')
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|n| (1..=24).contains(n))
        {
            0x70 + f - 1
        } else if last.len() == 1 && last.as_bytes()[0].is_ascii_alphanumeric() {
            ensure!(
                modifiers & (CTRL | ALT | WIN) != 0,
                "Для буквы или цифры нужен Ctrl, Alt или Win"
            );
            u16::from(last.as_bytes()[0].to_ascii_uppercase())
        } else {
            match last{"space"=>0x20,"enter"=>0x0d,"pause"=>0x13,"insert"=>0x2d,_=>bail!("Используйте F1–F24 или Ctrl/Alt/Shift/Win + латинскую букву, цифру, Space, Enter")}
        };
        ensure!(
            !(modifiers == ALT && key == 0x73
                || modifiers & WIN != 0 && matches!(key, 0x4c | 0x44 | 0x45 | 0x52 | 0x55)),
            "Сочетание занято Windows"
        );
        Ok(Self { key, modifiers })
    }
    pub fn matches(self, key: u16, modifiers: u8) -> bool {
        self.key == key && self.modifiers == modifiers
    }
}
pub fn validate_bindings(primary: &str, hud: &str) -> Result<()> {
    let primary = Chord::parse(primary)?;
    let hud = Chord::parse(hud)?;
    ensure!(
        primary != hud,
        "Диктовка и действия с выделением требуют разных сочетаний"
    );
    ensure!(
        hud.modifiers != 0,
        "Для действий с выделением нужен модификатор"
    );
    ensure!(hud != CTRL_WIN, "Ctrl+Win доступно только для диктовки");
    for chord in [primary, hud] {
        ensure!(
            !chord.matches(0x56, ALT | SHIFT),
            "Alt+Shift+V занято повторной вставкой"
        );
        ensure!(
            !(chord.modifiers == ALT && matches!(chord.key, 0x51 | 0x57 | 0x48 | 0x52)),
            "Alt+Q/W/H/R заняты переводом, исправлением, историей и перемоткой"
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_and_matches_exact_chords() {
        let c = Chord::parse(" Ctrl + Shift + F12 ").unwrap();
        assert!(c.matches(0x7b, CTRL | SHIFT));
        assert!(!c.matches(0x7b, CTRL));
        assert_eq!(Chord::parse("Right Alt").unwrap().key, 0xa5);
        assert_eq!(Chord::parse("Ctrl+Win").unwrap(), CTRL_WIN);
        assert_eq!(Chord::parse("Windows + Control").unwrap(), CTRL_WIN);
    }
    #[test]
    fn rejects_ambiguous_conflicting_or_reserved_bindings() {
        for c in ["A", "Ctrl+Ctrl+A", "F25", "Win+L", "Alt+F4", "Ctrl++"] {
            assert!(Chord::parse(c).is_err(), "{c}");
        }
        assert!(validate_bindings("Ctrl+F8", "Ctrl+F8").is_err());
        assert!(validate_bindings("Alt+Shift+V", "Alt+U").is_err());
        assert!(validate_bindings("Alt+Q", "Alt+U").is_err());
        assert!(validate_bindings("Ctrl+Shift+Space", "Ctrl+Alt+T").is_ok());
        assert!(validate_bindings("Ctrl+Win", "Alt+U").is_ok());
        assert!(validate_bindings("F8", "Ctrl+Win").is_err());
    }
}
