//! A shortcut as it is saved and shown to the windows: "ctrl+option+space".

use std::fmt;

/// `CGEventFlags` of the modifiers.
const SHIFT: u64 = 0x2_0000;
const CONTROL: u64 = 0x4_0000;
const OPTION: u64 = 0x8_0000;
const COMMAND: u64 = 0x10_0000;
pub const MODIFIERS: u64 = SHIFT | CONTROL | OPTION | COMMAND;

/// In the order they are written.
const NAMES: [(&str, u64); 4] = [
    ("ctrl", CONTROL),
    ("option", OPTION),
    ("shift", SHIFT),
    ("cmd", COMMAND),
];

/// Keys that may be part of one, with the key codes of macOS (by place on the keyboard).
const KEYS: [(&str, u16); 74] = [
    ("a", 0),
    ("b", 11),
    ("c", 8),
    ("d", 2),
    ("e", 14),
    ("f", 3),
    ("g", 5),
    ("h", 4),
    ("i", 34),
    ("j", 38),
    ("k", 40),
    ("l", 37),
    ("m", 46),
    ("n", 45),
    ("o", 31),
    ("p", 35),
    ("q", 12),
    ("r", 15),
    ("s", 1),
    ("t", 17),
    ("u", 32),
    ("v", 9),
    ("w", 13),
    ("x", 7),
    ("y", 16),
    ("z", 6),
    ("0", 29),
    ("1", 18),
    ("2", 19),
    ("3", 20),
    ("4", 21),
    ("5", 23),
    ("6", 22),
    ("7", 26),
    ("8", 28),
    ("9", 25),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
    ("f13", 105),
    ("f14", 107),
    ("f15", 113),
    ("f16", 106),
    ("f17", 64),
    ("f18", 79),
    ("f19", 80),
    ("f20", 90),
    ("space", 49),
    ("enter", 36),
    ("arrowleft", 123),
    ("arrowright", 124),
    ("arrowdown", 125),
    ("arrowup", 126),
    ("backquote", 50),
    ("minus", 27),
    ("equal", 24),
    ("comma", 43),
    ("period", 47),
    ("slash", 44),
    ("semicolon", 41),
    ("quote", 39),
    ("backslash", 42),
    ("bracketleft", 33),
    ("bracketright", 30),
    ("tab", 48),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    /// `CGEventFlags`.
    pub modifiers: u64,
    pub keycode: u16,
    key: &'static str,
}

impl Default for Shortcut {
    fn default() -> Shortcut {
        Shortcut {
            modifiers: CONTROL | OPTION,
            keycode: 49,
            key: "space",
        }
    }
}

impl Shortcut {
    /// An error is a sentence for the user.
    pub fn parse(text: &str) -> Result<Shortcut, String> {
        let (mut modifiers, mut key) = (0, None);
        for part in text.split('+').map(|p| p.trim().to_lowercase()) {
            let flag = match part.as_str() {
                "ctrl" | "control" => CONTROL,
                "option" | "alt" => OPTION,
                "shift" => SHIFT,
                "cmd" | "command" | "super" => COMMAND,
                name => {
                    let known = KEYS.iter().find(|k| k.0 == name);
                    let known = known.ok_or("This key cannot be part of a shortcut.")?;
                    if key.replace(known).is_some() {
                        return Err(
                            "A shortcut has one key besides Control, Option, Shift and Command."
                                .into(),
                        );
                    }
                    continue;
                }
            };
            modifiers |= flag;
        }
        let (key, keycode) =
            key.ok_or("A shortcut needs a key besides Control, Option, Shift and Command.")?;
        let function_key = key.len() > 1 && key.starts_with('f');
        if modifiers & !SHIFT == 0 && !function_key {
            // It would take away a key that is needed for typing.
            return Err("A shortcut needs Control, Option or Command.".into());
        }
        Ok(Shortcut {
            modifiers,
            keycode: *keycode,
            key,
        })
    }

    /// Is a key press with these `CGEventFlags` this shortcut?
    pub fn is(&self, keycode: i64, flags: u64) -> bool {
        keycode == i64::from(self.keycode) && flags & MODIFIERS == self.modifiers
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, flag) in NAMES {
            if self.modifiers & flag != 0 {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_is_read_however_it_is_written_and_shown_one_way() {
        for (text, shown) in [
            ("ctrl+option+space", "ctrl+option+space"),
            ("Shift + Cmd + K", "shift+cmd+k"),
            ("alt+control+1", "ctrl+option+1"),
            ("f13", "f13"),
        ] {
            assert_eq!(Shortcut::parse(text).unwrap().to_string(), shown);
        }
        assert_eq!(
            Shortcut::parse("ctrl+option+space").unwrap(),
            Shortcut::default()
        );
    }

    #[test]
    fn keys_that_are_needed_for_typing_are_refused() {
        for bad in [
            "space",
            "shift+a",
            "a",
            "f",
            "ctrl",
            "",
            "ctrl+a+b",
            "ctrl+escape",
            "ctrl+é",
        ] {
            assert!(Shortcut::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn every_key_is_known_to_the_shortcut_library() {
        for (name, _) in KEYS {
            let s = Shortcut::parse(&format!("ctrl+{name}"))
                .unwrap()
                .to_string();
            assert!(
                s.parse::<tauri_plugin_global_shortcut::Shortcut>().is_ok(),
                "{s}"
            );
        }
    }

    #[test]
    fn a_press_is_told_by_key_and_exact_modifiers() {
        let s = Shortcut::default();
        // Caps lock and the side of a modifier do not matter.
        assert!(s.is(49, CONTROL | OPTION | 0x1_0000 | 0x1));
        assert!(!s.is(49, CONTROL));
        assert!(!s.is(49, CONTROL | OPTION | SHIFT));
        assert!(!s.is(48, CONTROL | OPTION));
    }
}
