//! Characters that nobody sees, or that only change how the text around them is shown. In a question they could hide a
//! part of what the person decides about, so they are written as their code. The list is shared with the window
//! (`hidden_chars.json`).

use std::fmt::Write as _;
use std::sync::OnceLock;

use serde::Deserialize;

const LIST: &str = include_str!("hidden_chars.json");

#[derive(Deserialize)]
struct List {
    ranges: Vec<(String, String)>,
}

/// First and last character of each range, in order.
fn ranges() -> &'static [(u32, u32)] {
    static RANGES: OnceLock<Vec<(u32, u32)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let list: List = serde_json::from_str(LIST).expect("the list is part of the program");
        let code = |hex: &str| u32::from_str_radix(hex, 16).expect("the list is in hex");
        let ranges = list.ranges.iter();
        ranges.map(|(a, b)| (code(a), code(b))).collect()
    })
}

pub(super) fn is_hidden(c: char) -> bool {
    let c = c as u32;
    // The first one of the list: most text is below it.
    c >= 0xad && ranges().iter().any(|(a, b)| (*a..=*b).contains(&c))
}

/// Writes the code of `c` to `out`, in lower case: `\u200b`, and `\u{e0041}` where it has more than four digits.
pub(super) fn write_code(out: &mut String, c: char) {
    let code = c as u32;
    let _ = if code > 0xffff {
        write!(out, "\\u{{{code:x}}}")
    } else {
        write!(out, "\\u{code:04x}")
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible(text: &str) -> String {
        let mut out = String::new();
        for c in text.chars() {
            if is_hidden(c) {
                write_code(&mut out, c);
            } else {
                out.push(c);
            }
        }
        out
    }

    /// The same examples are in `ConfirmSheet.test.tsx`.
    #[test]
    fn the_examples_of_the_list_read_as_they_say() {
        #[derive(Deserialize)]
        struct Examples {
            examples: Vec<(String, String)>,
        }
        let list: Examples = serde_json::from_str(LIST).unwrap();
        assert!(list.examples.len() >= 6);
        for (text, shown) in list.examples {
            assert_eq!(visible(&text), shown);
        }
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        for text in [
            "Send",
            "größer, naïve",
            "Привет",
            "日本語",
            "a\u{a0}b",
            "👍🏽",
            "❤\u{fe0f}",
        ] {
            assert_eq!(visible(text), text);
        }
        for (a, b) in ranges() {
            assert!(a <= b && *a >= 0xad);
        }
    }
}
