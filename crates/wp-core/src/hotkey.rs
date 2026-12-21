//! Pure-Rust keyboard chord (`hotkey`) parser, normalizer, and fail-closed safety classifier.
//!
//! Zero Win32 dependency so chord validation, extended-key flags, hard-blocked OS/kill-switch
//! chords, and destructive/closing consent rules are deterministically unit-tested in `wp-core`.

use crate::error::{ErrorCode, WpError};

/// Win32 virtual-key descriptor for a single hotkey chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub vk: u16,
    pub extended: bool,
    pub name: &'static str,
}

/// Normalized, validated keyboard chord (`0..=4` modifiers + `1` main key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: KeySpec,
    pub canonical: String,
}

impl ParsedHotkey {
    /// Returns true for WinPercept's reserved emergency kill-switch (`Ctrl+Alt+Pause` / `Cancel`).
    pub fn is_kill_switch(&self) -> bool {
        self.ctrl && self.alt && matches!(self.key.vk, 0x13 | 0x03)
    }

    /// Returns true for OS security, lock, run, or admin chords blocked under `Standard`/`Readonly`.
    pub fn is_hard_blocked(&self) -> bool {
        if self.is_kill_switch() {
            return true;
        }
        // Ctrl+Alt+Delete, Ctrl+Shift+Esc, Win+L, Win+R, Win+X
        (self.ctrl && self.alt && self.key.vk == 0x2E)
            || (self.ctrl && self.shift && self.key.vk == 0x1B)
            || (self.win
                && !self.ctrl
                && !self.alt
                && !self.shift
                && matches!(self.key.name, "l" | "r" | "x"))
    }

    /// Returns true for destructive or closing shortcuts requiring explicit consent under `Standard`.
    pub fn is_destructive(&self) -> bool {
        matches!(
            self.canonical.as_str(),
            "delete"
                | "shift+delete"
                | "alt+f4"
                | "ctrl+w"
                | "ctrl+f4"
                | "ctrl+q"
                | "ctrl+shift+w"
                | "ctrl+shift+q"
        )
    }
}

/// Parse and normalize an explicit chord string such as `"ctrl+w"` or `"Shift+Delete"`.
pub fn parse_hotkey(raw: &str) -> Result<ParsedHotkey, WpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "hotkey must not be empty",
        ));
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut main_key: Option<KeySpec> = None;

    for part in trimmed.split('+') {
        let tok = part.trim().to_ascii_lowercase();
        if tok.is_empty() {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("invalid hotkey '{raw}': empty segment around '+'"),
            ));
        }
        match tok.as_str() {
            "ctrl" | "control" | "lctrl" => {
                if ctrl {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': duplicate modifier 'ctrl'"),
                    ));
                }
                ctrl = true;
            }
            "alt" | "menu" | "lalt" => {
                if alt {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': duplicate modifier 'alt'"),
                    ));
                }
                alt = true;
            }
            "shift" | "lshift" => {
                if shift {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': duplicate modifier 'shift'"),
                    ));
                }
                shift = true;
            }
            "win" | "meta" | "super" | "lwin" => {
                if win {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': duplicate modifier 'win'"),
                    ));
                }
                win = true;
            }
            other => {
                let spec = lookup_main_key(other).ok_or_else(|| {
                    WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': unknown key '{other}'"),
                    )
                })?;
                if main_key.is_some() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid hotkey '{raw}': multiple non-modifier keys"),
                    ));
                }
                main_key = Some(spec);
            }
        }
    }

    let key = main_key.ok_or_else(|| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("invalid hotkey '{raw}': missing non-modifier key"),
        )
    })?;

    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("ctrl");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    if win {
        parts.push("win");
    }
    parts.push(key.name);
    let canonical = parts.join("+");

    Ok(ParsedHotkey {
        ctrl,
        alt,
        shift,
        win,
        key,
        canonical,
    })
}

fn lookup_main_key(tok: &str) -> Option<KeySpec> {
    if tok.len() == 1 {
        let ch = tok.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            let vk = (ch.to_ascii_uppercase()) as u16;
            const LETTERS: [&str; 26] = [
                "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
                "q", "r", "s", "t", "u", "v", "w", "x", "y", "z",
            ];
            return Some(KeySpec {
                vk,
                extended: false,
                name: LETTERS[(ch - b'a') as usize],
            });
        }
        if ch.is_ascii_digit() {
            const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
            return Some(KeySpec {
                vk: ch as u16,
                extended: false,
                name: DIGITS[(ch - b'0') as usize],
            });
        }
    }

    let spec = match tok {
        "f1" => KeySpec {
            vk: 0x70,
            extended: false,
            name: "f1",
        },
        "f2" => KeySpec {
            vk: 0x71,
            extended: false,
            name: "f2",
        },
        "f3" => KeySpec {
            vk: 0x72,
            extended: false,
            name: "f3",
        },
        "f4" => KeySpec {
            vk: 0x73,
            extended: false,
            name: "f4",
        },
        "f5" => KeySpec {
            vk: 0x74,
            extended: false,
            name: "f5",
        },
        "f6" => KeySpec {
            vk: 0x75,
            extended: false,
            name: "f6",
        },
        "f7" => KeySpec {
            vk: 0x76,
            extended: false,
            name: "f7",
        },
        "f8" => KeySpec {
            vk: 0x77,
            extended: false,
            name: "f8",
        },
        "f9" => KeySpec {
            vk: 0x78,
            extended: false,
            name: "f9",
        },
        "f10" => KeySpec {
            vk: 0x79,
            extended: false,
            name: "f10",
        },
        "f11" => KeySpec {
            vk: 0x7A,
            extended: false,
            name: "f11",
        },
        "f12" => KeySpec {
            vk: 0x7B,
            extended: false,
            name: "f12",
        },
        "enter" | "return" => KeySpec {
            vk: 0x0D,
            extended: false,
            name: "enter",
        },
        "tab" => KeySpec {
            vk: 0x09,
            extended: false,
            name: "tab",
        },
        "esc" | "escape" => KeySpec {
            vk: 0x1B,
            extended: false,
            name: "esc",
        },
        "space" => KeySpec {
            vk: 0x20,
            extended: false,
            name: "space",
        },
        "backspace" | "back" => KeySpec {
            vk: 0x08,
            extended: false,
            name: "backspace",
        },
        "delete" | "del" => KeySpec {
            vk: 0x2E,
            extended: true,
            name: "delete",
        },
        "insert" | "ins" => KeySpec {
            vk: 0x2D,
            extended: true,
            name: "insert",
        },
        "home" => KeySpec {
            vk: 0x24,
            extended: true,
            name: "home",
        },
        "end" => KeySpec {
            vk: 0x23,
            extended: true,
            name: "end",
        },
        "pageup" | "pgup" => KeySpec {
            vk: 0x21,
            extended: true,
            name: "pageup",
        },
        "pagedown" | "pgdn" => KeySpec {
            vk: 0x22,
            extended: true,
            name: "pagedown",
        },
        "left" => KeySpec {
            vk: 0x25,
            extended: true,
            name: "left",
        },
        "up" => KeySpec {
            vk: 0x26,
            extended: true,
            name: "up",
        },
        "right" => KeySpec {
            vk: 0x27,
            extended: true,
            name: "right",
        },
        "down" => KeySpec {
            vk: 0x28,
            extended: true,
            name: "down",
        },
        "pause" => KeySpec {
            vk: 0x13,
            extended: false,
            name: "pause",
        },
        "cancel" => KeySpec {
            vk: 0x03,
            extended: false,
            name: "cancel",
        },
        "-" | "minus" => KeySpec {
            vk: 0xBD,
            extended: false,
            name: "minus",
        },
        "=" | "plus" | "equal" => KeySpec {
            vk: 0xBB,
            extended: false,
            name: "equal",
        },
        "[" => KeySpec {
            vk: 0xDB,
            extended: false,
            name: "[",
        },
        "]" => KeySpec {
            vk: 0xDD,
            extended: false,
            name: "]",
        },
        ";" => KeySpec {
            vk: 0xBA,
            extended: false,
            name: ";",
        },
        "'" => KeySpec {
            vk: 0xDE,
            extended: false,
            name: "'",
        },
        "," => KeySpec {
            vk: 0xBC,
            extended: false,
            name: ",",
        },
        "." => KeySpec {
            vk: 0xBE,
            extended: false,
            name: ".",
        },
        "/" => KeySpec {
            vk: 0xBF,
            extended: false,
            name: "/",
        },
        "\\" => KeySpec {
            vk: 0xDC,
            extended: false,
            name: "\\",
        },
        "`" => KeySpec {
            vk: 0xC0,
            extended: false,
            name: "`",
        },
        _ => return None,
    };
    Some(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_normalizes_and_classifies_safety_tiers() {
        let sd = parse_hotkey(" Shift + Del ").unwrap();
        assert_eq!(sd.canonical, "shift+delete");
        assert!(sd.key.extended);
        assert!(sd.is_destructive());
        assert!(!sd.is_hard_blocked());

        let cw = parse_hotkey("Control+W").unwrap();
        assert_eq!(cw.canonical, "ctrl+w");
        assert!(cw.is_destructive());

        let ks = parse_hotkey("alt+ctrl+pause").unwrap();
        assert_eq!(ks.canonical, "ctrl+alt+pause");
        assert!(ks.is_kill_switch());
        assert!(ks.is_hard_blocked());

        let cad = parse_hotkey("ctrl+alt+delete").unwrap();
        assert!(cad.is_hard_blocked());
        assert!(!cad.is_kill_switch());

        let win_l = parse_hotkey("win+l").unwrap();
        assert!(win_l.is_hard_blocked());

        let copy = parse_hotkey("Ctrl+C").unwrap();
        assert_eq!(copy.canonical, "ctrl+c");
        assert!(!copy.is_destructive());
        assert!(!copy.is_hard_blocked());

        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("ctrl+").is_err());
        assert!(parse_hotkey("ctrl+ctrl+a").is_err());
        assert!(parse_hotkey("ctrl+alt").is_err());
        assert!(parse_hotkey("ctrl+a+b").is_err());
        assert!(parse_hotkey("ctrl+nonexistentkey").is_err());
    }
}
