//! The screen shown while no file is open: the name written in binary digits,
//! and the keys to start with.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::highlight::{mix, UiPalette};
use crate::measure;

/// "ocode" in pixels, each drawn as two digits, which makes it square.
const WORD: [&str; 7] = [
    "......................#......",
    "......................#......",
    ".###...####..###...####..###.",
    "#...#.#.....#...#.#...#.#...#",
    "#...#.#.....#...#.#...#.#####",
    "#...#.#.....#...#.#...#.#....",
    ".###...####..###...####..###.",
];

const WORD_WIDTH: usize = WORD[0].len() * 2;

/// Rows of the word mirrored under it, each fainter than the one above.
const REFLECTION: usize = 3;

const TAGLINE: &str = "a fast terminal code reader & editor";

const KEYS: [[(&str, &str); 2]; 3] = [
    [("Enter", "browse files"), ("Ctrl+S", "save")],
    [("Ctrl+F", "find"), ("Ctrl+Z", "undo")],
    [("Ctrl+P", "read Markdown"), ("Ctrl+Q", "quit")],
];

/// Draw the screen. `formed` runs from 0.0, all noise, to 1.0, the word.
pub fn render(frame: &mut Frame, area: Rect, pal: UiPalette, formed: f32) {
    let width = area.width as usize;

    let height = area.height as usize;

    let mut lines: Vec<Line> = Vec::new();

    let below = 2 + KEYS.len() + 1;

    if width < WORD_WIDTH + 2 || height < WORD.len() + 2 + below {
        lines.push(small_word(pal));
    } else {
        lines.extend((0..WORD.len()).map(|y| word_row(y, pal, formed)));

        if height >= WORD.len() + REFLECTION + 3 + below {
            lines.push(Line::default());

            lines.extend((0..REFLECTION).map(|k| reflected_row(k, pal, formed)));
        }
    }

    lines.push(Line::default());

    lines.push(Line::styled(TAGLINE, Style::default().fg(pal.fg)));

    lines.push(Line::default());

    lines.extend(key_rows(pal));

    let top = height.saturating_sub(lines.len()) / 2;

    let area = Rect { y: area.y + top as u16, height: area.height - top as u16, ..area };

    frame.render_widget(Paragraph::new(lines).centered(), area);
}

fn small_word(pal: UiPalette) -> Line<'static> {
    let letters = "ocode".chars().enumerate().map(|(i, ch)| {
        let colour = mix(pal.accent, pal.second, i as f32 / 4.0);

        Span::styled(ch.to_string(), Style::default().fg(colour).add_modifier(Modifier::BOLD))
    });

    Line::from_iter(letters)
}

/// A number from 0.0 up to 1.0 that is always the same for the same cell.
fn scatter(x: usize, y: usize, turn: usize) -> f32 {
    let mut n = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263) ^ (turn as u32).wrapping_mul(2_246_822_519);

    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);

    ((n ^ (n >> 16)) & 0xffff) as f32 / 65_536.0
}

fn digit(x: usize, y: usize, turn: usize) -> &'static str {
    if scatter(x, y, turn + 1) < 0.5 { "0" } else { "1" }
}

fn is_lit(x: usize, y: usize) -> bool {
    WORD[y].as_bytes()[x / 2] == b'#'
}

/// The word's colour at a digit: a sweep from left to right, uneven like light
/// on water.
fn glow(x: usize, y: usize, pal: UiPalette) -> Color {
    let colour = mix(pal.accent, pal.second, x as f32 / (WORD_WIDTH - 1) as f32);

    mix(colour, pal.faint, scatter(x, y, 0).powi(2) * 0.4)
}

/// When a digit comes to rest: the word forms from left to right.
fn rests_at(x: usize, y: usize) -> f32 {
    0.2 + 0.5 * x as f32 / WORD_WIDTH as f32 + 0.3 * scatter(x, y, 7)
}

fn word_row(y: usize, pal: UiPalette, formed: f32) -> Line<'static> {
    let cells = (0..WORD_WIDTH).map(|x| {
        let rest = rests_at(x, y);

        if formed >= rest {
            return match is_lit(x, y) {
                true => Span::styled(digit(x, y, 0), Style::default().fg(glow(x, y, pal)).add_modifier(Modifier::BOLD)),

                false => Span::raw(" "),
            };
        }

        // Until then a digit flickers, thinning out where the word leaves gaps.
        let turn = 1 + (formed * 24.0) as usize;

        let near = formed / rest;

        let density = if is_lit(x, y) { 0.35 + 0.6 * near } else { 0.35 * (1.0 - near) };

        if scatter(x, y, turn) > density {
            return Span::raw(" ");
        }

        Span::styled(digit(x, y, turn), Style::default().fg(mix(pal.faint, glow(x, y, pal), near * 0.6)))
    });

    Line::from_iter(cells)
}

fn reflected_row(k: usize, pal: UiPalette, formed: f32) -> Line<'static> {
    let y = WORD.len() - 1 - k;

    let cells = (0..WORD_WIDTH).map(|x| {
        let broken = scatter(x, y, 3) < 0.12 + 0.22 * k as f32;

        if !is_lit(x, y) || broken || formed < rests_at(x, y) {
            return Span::raw(" ");
        }

        Span::styled(digit(x, y, 2), Style::default().fg(mix(glow(x, y, pal), pal.faint, 0.6 + 0.18 * k as f32)))
    });

    Line::from_iter(cells)
}

/// The keys in two columns, each lined up on its own.
fn key_rows(pal: UiPalette) -> Vec<Line<'static>> {
    let widest = |column: usize, part: fn(&(&'static str, &'static str)) -> &'static str| {
        KEYS.iter().map(|row| measure::width(part(&row[column]))).max().unwrap_or(0)
    };

    KEYS.iter()
        .map(|row| {
            let mut spans = Vec::new();

            for (column, (key, does)) in row.iter().enumerate() {
                let key_width = widest(column, |k| k.0);

                let does_width = widest(column, |k| k.1);

                if column > 0 {
                    spans.push(Span::raw("      "));
                }

                spans.push(Span::styled(format!("{key:>key_width$}"), Style::default().fg(pal.accent)));

                spans.push(Span::styled(format!("  {does:<does_width$}"), Style::default().fg(pal.dim)));
            }

            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_is_drawn_on_an_even_grid() {
        assert!(WORD.iter().all(|row| row.len() == WORD[0].len()));

        assert!((0..WORD_WIDTH).all(|x| (0..WORD.len()).all(|y| rests_at(x, y) <= 1.0)), "all of it is formed in the end");
    }
}
