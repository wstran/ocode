//! How many columns text takes on screen.

use unicode_width::UnicodeWidthChar;

/// The columns each char takes. An emoji may be built from several chars: what
/// follows a joiner and skin tones take none of their own, and the mark that
/// asks for the emoji form widens the narrow character before it.
pub fn columns(chars: impl IntoIterator<Item = char>) -> impl Iterator<Item = usize> {
    let mut before = ('\0', 0);

    chars.into_iter().map(move |ch| {
        let width = match ch {
            '\u{fe0f}' => usize::from(before.1 == 1),

            '\u{1f3fb}'..='\u{1f3ff}' if before.1 == 2 => 0,

            _ if before.0 == '\u{200d}' => 0,

            _ => ch.width().unwrap_or(0),
        };

        before = (ch, width);

        width
    })
}

pub fn width(text: &str) -> usize {
    columns(text.chars()).sum()
}

/// At most `max` columns of `text`, marking a cut with an ellipsis.
pub fn clip(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }

    let mut cut = String::new();

    let mut used = 0;

    for (ch, columns) in text.chars().zip(columns(text.chars())) {
        used += columns;

        if used >= max {
            break;
        }

        cut.push(ch);
    }

    cut.push('…');

    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_what_the_terminal_draws() {
        for (text, columns) in [
            ("abc", 3),
            ("Tiếng Việt", 10),
            // The same written with combining marks, as macOS names files.
            ("Tie\u{302}\u{301}ng Vie\u{323}\u{302}t", 10),
            ("日本", 4),
            ("✅", 2),
            ("⚠\u{fe0f}", 2),
            ("⚠", 1),
            ("👩\u{200d}💻", 2),
            ("👍🏽", 2),
            ("❤\u{fe0f}\u{200d}🔥", 2),
            ("🇻🇳", 2),
        ] {
            assert_eq!(width(text), columns, "{text:?}");
        }
    }

    #[test]
    fn a_cut_leaves_room_for_the_ellipsis() {
        assert_eq!(clip("abcdef", 6), "abcdef");

        assert_eq!(clip("abcdef", 5), "abcd…");

        assert_eq!(clip("日本語", 4), "日…", "a wide character is never cut in half");
    }
}
