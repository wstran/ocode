use std::path::{Path, MAIN_SEPARATOR};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use crate::abbrev;
use crate::app::{destination, App, Destination, Focus};
use crate::buffer::{self, Buffer};
use crate::highlight::{mix, UiPalette};
use crate::complete;
use crate::icons;
use crate::lean::{Diagnostic, Severity};
use crate::measure::{self, clip};
use crate::media::{self, Media};
use crate::reader::View;
use crate::tree::Node;
use crate::welcome;

const TREE_WIDTH: u16 = 32;

/// The widest a formatted document is set: longer lines are hard to follow
/// from one to the next.
const PAGE_WIDTH: u16 = 96;

/// A run of status-bar text with its own style. The bar is assembled from a
/// list of these so each part (mode badge, path, warning) is colored on its own.
type Seg = (String, Style);

// Built with concat! so the leading indentation is part of each literal —
// a `\`-continuation would let Rust strip the spaces and flatten the preview.
const PREVIEW: &str = concat!(
    "// ocode — preview of this style\n",
    "use std::collections::HashMap;\n",
    "\n",
    "/// Greet a user by name.\n",
    "pub fn greet(name: &str, count: u32) -> String {\n",
    "    let mut seen: HashMap<&str, u32> = HashMap::new();\n",
    "    seen.insert(name, count);\n",
    "\n",
    "    if count > 0 {\n",
    "        format!(\"hi, {name}! x{count}\")\n",
    "    } else {\n",
    "        String::from(\"hello, world\")\n",
    "    }\n",
    "}\n",
);

/// A box with rounded corners.
fn pane(edge: Color) -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::default().fg(edge))
}

/// Line numbers: there to be looked up, not read.
fn number_colour(pal: UiPalette) -> Color {
    mix(pal.dim, pal.faint, 0.45)
}

pub fn render(frame: &mut Frame, app: &mut App) {
    let root = frame.area();

    if let Some(sel) = app.picker {
        let pal = app.highlighter.ui_palette_for(sel);

        render_picker(frame, app, root, pal);

        return;
    }

    let pal = app.highlighter.ui_palette();

    let chunks = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(root);

    let main = chunks[0];

    let status_area = chunks[1];

    let editor_area = if app.tree_visible {
        let cols = Layout::horizontal([Constraint::Length(TREE_WIDTH), Constraint::Min(0)]).split(main);

        render_tree(frame, app, cols[0], pal);

        cols[1]
    } else {
        app.tree_area = None;

        main
    };

    let editor_area = match infoview_width(app, editor_area.width) {
        Some(width) => {
            let cols = Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).split(editor_area);

            render_infoview(frame, app, cols[1], pal);

            cols[0]
        }

        None => {
            app.infoview_area = None;

            editor_area
        }
    };

    render_editor(frame, app, editor_area, pal);

    render_status(frame, app, status_area, pal);
}

/// The goals panel's width, when it is shown: beside a Lean file whose server
/// runs, unless the code would be left too narrow to work in.
fn infoview_width(app: &App, available: u16) -> Option<u16> {
    let lean_file = app.media.is_none() && app.buffer.as_ref().is_some_and(|b| b.is_lean() && !b.read_only);

    // With no Lean to run, the panel is where it says how to get it.
    let something_to_say = app.lean_here().is_some() || app.lean_missing;

    (app.infoview && lean_file && something_to_say && available >= 72)
        .then(|| (available * 2 / 5).clamp(30, 64))
}

/// Lean's view of the caret: the goals of the proof there, the type a term is
/// expected to have, and the full text of the messages on the caret's line.
/// The wheel scrolls it, and the bottom edge says when there is more.
fn render_infoview(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    let dim = Style::default().fg(pal.dim);

    let mut block = pane(pal.faint).title(Line::styled(" Lean ", dim));

    let inner = block.inner(area);

    app.infoview_area = Some((area.x, area.y, area.width, area.height));

    if inner.width < 4 || inner.height == 0 {
        frame.render_widget(block, area);

        return;
    }

    // One column of margin on each side.
    let text_area = Rect { x: inner.x + 1, width: inner.width - 2, ..inner };

    let lines = infoview_lines(app, text_area.width as usize, pal);

    let height = text_area.height as usize;

    app.infoview_scroll = app.infoview_scroll.min(lines.len().saturating_sub(height));

    let below = lines.len().saturating_sub(app.infoview_scroll + height);

    let marker = match (app.infoview_scroll > 0, below > 0) {
        (true, true) => format!(" ↑ ↓ {below} more "),

        (false, true) => format!(" ↓ {below} more "),

        (true, false) => " ↑ ".to_string(),

        (false, false) => String::new(),
    };

    if !marker.is_empty() {
        block = block.title_bottom(Line::styled(marker, dim));
    }

    frame.render_widget(block, area);

    let scroll = u16::try_from(app.infoview_scroll).unwrap_or(u16::MAX);

    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), text_area);
}

fn infoview_lines(app: &App, width: usize, pal: UiPalette) -> Vec<Line<'static>> {
    let heading = Style::default().fg(pal.accent).add_modifier(Modifier::BOLD);

    let dim = Style::default().fg(pal.dim);

    let mut out: Vec<Line<'static>> = Vec::new();

    if app.lean_here().is_none() && app.lean_missing {
        return install_lines(width, heading, pal);
    }

    let (Some(session), Some(buf)) = (app.lean_here(), app.buffer.as_ref()) else {
        return out;
    };

    if session.starting() {
        out.push(Line::styled("Lean is starting…", dim));

        if let Some(log) = session.last_log() {
            out.extend(wrap(&[(dim, log)], width));
        }

        return out;
    }

    // Goals read best in Lean's own colours: hypothesis names, types, `⊢`.
    let lean_code = |code: &str| -> Vec<Line<'static>> {
        app.highlighter
            .highlight_block(code, "lean", app.highlighter.current_theme())
            .iter()
            .flat_map(|spans| wrap(spans, width))
            .collect()
    };

    let goals = session.at_caret();

    match goals.and_then(|g| g.tactic.as_ref()) {
        Some(list) if list.is_empty() => {
            out.push(Line::styled("Goals", heading));

            out.push(Line::styled("No goals", Style::default().fg(pal.ok)));
        }

        Some(list) => {
            let title = if list.len() == 1 { "Goal".to_string() } else { format!("Goals ({})", list.len()) };

            out.push(Line::styled(title, heading));

            for (i, goal) in list.iter().enumerate() {
                if i > 0 {
                    out.push(Line::default());
                }

                out.extend(lean_code(goal));
            }
        }

        None => {}
    }

    if let Some(expected) = goals.and_then(|g| g.expected.as_ref()) {
        if !out.is_empty() {
            out.push(Line::default());
        }

        out.push(Line::styled("Expected type", heading));

        out.extend(lean_code(expected));
    }

    let len = buf.rope.len_chars();

    let here: Vec<&Diagnostic> = session
        .diagnostics()
        .iter()
        .filter(|d| {
            let first = buf.rope.char_to_line(d.start.min(len));

            let last = buf.rope.char_to_line(d.end.min(len));

            (first..=last).contains(&buf.cursor_line)
        })
        .collect();

    if !here.is_empty() {
        if !out.is_empty() {
            out.push(Line::default());
        }

        out.push(Line::styled("Messages", heading));

        for d in here {
            let label = match d.severity {
                Severity::Error => "error",

                Severity::Warning => "warning",

                Severity::Information => "info",

                Severity::Hint => "hint",
            };

            out.push(Line::styled(label, Style::default().fg(severity_colour(d.severity, pal))));

            for line in d.message.lines() {
                out.extend(wrap(&[(Style::default().fg(pal.fg), line.replace("[apply] ", ""))], width));
            }

            if d.suggests() {
                out.push(Line::styled("Ctrl+T applies it", dim));
            }
        }
    }

    if let Some(hover) = goals.and_then(|g| g.hover.as_ref()) {
        if !out.is_empty() {
            out.push(Line::default());
        }

        out.push(Line::styled("Under the caret", heading));

        out.extend(markdown_lines(hover, width, Style::default().fg(pal.fg), &lean_code));
    }

    if out.is_empty() {
        let hint = if session.checking() { "Checking…" } else { "Put the caret in a proof to see its goals." };

        out.extend(wrap(&[(dim, hint.to_string())], width));
    }

    out
}

/// What the panel says when Lean is not installed: what it would add, and the
/// two commands that get it, each on a line of its own so it can be copied.
fn install_lines(width: usize, heading: Style, pal: UiPalette) -> Vec<Line<'static>> {
    let text = Style::default().fg(pal.fg);

    let dim = Style::default().fg(pal.dim);

    let mut out = vec![Line::styled("Lean is not installed", heading)];

    let prose = |out: &mut Vec<Line<'static>>, words: &str, style: Style| {
        out.extend(wrap_words(words, width).into_iter().map(|row| Line::styled(row, style)));
    };

    prose(&mut out, "Errors, goals, names and suggestions here come from Lean itself, which is installed on its own. In a terminal:", text);

    out.push(Line::default());

    for command in ["brew install elan-init", "elan default stable"] {
        out.push(Line::styled(format!("  {command}"), Style::default().fg(pal.accent)));
    }

    out.push(Line::default());

    prose(&mut out, "then open this file again. The README has Lean's own installer, and how to start a project with Mathlib.", dim);

    out
}

/// Lean's hover Markdown as panel lines: code in Lean's colours, prose wrapped
/// at words, links reduced to their text and `***` rules to a blank line. Only
/// what Lean's hovers use is understood; anything else shows as written.
fn markdown_lines(
    markdown: &str,
    width: usize,
    prose: Style,
    lean_code: &dyn Fn(&str) -> Vec<Line<'static>>,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();

    let mut code: Option<String> = None;

    for line in markdown.lines() {
        let fence = line.trim_start().starts_with("```");

        match code.as_mut() {
            Some(block) if fence => {
                out.extend(lean_code(block.trim_end_matches('\n')));

                code = None;
            }

            Some(block) => {
                block.push_str(line);

                block.push('\n');
            }

            None if fence => code = Some(String::new()),

            None if matches!(line.trim(), "***" | "---" | "___") => out.push(Line::default()),

            None => {
                for row in wrap_words(&plain_markdown(line), width) {
                    out.push(Line::styled(row, prose));
                }
            }
        }
    }

    if let Some(block) = code {
        out.extend(lean_code(block.trim_end_matches('\n')));
    }

    // Rules and the blank lines around them would otherwise stack up.
    out.dedup_by(|a, b| a.width() == 0 && b.width() == 0);

    while out.last().is_some_and(|l| l.width() == 0) {
        out.pop();
    }

    out
}

/// One line of Markdown prose as plain text: `[text](url)` keeps its text, and
/// emphasis stars go, except inside backticks where `*` may be multiplication.
fn plain_markdown(line: &str) -> String {
    let mut out = String::with_capacity(line.len());

    let mut chars = line.chars().peekable();

    let mut in_code = false;

    while let Some(c) = chars.next() {
        match c {
            '`' => {
                in_code = !in_code;

                out.push(c);
            }

            '*' if !in_code => {}

            '[' if !in_code => {}

            ']' if !in_code && chars.peek() == Some(&'(') => {
                // Drop the link target, brackets nested in a URL included.
                let mut depth = 0;

                for t in chars.by_ref() {
                    match t {
                        '(' => depth += 1,

                        ')' if depth == 1 => break,

                        ')' => depth -= 1,

                        _ => {}
                    }
                }
            }

            _ => out.push(c),
        }
    }

    out
}

/// Greedy word wrap for prose. An empty line stays one empty line, and a word
/// longer than the width is split.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);

    let mut rows: Vec<String> = Vec::new();

    let mut row = String::new();

    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();

        while word.len() > width {
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }

            rows.push(word.drain(..width).collect());
        }

        let fits = row.is_empty() || row.chars().count() + 1 + word.len() <= width;

        if !fits {
            rows.push(std::mem::take(&mut row));
        }

        if !row.is_empty() {
            row.push(' ');
        }

        row.extend(word);
    }

    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }

    rows
}

/// Break styled text into lines at most `width` columns wide. A broken line
/// carries on indented, so it reads as one.
fn wrap(spans: &[(Style, String)], width: usize) -> Vec<Line<'static>> {
    const INDENT: &str = "  ";

    let width = width.max(INDENT.len() + 1);

    let mut lines: Vec<Line<'static>> = Vec::new();

    let mut current: Vec<Span<'static>> = Vec::new();

    let mut col = 0;

    for (style, text) in spans {
        let mut chunk = String::new();

        for ch in text.trim_end_matches(['\n', '\r']).chars() {
            if col == width {
                if !chunk.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut chunk), *style));
                }

                lines.push(Line::from(std::mem::take(&mut current)));

                current.push(Span::raw(INDENT));

                col = INDENT.len();
            }

            chunk.push(ch);

            col += 1;
        }

        if !chunk.is_empty() {
            current.push(Span::styled(chunk, *style));
        }
    }

    lines.push(Line::from(current));

    lines
}

fn render_picker(frame: &mut Frame, app: &App, area: Rect, pal: UiPalette) {
    let sel = app.picker.unwrap_or(0);

    let count = app.highlighter.theme_count();

    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(2),
    ])
    .split(area);

    let title = Line::from(Span::styled(
        format!("  ocode — choose a style ({count} available)"),
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
    ));

    frame.render_widget(Paragraph::new(title), rows[0]);

    let cols = Layout::horizontal([Constraint::Length(TREE_WIDTH), Constraint::Min(0)]).split(rows[1]);

    render_theme_list(frame, app, cols[0], sel, count, pal);

    render_preview(frame, app, cols[1], sel, pal);

    render_picker_footer(frame, rows[2], pal);
}

fn render_theme_list(frame: &mut Frame, app: &App, area: Rect, sel: usize, count: usize, pal: UiPalette) {
    let block = pane(pal.accent).title(format!(" Styles ({count}) "));

    let inner = block.inner(area);

    frame.render_widget(block, area);

    let visible = inner.height as usize;

    if visible == 0 {
        return;
    }

    let offset = if sel >= visible { sel + 1 - visible } else { 0 };

    let names = app.highlighter.theme_names();

    let end = (offset + visible).min(names.len());

    let lines: Vec<Line> = names[offset..end]
        .iter()
        .enumerate()
        .map(|(row, name)| {
            let i = offset + row;

            // Its own colours beside each name, so the list can be judged
            // without stepping through it.
            let own = app.highlighter.ui_palette_for(i);

            let swatch = [own.accent, own.second, own.ok, own.warn, own.err];

            let base = if i == sel { Style::default().bg(pal.selection) } else { Style::default() };

            let mut style = base.fg(pal.fg);

            if i == sel {
                style = style.add_modifier(Modifier::BOLD);
            }

            let room = (inner.width as usize).saturating_sub(swatch.len() + 3);

            let name = clip(name, room);

            let gap = " ".repeat(room.saturating_sub(measure::width(&name)) + 1);

            let mut spans = vec![
                Span::styled(if i == sel { "▌" } else { " " }, base.fg(pal.accent)),
                Span::styled(name, style),
                Span::styled(gap, base),
            ];

            spans.extend(swatch.map(|colour| Span::styled("●", base.fg(colour))));

            spans.push(Span::styled(" ", base));

            Line::from(spans)
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_preview(frame: &mut Frame, app: &App, area: Rect, sel: usize, pal: UiPalette) {
    let names = app.highlighter.theme_names();

    let tag = if app.highlighter.theme_is_dark(sel) { "dark" } else { "light" };

    let title = format!(" Preview · {} · {tag} ", names.get(sel).copied().unwrap_or(""));

    let block = pane(pal.faint).title(Line::styled(title, Style::default().fg(pal.dim)));

    let inner = block.inner(area);

    frame.render_widget(block, area);

    let blocks = app.highlighter.highlight_block(PREVIEW, "rs", sel);

    let num_w = blocks.len().to_string().len().max(2);

    let lines: Vec<Line> = blocks
        .iter()
        .enumerate()
        .map(|(i, spans)| {
            let mut out = vec![Span::styled(
                format!("{:>num_w$} ", i + 1),
                Style::default().fg(number_colour(pal)),
            )];

            out.extend(spans.iter().map(|(style, text)| Span::styled(text.clone(), *style)));

            Line::from(out)
        })
        .collect();

    // No background: only the syntax foreground colors are drawn, so the user's
    // own terminal background is preserved exactly as in the editor.
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_picker_footer(frame: &mut Frame, area: Rect, pal: UiPalette) {
    let keys = Line::from(Span::styled(
        "  ↑/↓ select     Enter apply & save     Esc quit",
        Style::default().fg(pal.fg),
    ));

    let info = Line::from(Span::styled(
        format!("  add .tmTheme files in {} · change later: ocode --style", crate::config::themes_dir_display()),
        Style::default().fg(pal.dim),
    ));

    frame.render_widget(Paragraph::new(vec![keys, info]), area);
}

fn render_tree(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    let focused = app.focus == Focus::Tree;

    let (edge, title) = if focused { (pal.accent, pal.accent) } else { (pal.faint, pal.dim) };

    let title = Style::default().fg(title).add_modifier(Modifier::BOLD);

    let block = pane(edge).title(Line::styled(format!(" {} ", clip(&app.tree.name, TREE_WIDTH as usize - 6)), title));

    let inner = block.inner(area);

    frame.render_widget(block, area);

    app.tree_area = Some((inner.x, inner.y, inner.width, inner.height));

    let visible = inner.height as usize;

    if visible == 0 {
        return;
    }

    // Never leave the window past the end (the list shrinks when a directory
    // collapses or files disappear).
    app.tree.scroll = app.tree.scroll.min(app.tree.nodes.len().saturating_sub(visible));

    // While the wheel is driving the list, stop chasing the selection.
    if !app.tree_scroll_free {
        if app.tree.selected < app.tree.scroll {
            app.tree.scroll = app.tree.selected;
        } else if app.tree.selected >= app.tree.scroll + visible {
            app.tree.scroll = app.tree.selected + 1 - visible;
        }
    }

    let end = (app.tree.scroll + visible).min(app.tree.nodes.len());

    let open = app.open_path();

    let lines: Vec<Line> = app.tree.nodes[app.tree.scroll..end]
        .iter()
        .enumerate()
        .map(|(row, node)| {
            let look = RowLook {
                selected: app.tree.scroll + row == app.tree.selected,
                focused,
                open: open == Some(node.path.as_path()),
                icons: app.icons,
            };

            tree_row(node, inner.width as usize, look, pal)
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), inner);
}

struct RowLook {
    selected: bool,

    /// Whether the keyboard is in the tree.
    focused: bool,

    /// Whether this is the file on screen.
    open: bool,

    icons: bool,
}

/// One entry of the tree across the whole pane, so the selected one reads as a
/// bar and not as a marked word.
fn tree_row(node: &Node, width: usize, look: RowLook, pal: UiPalette) -> Line<'static> {
    let base = if look.selected { Style::default().bg(pal.selection) } else { Style::default() };

    let (mark, mark_colour) = match (look.icons, node.is_dir) {
        (true, true) => icons::folder(node.expanded, pal),

        (true, false) => icons::file(&node.name, pal),

        (false, true) => (if node.expanded { '▾' } else { '▸' }, pal.second),

        (false, false) => (' ', pal.fg),
    };

    let colour = match (look.open, node.is_dir) {
        (true, _) => pal.accent,

        (false, true) => pal.second,

        (false, false) => pal.fg,
    };

    let hidden = node.name.starts_with('.') && !look.open;

    let mut style = base.fg(if hidden { mix(colour, pal.dim, 0.75) } else { colour });

    if look.selected {
        style = style.add_modifier(Modifier::BOLD);
    }

    let room = width.saturating_sub(3 + 2 * node.depth);

    let name = clip(&node.name, room);

    let rest = " ".repeat(room.saturating_sub(measure::width(&name)));

    Line::from(vec![
        Span::styled(if look.selected && look.focused { "▌" } else { " " }, base.fg(pal.accent)),
        Span::styled("│ ".repeat(node.depth), base.fg(pal.faint)),
        Span::styled(format!("{mark} "), base.fg(mark_colour)),
        Span::styled(name, style),
        Span::styled(rest, base),
    ])
}

/// A Markdown file as a page: a column of text no wider than reads well, in
/// the middle of the pane.
fn render_reader(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    app.editor_area = None;

    app.caret_cell = None;

    let query = app.search.as_ref().map(|s| s.query.clone()).unwrap_or_default();

    let Some(buf) = app.buffer.as_ref() else {
        return;
    };

    let width = area.width.saturating_sub(4).min(PAGE_WIDTH);

    if width == 0 || area.height < 2 {
        return;
    }

    let page = Rect { x: area.x + (area.width - width) / 2, y: area.y + 1, width, height: area.height - 1 };

    let highlighter = &app.highlighter;

    let view = View {
        width: width as usize,
        height: page.height as usize,
        theme: highlighter.current_theme(),
        pictures: app.pictures.generation,
    };

    let locate = |target: &str| match destination(target, &buf.path, &app.tree.root) {
        Destination::File(path, _) => Some(path),

        _ => None,
    };

    app.reader.lay_out(&buf.rope, view, pal, &mut app.pictures, locate);

    app.reader.paint(|code, tag| highlighter.highlight_tagged(code, tag));

    app.reader_area = Some((area.x, page.y, area.width, page.height));

    app.reader_left = page.x;

    let selected = selected_style(app, pal);

    let hits = app.reader.hits(&query);

    let lines: Vec<Line> = app
        .reader
        .on_screen()
        .map(|at| {
            let row = &app.reader.rows()[at];

            if row.picture.is_some_and(|picture| !app.pictures.ready(picture)) {
                return Line::default();
            }

            let pointed = row.links.iter().find(|(_, link)| Some(*link) == app.reader.pointed).map(|(r, _)| (r.start, r.end));

            let hits: Vec<(usize, usize)> = hits.iter().filter_map(|hit| app.reader.stretch_on(*hit, at)).collect();

            // The colour of a picture's cells says which picture it is.
            let selected = if row.picture.is_some() { Style { fg: None, ..selected } } else { selected };

            let marks = Marks {
                selection: app.reader.selected_on(at).or(pointed),
                selected,
                hits: &hits,
                hit: hit_style(pal),
                underlines: Vec::new(),
                guides: Vec::new(),
                guide: pal.guide,
            };

            Line::from(slice_spans(&row.spans, 0, usize::MAX, &marks))
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), page);
}

fn render_editor(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    app.reader_area = None;

    if app.reading_here() {
        return render_reader(frame, app, area, pal);
    }

    if app.media.is_some() {
        app.editor_area = None;

        render_media(frame, app, area, pal);

        return;
    }

    if app.buffer.is_none() {
        app.editor_area = None;

        welcome::render(frame, area, pal, app.intro_progress());

        return;
    }

    // Read before the buffer is borrowed mutably. Matches are recomputed per
    // visible line each frame rather than cached, so an edit, an undo or a
    // reload from disk can never leave stale positions painted on screen.
    let query = app
        .search
        .as_ref()
        .map(|s| s.query.clone())
        .filter(|q| !q.is_empty())
        .unwrap_or_default();

    let selected = selected_style(app, pal);

    // Lean's diagnostics belong to the file it checks; a library file being
    // read gets none of the project file's.
    let checking_here = app.lean_here().is_some();

    let Some(buf) = app.buffer.as_mut() else {
        return;
    };

    let lean = app.lean.as_ref().filter(|_| checking_here);

    let height = area.height as usize;

    let width = area.width as usize;

    if height == 0 || width == 0 {
        return;
    }

    app.page_rows = height;

    let total = buf.last_line() + 1;

    let num_w = total.to_string().len().max(3);

    // A Lean file keeps a column after the number for the mark of a
    // diagnostic, always, so the code never shifts when one comes or goes.
    let mark_w = usize::from(buf.is_lean());

    let gutter_w = num_w + mark_w + 1;

    let text_width = width.saturating_sub(gutter_w);

    app.editor_area = Some((area.x, area.y, area.width, area.height));

    app.gutter_w = gutter_w as u16;

    // While the wheel has scrolled away from the caret the view stays put; any
    // keystroke clears the flag and the caret pulls it back.
    if !app.scroll_free {
        scroll_into_view(buf, height, text_width);
    }

    let target = buf.scroll_row + height;

    app.highlighter.ensure(&mut buf.hl, &buf.rope, target);

    let mut lines: Vec<Line> = Vec::with_capacity(height);

    let last = buf.last_line();

    // Lean's diagnostics with the lines they span, worked out once a frame.
    // Positions are clamped: the text may have shrunk since they were sent.
    let len = buf.rope.len_chars();

    let diagnostics: Vec<(usize, usize, &Diagnostic)> = lean
        .map(|s| s.diagnostics())
        .unwrap_or_default()
        .iter()
        .map(|d| (buf.rope.char_to_line(d.start.min(len)), buf.rope.char_to_line(d.end.min(len)), d))
        .collect();

    for row in 0..height {
        let li = buf.scroll_row + row;

        if li > last {
            break;
        }

        let num_style = if li == buf.cursor_line {
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(number_colour(pal))
        };

        let gutter = Span::styled(format!("{:>w$}", li + 1, w = num_w), num_style);

        // The mark column shows the line's worst diagnostic, or that Lean is
        // still checking it.
        let worst = diagnostics
            .iter()
            .filter(|(first, last, _)| (*first..=*last).contains(&li))
            .map(|(_, _, d)| d.severity)
            .min();

        let marker = match worst {
            Some(severity) => Span::styled("●", Style::default().fg(severity_colour(severity, pal))),

            None if lean.is_some_and(|s| s.is_processing(li)) => Span::styled("│", Style::default().fg(pal.dim)),

            None => Span::raw(" "),
        };

        let mut spans = vec![gutter];

        if mark_w > 0 {
            spans.push(marker);
        }

        spans.push(Span::raw(" "));

        let sel = buf.selection_for_line(li);

        let hits = if query.is_empty() {
            Vec::new()
        } else {
            // Only scan as far as the rightmost visible column: a match that
            // starts past it cannot be seen, and this keeps a minified
            // one-megabyte line from being walked on every frame.
            let limit = buf.scroll_col + text_width;

            let text: String = buf
                .rope
                .line(li)
                .chars()
                .take_while(|c| *c != '\n')
                .take(limit)
                .collect();

            buffer::match_columns(&text, &query)
        };

        let line_start = buf.rope.line_to_char(li);

        let line_end = line_start + buf.line_len(li);

        // Each diagnostic is underlined in its colour, a zero-width one under
        // the character it points at.
        let mut underlines: Vec<(usize, usize, Option<Color>)> = diagnostics
            .iter()
            .filter(|(first, last, _)| (*first..=*last).contains(&li))
            .map(|(_, _, d)| {
                let start = d.start.clamp(line_start, line_end) - line_start;

                let end = d.end.clamp(line_start, line_end) - line_start;

                (start, end.max(start + 1), Some(severity_colour(d.severity, pal)))
            })
            .collect();

        // A Lean abbreviation being typed is underlined until it is replaced,
        // the way Lean's own editors mark it. It never spans a line break.
        if let Some(tracked) = &buf.abbrev {
            if tracked.start >= line_start && tracked.end() <= line_end {
                underlines.push((tracked.start - line_start, tracked.end() - line_start, None));
            }
        }

        let marks = Marks {
            selection: sel,
            selected,
            hits: &hits,
            hit: hit_style(pal),
            underlines,
            guides: buf.guides(li),
            guide: pal.guide,
        };

        if let Some(cached) = buf.hl.line(li) {
            spans.extend(slice_spans(cached, buf.scroll_col, text_width, &marks));
        }

        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), area);

    // A wheel scroll can leave the caret off screen; placing it then would
    // underflow, so the terminal cursor is simply hidden until it is back.
    let caret_visible = buf.cursor_line >= buf.scroll_row
        && buf.cursor_line < buf.scroll_row + height
        && buf.cursor_col >= buf.scroll_col
        && buf.cursor_col - buf.scroll_col < text_width.max(1);

    app.caret_cell = None;

    if app.focus == Focus::Editor && app.search.is_none() && caret_visible {
        let cx = area.x + gutter_w as u16 + (buf.cursor_col - buf.scroll_col) as u16;

        let cy = area.y + (buf.cursor_line - buf.scroll_row) as u16;

        frame.set_cursor_position((cx, cy));

        app.caret_cell = Some((cx, cy));
    }

    render_completion(frame, app, area, pal);

    render_choice(frame, app, area, pal);
}

/// The names Lean offers for the word being typed, in a box under the caret
/// (over it near the bottom), with the selected name's type along its foot.
fn render_completion(frame: &mut Frame, app: &App, area: Rect, pal: UiPalette) {
    let (Some(popup), Some(caret), Some(buf), Some(session)) =
        (app.completion.as_ref(), app.caret_cell, app.buffer.as_ref(), app.lean_here())
    else {
        return;
    };

    let Some((_, items)) = session.completions().filter(|_| popup.shown) else {
        return;
    };

    let rows: Vec<String> = popup
        .matches
        .iter()
        .skip(popup.scroll)
        .take(complete::ROWS)
        .filter_map(|&i| items.get(i))
        .map(|c| c.label.clone())
        .collect();

    let selected = popup.matches.get(popup.selected).and_then(|&i| items.get(i));

    let foot = selected.map(|c| c.detail.clone().unwrap_or_else(|| "…".to_string()));

    // Line the names up under the start of the word.
    let typed = buf.char_idx().saturating_sub(popup.start) as u16;

    let list = ListBox { rows: &rows, selected: popup.selected - popup.scroll, foot, back: typed };

    list_box(frame, area, caret, list, pal);
}

/// The suggestions from Lean to choose between, by their titles, at the caret.
fn render_choice(frame: &mut Frame, app: &App, area: Rect, pal: UiPalette) {
    let (Some(choice), Some(caret)) = (app.choice.as_ref(), app.caret_cell) else {
        return;
    };

    let first = choice.selected.saturating_sub(complete::ROWS - 1);

    let rows: Vec<String> =
        choice.actions.iter().skip(first).take(complete::ROWS).map(|a| a.title.clone()).collect();

    let foot = Some(format!("{} of {}  Enter applies", choice.selected + 1, choice.actions.len()));

    let list = ListBox { rows: &rows, selected: choice.selected - first, foot, back: 0 };

    list_box(frame, area, caret, list, pal);
}

/// What a list box under the caret shows.
struct ListBox<'a> {
    rows: &'a [String],

    /// The row drawn as selected.
    selected: usize,

    /// A dim line along the bottom.
    foot: Option<String>,

    /// How far left of the caret the rows' text starts.
    back: u16,
}

/// A bordered list under the caret, or over it near the bottom of `area`.
fn list_box(frame: &mut Frame, area: Rect, (cx, cy): (u16, u16), list: ListBox, pal: UiPalette) {
    let ListBox { rows, selected, foot, back } = list;

    let foot = foot.unwrap_or_default();

    let widest = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);

    let width = (widest.max(foot.chars().count().min(56)) + 4).clamp(24, 60).min(area.width as usize) as u16;

    let height = (rows.len() + 3) as u16;

    if area.height < height + 1 || width < 6 {
        return;
    }

    let x = cx.saturating_sub(back + 2).clamp(area.x, area.x + area.width - width);

    let y = if cy + 1 + height <= area.y + area.height { cy + 1 } else { cy.saturating_sub(height) };

    let rect = Rect { x, y, width, height };

    let inner = width as usize - 3;

    let mut lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(row, text)| {
            let style = if row == selected {
                Style::default().bg(pal.selection).fg(pal.fg)
            } else {
                Style::default().fg(pal.fg)
            };

            Line::styled(format!(" {:inner$}", clip(text, inner)), style)
        })
        .collect();

    lines.push(Line::styled(format!(" {}", clip(&foot, inner)), Style::default().fg(pal.dim)));

    frame.render_widget(Clear, rect);

    frame.render_widget(Paragraph::new(lines).block(pane(pal.dim)), rect);
}

fn render_media(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    let showing_picture = matches!(app.media, Some(Media::Image(_))) && !app.media_info;

    if showing_picture {
        // Leave the area blank; the run loop paints the image into it. This is
        // the editor pane, so it already sits clear of the sidebar and the
        // image is simply scaled into whatever width is left.
        app.image_cells = (area.width > 0 && area.height > 0)
            .then_some((area.x, area.y, area.width, area.height));

        return;
    }

    app.image_cells = None;

    render_inspector(frame, app, area, pal);
}

/// Metadata groups followed by the whole file in hex, as one scrollable page.
/// Only the visible rows are built, and for a binary only those bytes are read,
/// so opening a huge file costs the same as a small one.
fn render_inspector(frame: &mut Frame, app: &mut App, area: Rect, pal: UiPalette) {
    let height = area.height as usize;

    let width = area.width as usize;

    if height == 0 || width == 0 {
        return;
    }

    let body = height.saturating_sub(1).max(1);

    app.media_rows = body;

    let (mut meta, hex_rows) = match &app.media {
        Some(Media::Binary(doc)) => (media::meta_rows(&doc.meta), doc.hex_rows()),

        Some(Media::Image(doc)) => (media::meta_rows(&doc.meta), 0),

        None => return,
    };

    // Head the dump like any other block, so it does not begin abruptly.
    if hex_rows > 0 {
        meta.push(media::Row::Blank);

        meta.push(media::Row::Title("Bytes".to_string()));
    }

    let total = meta.len() as u64 + hex_rows;

    // Keep the last screenful reachable but never scroll past the end.
    let max_scroll = total.saturating_sub(body as u64);

    app.media_scroll = app.media_scroll.min(max_scroll);

    let first = app.media_scroll;

    // Pull only the bytes the visible hex rows need.
    if let Some(Media::Binary(doc)) = app.media.as_mut() {
        let hex_first = first.saturating_sub(meta.len() as u64);

        doc.ensure_window(hex_first, body + 1);
    }

    let label = Style::default().fg(pal.dim);

    let value = Style::default().fg(pal.fg);

    let title = Style::default().fg(pal.accent).add_modifier(Modifier::BOLD);

    // Line up the values in a column, but never let a long label crowd them out.
    let label_w = meta
        .iter()
        .filter_map(|r| match r {
            media::Row::Field(l, _) => Some(l.chars().count()),

            _ => None,
        })
        .max()
        .unwrap_or(0)
        .min(18);

    let mut lines: Vec<Line> = Vec::with_capacity(body);

    for i in 0..body as u64 {
        let row = first + i;

        if row >= total {
            break;
        }

        let line = if let Some(meta_row) = meta.get(row as usize) {
            match meta_row {
                media::Row::Title(text) => Line::from(Span::styled(format!("  {text}"), title)),

                media::Row::Field(l, v) => Line::from(vec![
                    Span::styled(format!("    {l:<label_w$}  "), label),
                    Span::styled(v.clone(), value),
                ]),

                media::Row::Blank => Line::from(""),
            }
        } else {
            let hex_row = row - meta.len() as u64;

            match &app.media {
                Some(Media::Binary(doc)) => {
                    let bytes = doc.hex_row(hex_row);

                    let (hex, ascii) = media::hex_line(hex_row * media::HEX_COLS as u64, bytes);

                    Line::from(vec![
                        Span::styled(hex, label),
                        Span::styled(ascii, value),
                    ])
                }

                _ => Line::from(""),
            }
        };

        lines.push(line);
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_status(frame: &mut Frame, app: &App, area: Rect, pal: UiPalette) {
    let width = area.width as usize;

    let badge = Style::default().fg(pal.accent).add_modifier(Modifier::BOLD);

    let text = Style::default().fg(pal.fg);

    let dim = Style::default().fg(pal.dim);

    let warn = Style::default().fg(pal.warn).add_modifier(Modifier::BOLD);

    let conflict = app.search.is_none() && app.buffer.as_ref().is_some_and(|b| b.disk_changed);

    let (left, right): (Vec<Seg>, Vec<Seg>) = if let Some(search) = &app.search {
        let left = vec![(" FIND  ".to_string(), badge), (search.query.clone(), text)];

        let caret = seg_len(&left);

        if caret < width {
            frame.set_cursor_position((area.x + caret as u16, area.y));
        }

        (left, vec![(" Enter: next match  Esc: close ".to_string(), dim)])
    } else if conflict {
        let buf = app.buffer.as_ref().unwrap();

        (
            vec![(
                format!(" ⚠ {} changed on disk — Ctrl+R reload · Ctrl+S overwrite", buf.file_name()),
                warn,
            )],
            vec![(format!("Ln {}, Col {} ", buf.cursor_line + 1, buf.cursor_col + 1), warn)],
        )
    } else if let Some(buf) = &app.buffer {
        let reading = app.reading_here();

        let mode = match app.focus {
            Focus::Tree => "TREE",

            Focus::Editor if reading => "VIEW",

            Focus::Editor if buf.read_only => "READ",

            Focus::Editor => "EDIT",
        };

        let mut left = vec![(format!(" {mode}  "), badge)];

        left.extend(path_segs(app, &buf.path, pal));

        if buf.modified {
            left.push((" ●".to_string(), warn));
        }

        if !app.status.is_empty() {
            left.push((format!("  {}", app.status), flash_style(app.status_ok, pal)));
        } else if let Some(target) = app.reader.pointed_at().filter(|_| reading) {
            left.push(("  Enter opens ".to_string(), dim));

            left.push((clip(target, 60), Style::default().fg(pal.accent)));
        } else if buf.is_markdown() {
            left.push((if reading { "  Ctrl+P: edit" } else { "  Ctrl+P: formatted" }.to_string(), dim));
        }

        let mut right = Vec::new();

        if reading {
            right.push((format!("{}% ", app.reader.progress()), dim));

            return render_bar(frame, area, left, right);
        }

        // In a Lean file: what an abbreviation being typed will become, or how
        // to type the symbol at the cursor.
        if let Some(hint) = abbrev::hint(buf) {
            right.push((format!("{hint}   "), text));
        }

        if let Some(seg) = lean_status(app, buf, pal) {
            right.push(seg);
        }

        right.push((format!("{} · Ln {}, Col {} ", buf.hl.syntax_name(), buf.cursor_line + 1, buf.cursor_col + 1), dim));

        (left, right)
    } else if let Some(m) = &app.media {
        let (path, info) = match m {
            Media::Image(d) => (
                &d.path,
                format!("{} · {}×{} · {}", d.format, d.width, d.height, media::human_size(d.byte_len)),
            ),

            Media::Binary(d) => (&d.path, format!("{} · {}", d.format, media::human_size(d.byte_len))),
        };

        // An image can flip to its metadata; a binary is already showing it.
        let hint = match m {
            Media::Image(_) if app.media_info => "  i: picture",

            Media::Image(_) => "  i: info",

            Media::Binary(_) => "",
        };

        let mut left = vec![(" VIEW  ".to_string(), badge)];

        left.extend(path_segs(app, path, pal));

        left.push((hint.to_string(), dim));

        (left, vec![(format!("{info} "), dim)])
    } else {
        let mode = if app.tree_visible { "TREE" } else { "HOME" };

        let mut left = vec![(format!(" {mode}  "), badge)];

        if app.status.is_empty() {
            left.push((app.tree.name.clone(), dim));
        } else {
            left.push((app.status.clone(), flash_style(app.status_ok, pal)));
        }

        (left, vec![(concat!("ocode ", env!("CARGO_PKG_VERSION"), " ").to_string(), dim)])
    };

    render_bar(frame, area, left, right);
}

fn render_bar(frame: &mut Frame, area: Rect, mut left: Vec<Seg>, right: Vec<Seg>) {
    let width = area.width as usize;

    // The folder is what a full bar can do without: it goes before the mode
    // and the file's name are cut into.
    let over = (seg_len(&left) + seg_len(&right) + 1).saturating_sub(width);

    if let Some((folder, _)) = left.get_mut(1).filter(|(t, _)| over > 0 && t.ends_with(MAIN_SEPARATOR)) {
        let keep = folder.chars().count().saturating_sub(over + 1);

        *folder = if keep > 0 { format!("…{}", folder.chars().skip(over + 1).collect::<String>()) } else { String::new() };
    }

    frame.render_widget(Paragraph::new(compose_bar(&left, &right, width)), area);
}

/// A path as the bar shows it: the folder set back, the name in front. Inside
/// the project it starts at the project's own folder, elsewhere at home.
fn path_segs(app: &App, path: &Path, pal: UiPalette) -> [Seg; 2] {
    let shown = match path.strip_prefix(&app.tree.root) {
        Ok(inside) => Path::new(&app.tree.name).join(inside),

        Err(_) => crate::config::from_home(path),
    };

    let folder = shown.parent().map(|p| p.display().to_string()).filter(|p| !p.is_empty());

    let folder = folder.map(|p| if p.ends_with(MAIN_SEPARATOR) { p } else { format!("{p}{MAIN_SEPARATOR}") });

    let name = shown.file_name().unwrap_or_default().to_string_lossy().into_owned();

    [(folder.unwrap_or_default(), Style::default().fg(pal.dim)), (name, Style::default().fg(pal.fg))]
}

fn severity_colour(severity: Severity, pal: UiPalette) -> Color {
    match severity {
        Severity::Error => pal.err,

        Severity::Warning => pal.warn,

        Severity::Information | Severity::Hint => pal.accent,
    }
}

/// What Lean has to say at the cursor: the diagnostic under it (or else on its
/// line), first line only, or that the server is starting or still checking.
fn lean_status(app: &App, buf: &Buffer, pal: UiPalette) -> Option<Seg> {
    let session = app.lean_here()?;

    let dim = Style::default().fg(pal.dim);

    if session.starting() {
        let doing = session.last_log().map(|l| format!(": {}", clip(&l, 40))).unwrap_or_default();

        return Some((format!("Lean starting{doing}   "), dim));
    }

    let at = buf.char_idx();

    let line = buf.cursor_line;

    let len = buf.rope.len_chars();

    let here = session
        .diagnostics()
        .iter()
        .filter(|d| d.start <= at && at <= d.end)
        .min_by_key(|d| d.severity)
        .or_else(|| {
            session.diagnostics().iter().filter(|d| buf.rope.char_to_line(d.start.min(len)) == line).min_by_key(|d| d.severity)
        });

    if let Some(d) = here {
        let label = match d.severity {
            Severity::Error => "error",

            Severity::Warning => "warning",

            Severity::Information => "info",

            Severity::Hint => "hint",
        };

        let text = clip(&headline(&d.message), 70);

        let key = if d.suggests() { "  (Ctrl+T)" } else { "" };

        return Some((format!("{label}: {text}{key}   "), Style::default().fg(severity_colour(d.severity, pal))));
    }

    session.checking().then(|| ("checking…   ".to_string(), dim))
}

/// The first line of a message, joined to the next when it only introduces it:
/// Lean writes `Try this:` on a line of its own, above the suggestion. The
/// `[apply]` marker is for editors with a clickable infoview.
fn headline(message: &str) -> String {
    let mut lines = message.lines().map(str::trim).filter(|l| !l.is_empty());

    let first = lines.next().unwrap_or_default();

    let line = match lines.next() {
        Some(next) if first.ends_with(':') => format!("{first} {next}"),

        _ => first.to_string(),
    };

    line.replace("[apply] ", "")
}

/// Green for a success flash, red for a lingering error (see `App::flash` /
/// `App::set_error`).
fn flash_style(ok: bool, pal: UiPalette) -> Style {
    if ok {
        Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(pal.err)
    }
}

/// Lay out a status bar exactly `width` columns wide from styled segments: pin
/// `right` to the right edge and truncate `left` from its head (keeping the
/// tail, e.g. the file name) when the two would not fit. No background is drawn,
/// so the terminal's own background and any transparency show through.
fn compose_bar(left: &[Seg], right: &[Seg], width: usize) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }

    let right_w = seg_len(right).min(width);

    let avail = width - right_w;

    let left_len = seg_len(left);

    let mut spans: Vec<Span<'static>> = Vec::new();

    if left_len <= avail {
        for (t, s) in left {
            spans.push(Span::styled(t.clone(), *s));
        }

        spans.push(Span::raw(" ".repeat(avail - left_len)));
    } else if avail > 1 {
        // Cut from the head, keeping a space before the right side so the two
        // never run together.
        spans.push(Span::raw("…"));

        spans.extend(tail_spans(left, avail - 2));

        spans.push(Span::raw(" "));
    }

    spans.extend(tail_spans(right, right_w));

    Line::from(spans)
}

fn seg_len(segs: &[Seg]) -> usize {
    segs.iter().map(|(t, _)| t.chars().count()).sum()
}

/// The last `keep` characters of a styled segment list, preserving each
/// segment's style and splitting the boundary segment.
fn tail_spans(segs: &[Seg], keep: usize) -> Vec<Span<'static>> {
    if keep == 0 {
        return Vec::new();
    }

    let skip = seg_len(segs).saturating_sub(keep);

    let mut out: Vec<Span<'static>> = Vec::new();

    let mut idx = 0;

    for (text, style) in segs {
        let seg_start = idx;

        idx += text.chars().count();

        if idx <= skip {
            continue;
        }

        let start_in_seg = skip.saturating_sub(seg_start);

        let kept: String = text.chars().skip(start_in_seg).collect();

        if !kept.is_empty() {
            out.push(Span::styled(kept, *style));
        }
    }

    out
}

fn scroll_into_view(buf: &mut Buffer, height: usize, text_width: usize) {
    if buf.cursor_line < buf.scroll_row {
        buf.scroll_row = buf.cursor_line;
    } else if buf.cursor_line >= buf.scroll_row + height {
        buf.scroll_row = buf.cursor_line + 1 - height;
    }

    if text_width == 0 {
        return;
    }

    if buf.cursor_col < buf.scroll_col {
        buf.scroll_col = buf.cursor_col;
    } else if buf.cursor_col >= buf.scroll_col + text_width {
        buf.scroll_col = buf.cursor_col + 1 - text_width;
    }
}

/// What is drawn over the highlighted text of one line, in line-relative char
/// columns.
struct Marks<'a> {
    selection: Option<(usize, usize)>,

    selected: Style,

    hits: &'a [(usize, usize)],

    hit: Style,

    /// Column ranges to underline, in a colour of their own or the text's.
    underlines: Vec<(usize, usize, Option<Color>)>,

    /// Columns to draw an indent guide in, where the line has nothing else.
    guides: Vec<usize>,

    guide: Color,
}

/// While finding, the selection is the match found last and stands out from the
/// others; at other times the text keeps its own colours in it.
fn selected_style(app: &App, pal: UiPalette) -> Style {
    if app.search.is_some() { Style::default().bg(pal.accent).fg(pal.ink) } else { Style::default().bg(pal.selection) }
}

fn hit_style(pal: UiPalette) -> Style {
    Style::default().bg(pal.search_match).fg(pal.fg)
}

/// Take the slice of highlighted spans visible in `[start, start + width)`
/// display columns, expanding tabs to a single space so columns stay aligned
/// with the cursor (which counts one column per char), and apply `marks`: the
/// selection background, the search-match tint, the underlines and the guides.
fn slice_spans(spans: &[(Style, String)], start: usize, width: usize, marks: &Marks) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();

    if width == 0 {
        return out;
    }

    let stop = start.saturating_add(width);

    let mut col = 0usize;

    let mut chunk = String::new();

    let mut chunk_style: Option<Style> = None;

    'outer: for (style, text) in spans {
        for ch in text.chars() {
            if col >= stop {
                break 'outer;
            }

            if col >= start {
                // The selection marks the current match, so it wins over the
                // plain-match tint wherever both cover a cell.
                let mut cell_style = if marks.selection.is_some_and(|(a, b)| col >= a && col < b) {
                    style.patch(marks.selected)
                } else if marks.hits.iter().any(|(a, b)| col >= *a && col < *b) {
                    style.patch(marks.hit)
                } else {
                    *style
                };

                for (a, b, colour) in &marks.underlines {
                    if col >= *a && col < *b {
                        cell_style = cell_style.add_modifier(Modifier::UNDERLINED);

                        if let Some(colour) = colour {
                            cell_style = cell_style.underline_color(*colour);
                        }
                    }
                }

                let guided = ch == ' ' && marks.guides.contains(&col);

                if guided {
                    cell_style = cell_style.fg(marks.guide);
                }

                if chunk_style != Some(cell_style) {
                    flush_chunk(&mut out, &mut chunk, chunk_style);

                    chunk_style = Some(cell_style);
                }

                chunk.push(if guided { '│' } else if ch == '\t' { ' ' } else { ch });
            }

            col += 1;
        }
    }

    flush_chunk(&mut out, &mut chunk, chunk_style);

    // A blank line has no text to hold its guides, so they follow it.
    let end = col.max(start);

    let mut at = end;

    for guide in marks.guides.iter().filter(|g| (end..stop).contains(g)) {
        out.push(Span::raw(" ".repeat(guide - at)));

        out.push(Span::styled("│", Style::default().fg(marks.guide)));

        at = guide + 1;
    }

    out
}

fn flush_chunk(out: &mut Vec<Span<'static>>, chunk: &mut String, style: Option<Style>) {
    if let Some(style) = style {
        if !chunk.is_empty() {
            out.push(Span::styled(std::mem::take(chunk), style));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::{Color, Modifier};

    use crate::app::App;

    fn render_to_string(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();

        terminal.draw(|frame| super::render(frame, app)).unwrap();

        format!("{}", terminal.backend())
    }

    #[test]
    fn hover_markdown_reads_as_lean_code_and_prose() {
        use ratatui::style::Style;
        use ratatui::text::Line;

        // What Lean 4.35 sends for `Nat.succ`, verbatim.
        let hover = "```lean\nNat.succ (n : Nat) : Nat\n```\n***\nThe successor of a natural number `n`.\n\nUsing `Nat.succ n` should usually be avoided in favor of `n + 1`, which is the [simp normal\nform](https://lean-lang.org/doc/reference/4.35.0/find/?domain=Verso.Genre.Manual.section&name=simp-normal-forms).\n\n***\n*import Init.Prelude*";

        let code = |c: &str| vec![Line::from(format!("CODE {c}"))];

        let lines: Vec<String> = super::markdown_lines(hover, 40, Style::default(), &code).iter().map(|l| l.to_string()).collect();

        assert_eq!(lines[0], "CODE Nat.succ (n : Nat) : Nat", "the signature goes to the Lean colouring");

        assert!(lines.iter().all(|l| l.chars().count() <= 40 || l.starts_with("CODE")), "{lines:#?}");

        let text = lines.join("\n");

        assert!(text.contains("simp normal") && !text.contains("https://"), "a link keeps its text: {text}");

        assert!(text.ends_with("import Init.Prelude"), "emphasis stars go: {text}");

        assert!(!lines.windows(2).any(|w| w[0].is_empty() && w[1].is_empty()), "no stacked blank lines: {lines:#?}");
    }

    /// A left side too long for the bar is cut from its head and still keeps a
    /// space before the right side.
    #[test]
    fn a_cut_status_keeps_a_gap_before_the_right_side() {
        use ratatui::style::Style;

        let left = vec![("a long message that cannot fit".to_string(), Style::default())];

        let right = vec![("Ln 1, Col 1 ".to_string(), Style::default())];

        let line = super::compose_bar(&left, &right, 30).to_string();

        assert_eq!(line.chars().count(), 30);

        assert!(line.ends_with(" Ln 1, Col 1 ") && line.starts_with('…'), "{line:?}");
    }

    /// With no Lean installed, a Lean file's panel says how to get it.
    #[test]
    fn a_lean_file_without_lean_says_how_to_install_it() {
        let path = std::env::temp_dir().join("ocode_render_no_lean.lean");

        fs::write(&path, "theorem t : True := trivial\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.lean_missing = true;

        let screen = render_to_string(&mut app, 120, 16);

        assert!(screen.contains("Lean is not installed"), "{screen}");

        assert!(screen.contains("brew install elan-init") && screen.contains("elan default stable"), "{screen}");

        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_suggestion_reads_on_one_line() {
        assert_eq!(super::headline("Try this:\n  [apply] exact t a b"), "Try this: exact t a b");

        assert_eq!(super::headline("Type mismatch\n  true\nhas type"), "Type mismatch", "a plain message keeps its first line");
    }

    #[test]
    fn plain_markdown_keeps_stars_inside_code() {
        assert_eq!(super::plain_markdown("**bold** and `n * m` and [x](http://a.b/(c))."), "bold and `n * m` and x.");
    }

    #[test]
    fn wrap_breaks_long_lines_and_indents_the_rest() {
        use ratatui::style::Style;

        let lines = super::wrap(&[(Style::default(), "abcdefghij".to_string())], 4);

        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();

        assert_eq!(text, ["abcd", "  ef", "  gh", "  ij"]);

        let short = super::wrap(&[(Style::default(), "⊢ p".to_string())], 40);

        assert_eq!(short.len(), 1, "a line that fits stays whole");
    }

    /// A Lean abbreviation being typed is underlined in place, and the status
    /// bar says what it will become.
    #[test]
    fn a_lean_abbreviation_is_underlined_and_explained() {
        let path = std::env::temp_dir().join("ocode_render_abbrev.lean");

        fs::write(&path, "").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        for ch in "x \\al".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }

        let mut terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        let screen = terminal.backend().buffer();

        let underlined = |x: u16| screen.cell((x, 0)).unwrap().modifier.contains(Modifier::UNDERLINED);

        // A three-digit number, the mark column of a Lean file and a space put
        // column 0 of the text at x = 5.
        assert!((7..10).all(underlined), "\\al is underlined");

        assert!(!underlined(5) && !underlined(6) && !underlined(10), "and nothing else is");

        let status: String = (0..100).map(|x| screen.cell((x, 4)).unwrap().symbol().to_string()).collect();

        assert!(status.contains("\\al → ∀"), "status bar: {status}");

        let _ = fs::remove_file(path);
    }

    #[test]
    fn editor_renders_code_with_line_numbers() {
        let path = std::env::temp_dir().join("ocode_render_test.py");

        fs::write(&path, "def greet(name):\n    return name\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        let screen = render_to_string(&mut app, 80, 24);

        assert!(screen.contains("def greet"), "code not rendered:\n{screen}");

        assert!(screen.contains("return name"), "second line missing");

        assert!(screen.contains("Ln 1, Col 1"), "status line missing");

        let _ = fs::remove_file(path);
    }

    /// Every occurrence is tinted while the find bar is open, and the current
    /// match (the selection) is tinted differently so it stands out among them.
    #[test]
    fn find_highlights_every_match_and_marks_the_current_one() {
        let path = std::env::temp_dir().join("ocode_find_render.txt");

        fs::write(&path, "foo and foo\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('f'),
            crossterm::event::KeyModifiers::CONTROL,
        ));

        for c in "foo".chars() {
            app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(c)));
        }

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter));

        let (w, h) = (40u16, 4u16);

        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        let buffer = terminal.backend().buffer();

        // Gutter is three digits plus a space, so text starts at column 4.
        let bg_at = |x: u16| buffer.cell((x, 0)).unwrap().bg;

        let current = bg_at(4); // first "foo", the hit Enter landed on

        let other = bg_at(12); // second "foo" at column 8 of the text

        let plain = bg_at(7); // the space after the first "foo"

        assert_ne!(current, Color::Reset, "the current match is tinted");

        assert_ne!(other, Color::Reset, "the other match is tinted too");

        assert_ne!(current, other, "and the current match is told apart from it");

        assert_eq!(plain, Color::Reset, "text outside a match keeps the terminal background");

        let _ = fs::remove_file(path);
    }

    /// Jumping to a match below the fold has to bring the view with it, or the
    /// caret lands somewhere the user cannot see.
    #[test]
    fn find_scrolls_the_view_to_a_match_off_screen() {
        let path = std::env::temp_dir().join("ocode_find_scroll.txt");

        let mut text: String = (0..60).map(|i| format!("line {i}\n")).collect();

        text.push_str("needle here\n");

        fs::write(&path, &text).unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        assert_eq!(app.buffer.as_ref().unwrap().scroll_row, 0);

        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('f'),
            crossterm::event::KeyModifiers::CONTROL,
        ));

        for c in "needle".chars() {
            app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(c)));
        }

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter));

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!(buf.cursor_line, 60, "the caret is on the match");

        assert!(buf.scroll_row > 0, "and the view followed it down");

        let screen = format!("{}", terminal.backend());

        assert!(screen.contains("needle here"), "the match is on screen:\n{screen}");

        let _ = fs::remove_file(path);
    }

    /// Closing the find bar must take the tint with it.
    #[test]
    fn closing_find_clears_the_match_tint() {
        let path = std::env::temp_dir().join("ocode_find_clear.txt");

        fs::write(&path, "foo and foo\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('f'),
            crossterm::event::KeyModifiers::CONTROL,
        ));

        for c in "foo".chars() {
            app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(c)));
        }

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc));

        let mut terminal = Terminal::new(TestBackend::new(40, 4)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        let buffer = terminal.backend().buffer();

        assert_eq!(
            buffer.cell((12, 0)).unwrap().bg,
            Color::Reset,
            "no tint remains once find is closed"
        );

        let _ = fs::remove_file(path);
    }

    #[test]
    fn status_bar_paints_no_opaque_background() {
        let path = std::env::temp_dir().join("ocode_status_bg.rs");

        fs::write(&path, "fn main() {}\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        let (w, h) = (80u16, 6u16);

        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        let buffer = terminal.backend().buffer();

        // The status bar is the last row; every cell must keep the terminal's
        // own background (Reset) so transparency is preserved.
        for x in 0..w {
            let bg = buffer.cell((x, h - 1)).unwrap().bg;

            assert_eq!(bg, Color::Reset, "status cell at x={x} paints an opaque background {bg:?}");
        }

        let _ = fs::remove_file(path);
    }

    #[test]
    fn render_records_the_editor_area_for_mouse_mapping() {
        let path = std::env::temp_dir().join("ocode_mouse_area.rs");

        fs::write(&path, "fn main() {}\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        let _ = render_to_string(&mut app, 80, 6);

        let area = app.editor_area.expect("editor area recorded for the mouse");

        assert_eq!(area, (0, 0, 80, 5), "status bar takes the last row");

        assert_eq!(app.gutter_w, 4, "3-digit line numbers plus a space");

        let _ = fs::remove_file(path);
    }

    /// A binary opens straight into the inspector: what the file is, then the
    /// whole thing in hex.
    #[test]
    fn binary_shows_metadata_then_hex() {
        let dir = std::env::temp_dir().join("ocode_inspect_bin");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("thing.bin");

        // A gzip header, so there is something to report beyond name and size.
        let mut bytes = vec![0x1f, 0x8b, 0x08, 0x00];

        bytes.extend((0..4000u32).map(|i| (i % 256) as u8));

        fs::write(&path, &bytes).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        // Wide enough that the status bar keeps its badge: a narrower terminal
        // legitimately truncates the left side to save the file name.
        let screen = render_to_string(&mut app, 130, 24);

        assert!(screen.contains("gzip"), "the format is named:\n{screen}");

        assert!(screen.contains("thing.bin"), "the file is named");

        assert!(screen.contains("00000000"), "the hex dump starts at the top of the file");

        assert!(screen.contains(" VIEW "), "status bar marks the view");

        let _ = fs::remove_dir_all(dir);
    }

    /// Paging must reach the tail of a file too large to hold on one screen,
    /// and stop there rather than scrolling into blank space.
    #[test]
    fn inspector_scrolls_to_the_end_and_stops() {
        let dir = std::env::temp_dir().join("ocode_inspect_scroll");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("big.bin");

        let len = 40_000usize;

        fs::write(&path, (0..len).map(|i| (i % 251) as u8).collect::<Vec<u8>>()).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        let _ = render_to_string(&mut app, 90, 20);

        // End: the last row of the file has to be on screen.
        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::End));

        let screen = render_to_string(&mut app, 90, 20);

        let last_offset = format!("{:08x}", (len - 1) / 16 * 16);

        assert!(screen.contains(&last_offset), "the final row {last_offset} is shown:\n{screen}");

        let settled = app.media_scroll;

        // Pressing End again must not run past the end.
        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::End));

        let _ = render_to_string(&mut app, 90, 20);

        assert_eq!(app.media_scroll, settled, "already at the end, so nothing moves");

        // Home returns to the first row.
        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Home));

        let screen = render_to_string(&mut app, 90, 20);

        assert_eq!(app.media_scroll, 0);

        assert!(screen.contains("00000000"), "back at the start of the file");

        let _ = fs::remove_dir_all(dir);
    }

    /// An image shows the picture; `i` swaps it for what the file says about
    /// itself, and back.
    #[test]
    fn i_toggles_an_image_between_picture_and_metadata() {
        let dir = std::env::temp_dir().join("ocode_inspect_img");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("p.png");

        let mut img = image::RgbaImage::new(9, 4);

        for px in img.pixels_mut() {
            *px = image::Rgba([10, 20, 30, 255]);
        }

        image::DynamicImage::ImageRgba8(img).save(&path).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        let _ = render_to_string(&mut app, 80, 14);

        assert!(app.image_cells.is_some(), "the picture is painted by default");

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('i')));

        let screen = render_to_string(&mut app, 80, 14);

        assert!(app.image_cells.is_none(), "the picture gives way to the metadata");

        assert!(screen.contains("9 x 4 px"), "real dimensions are reported:\n{screen}");

        assert!(screen.contains("truecolour"), "the colour type comes from the PNG header");

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('i')));

        let _ = render_to_string(&mut app, 80, 14);

        assert!(app.image_cells.is_some(), "and back to the picture");

        let _ = fs::remove_dir_all(dir);
    }

    /// An image opened with the sidebar up must still be painted, in the editor
    /// pane beside the tree rather than suppressed.
    #[test]
    fn image_renders_beside_an_open_sidebar() {
        let dir = std::env::temp_dir().join("ocode_img_sidebar");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("p.png");

        let mut img = image::RgbaImage::new(20, 10);

        for px in img.pixels_mut() {
            *px = image::Rgba([10, 20, 30, 255]);
        }

        image::DynamicImage::ImageRgba8(img).save(&path).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        app.tree_visible = true;

        let _ = render_to_string(&mut app, 80, 10);

        let cells = app.image_cells.expect("image still painted with the tree open");

        assert_eq!(cells.0, 32, "placed to the right of the 32-column sidebar");

        assert_eq!(cells.2, 48, "and given the remaining width");

        let _ = fs::remove_dir_all(dir);
    }

    fn write_png(path: &std::path::Path, w: u32, h: u32) {
        let mut img = image::RgbaImage::new(w, h);

        for px in img.pixels_mut() {
            *px = image::Rgba([10, 20, 30, 255]);
        }

        image::DynamicImage::ImageRgba8(img).save(path).unwrap();
    }

    fn left_click(column: u16, row: u16) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    /// Two images opened one after the other land on the same pane box, so the
    /// placement has to differ by image or the run loop skips the repaint and
    /// leaves the first one on screen.
    #[test]
    fn switching_images_changes_the_placement() {
        let dir = std::env::temp_dir().join("ocode_img_switch");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        // Same size on purpose: identical cell box, so only the image differs.
        write_png(&dir.join("a.png"), 20, 10);

        write_png(&dir.join("b.png"), 20, 10);

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter));

        // Render once so the sidebar geometry clicks map against is real.
        let _ = render_to_string(&mut app, 80, 12);

        let (_, ty, _, _) = app.tree_area.expect("sidebar recorded");

        let row_of = |app: &App, name: &str| {
            let idx = app.tree.nodes.iter().position(|n| n.name == name).expect("row");

            ty + (idx - app.tree.scroll) as u16
        };

        // Two clicks to open: the first only selects.
        let ra = row_of(&app, "a.png");

        app.on_mouse(left_click(2, ra));

        app.on_mouse(left_click(2, ra));

        let _ = render_to_string(&mut app, 80, 12);

        let first = app.image_placement().expect("a.png placed");

        let rb = row_of(&app, "b.png");

        app.on_mouse(left_click(2, rb));

        app.on_mouse(left_click(2, rb));

        let _ = render_to_string(&mut app, 80, 12);

        let second = app.image_placement().expect("b.png placed");

        assert_eq!(first.1, second.1, "same geometry: the box alone cannot tell them apart");

        assert_ne!(first, second, "so the placement must differ by image");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn image_is_centered_in_the_pane() {
        let dir = std::env::temp_dir().join("ocode_img_center");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        let path = dir.join("wide.png");

        // 2:1 pixels means 4 cells wide per cell tall, so an 11-row pane fits
        // 44 columns of image inside 80, leaving 36 columns to split evenly.
        write_png(&path, 20, 10);

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        let _ = render_to_string(&mut app, 80, 12);

        let (_, (x, y, cols, rows)) = app.image_placement().expect("image placed");

        assert_eq!((cols, rows), (44, 11), "fitted to the pane, aspect preserved");

        assert_eq!(x, (80 - 44) / 2, "centered horizontally");

        assert_eq!(y, 0, "full height, so nothing to centre vertically");

        let _ = fs::remove_dir_all(dir);
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.on_key(KeyEvent::new(code, modifiers));
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });
    }

    const LEFT: MouseEventKind = MouseEventKind::Down(MouseButton::Left);

    /// A folder of files with one of them open, and no picker in the way.
    fn open_in(name: &str, files: &[(&str, &str)]) -> (PathBuf, App) {
        let dir = std::env::temp_dir().join(format!("ocode_page_{name}"));

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        for (file, text) in files {
            fs::write(dir.join(file), text).unwrap();
        }

        let mut app = App::new(dir.join(files[0].0), false).unwrap();

        app.picker = None;

        (dir, app)
    }

    /// Where a piece of text is on the screen, in cells.
    fn find_on_screen(app: &mut App, w: u16, h: u16, piece: &str) -> (u16, u16) {
        let screen = render_to_string(app, w, h);

        // The backend prints each row between quotes.
        let rows = screen.lines().map(|l| l.trim_start().trim_start_matches('"'));

        rows.enumerate()
            .find_map(|(y, row)| row.find(piece).map(|at| (row[..at].chars().count() as u16, y as u16)))
            .unwrap_or_else(|| panic!("{piece:?} is on screen:\n{screen}"))
    }

    #[test]
    fn markdown_opens_formatted_and_ctrl_p_goes_to_the_source_and_back() {
        let (dir, mut app) = open_in("toggle", &[("a.md", "# Title\n\nSome **bold** text.\n")]);

        let page = render_to_string(&mut app, 80, 10);

        assert!(page.contains("Some bold text.") && !page.contains("# Title"), "{page}");

        assert!(page.contains(" VIEW ") && page.contains("Ctrl+P: edit"), "{page}");

        assert!(app.editor_area.is_none(), "no click can land in a hidden editor");

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        let source = render_to_string(&mut app, 80, 10);

        assert!(source.contains("# Title") && source.contains("Some **bold** text."), "{source}");

        assert!(source.contains(" EDIT ") && app.reader_area.is_none(), "{source}");

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        assert!(render_to_string(&mut app, 80, 10).contains("Some bold text."));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_markdown_with_something_in_it_is_shown_formatted() {
        let (dir, mut app) = open_in("which", &[("a.rs", "fn main() {}\n"), ("empty.md", "")]);

        assert!(render_to_string(&mut app, 80, 10).contains(" EDIT "));

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        assert!(render_to_string(&mut app, 80, 10).contains("Only Markdown"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_markdown_file_is_written_until_it_is_asked_for_as_a_page() {
        let (dir, mut app) = open_in("new", &[("new.md", ""), ("other.md", "Something *else*\n")]);

        for c in "a *b*".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "a *b*");

        assert!(render_to_string(&mut app, 80, 10).contains(" EDIT "));

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        assert!(render_to_string(&mut app, 80, 10).contains(" VIEW "));

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        assert!(render_to_string(&mut app, 80, 10).contains("a *b*"));

        let mut app = App::new(dir.join("new.md"), false).unwrap();

        app.picker = None;

        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);

        press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);

        press(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);

        press(&mut app, KeyCode::Down, KeyModifiers::NONE);

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert!(render_to_string(&mut app, 80, 10).contains("Something else"), "the next one is a page again");

        let _ = fs::remove_dir_all(dir);
    }

    /// Two links side by side in a table, each wrapped, take turns down its rows.
    #[test]
    fn tab_goes_through_every_link_once() {
        let table = "| x | y |\n|---|---|\n| [one link that is long](b.md) | [another that is long](c.md) |\n\n[last](d.md)\n";

        let (dir, mut app) = open_in("tab", &[("a.md", table)]);

        let screen = render_to_string(&mut app, 30, 14);

        assert!(!screen.contains("one link that is long"), "it has to be wrapped for this:\n{screen}");

        let mut visited = Vec::new();

        for _ in 0..4 {
            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

            visited.push(app.reader.pointed_at().unwrap().to_string());
        }

        assert_eq!(visited, ["b.md", "c.md", "d.md", "d.md"], "and stays at the last");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picture_at_two_sizes_settles_and_keeps_its_colour_when_pointed_at() {
        let (dir, mut app) = open_in("sizes", &[("a.md", "<a href=\"x\"><img src=\"p.png\" width=\"160\"></a>\n\n<img src=\"p.png\" width=\"240\">\n")]);

        image::RgbImage::new(640, 320).save(dir.join("p.png")).unwrap();

        app.pictures = crate::pictures::Pictures::new(true);

        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        assert!(!app.pictures.send().is_empty());

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        assert!(app.pictures.send().is_empty(), "nothing is left to send");

        let ids = |terminal: &Terminal<TestBackend>| -> Vec<Color> {
            terminal.backend().buffer().content().iter().filter(|c| c.symbol().starts_with('\u{10eeee}')).map(|c| c.fg).collect()
        };

        let before = ids(&terminal);

        assert!(before.iter().collect::<std::collections::HashSet<_>>().len() == 2, "{before:?}");

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

        press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);

        terminal.draw(|frame| super::render(frame, &mut app)).unwrap();

        assert_eq!(ids(&terminal), before, "the colour is what names the picture");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_edits_the_text_while_it_is_read() {
        let text = "# Title\n\nword\n";

        let (dir, mut app) = open_in("safe", &[("a.md", text)]);

        let _ = render_to_string(&mut app, 80, 10);

        for code in [KeyCode::Char('e'), KeyCode::Char(' '), KeyCode::Enter, KeyCode::Backspace, KeyCode::Delete, KeyCode::Tab, KeyCode::BackTab] {
            press(&mut app, code, KeyModifiers::NONE);
        }

        for c in ['x', 'v', 'k', 'z', 'y', '/', '7', 't', 'd'] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::CONTROL);
        }

        for c in ['d', 'b', 'f'] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::ALT);
        }

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!(buf.rope.to_string(), text);

        assert!(!buf.modified && app.reading_here());

        let _ = fs::remove_dir_all(dir);
    }

    fn long_page() -> String {
        (1..=120).map(|i| format!("## Part {i}\n\nText of part {i}, long enough to be wrapped when the page is narrow.\n\n")).collect()
    }

    #[test]
    fn switching_keeps_the_place_both_ways() {
        let (dir, mut app) = open_in("place", &[("a.md", &long_page())]);

        let _ = render_to_string(&mut app, 60, 20);

        for _ in 0..6 {
            press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);

            let _ = render_to_string(&mut app, 60, 20);
        }

        let page = render_to_string(&mut app, 60, 20);

        let top = app.reader.top_line();

        assert!(top > 40, "the page was scrolled: {top}");

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        let source = render_to_string(&mut app, 60, 20);

        let shown_part = |screen: &str| {
            let at = screen.find("Part ").expect("a heading on screen") + 5;

            screen[at..].chars().take_while(char::is_ascii_digit).collect::<String>()
        };

        assert_eq!(shown_part(&page), shown_part(&source), "editing starts at what was being read");

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        assert_eq!(shown_part(&render_to_string(&mut app, 60, 20)), shown_part(&page), "and reading goes on from there");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_look_at_the_page_leaves_the_caret_alone() {
        let (dir, mut app) = open_in("caret", &[("a.md", &long_page())]);

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        app.buffer.as_mut().unwrap().move_to_pos(202, 7);

        let _ = render_to_string(&mut app, 60, 20);

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        let page = render_to_string(&mut app, 60, 20);

        assert!(page.contains("Text of part 51"), "the page opens where the caret is:\n{page}");

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!((buf.cursor_line, buf.cursor_col), (202, 7));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keys_move_through_the_page() {
        let (dir, mut app) = open_in("move", &[("a.md", &long_page())]);

        let nav = if cfg!(target_os = "macos") { KeyModifiers::ALT } else { KeyModifiers::CONTROL };

        let _ = render_to_string(&mut app, 80, 20);

        let mut line_after = |code, modifiers| {
            press(&mut app, code, modifiers);

            let _ = render_to_string(&mut app, 80, 20);

            app.reader.top_line()
        };

        assert_eq!(line_after(KeyCode::Down, nav), 4, "to the second heading");

        assert_eq!(line_after(KeyCode::Down, nav), 8);

        assert_eq!(line_after(KeyCode::Up, nav), 4);

        assert!(line_after(KeyCode::Char(' '), KeyModifiers::NONE) > 12, "space turns the page");

        let end = line_after(KeyCode::End, KeyModifiers::NONE);

        assert!(end > 450, "the end is in sight: {end}");

        assert_eq!(line_after(KeyCode::Down, KeyModifiers::NONE), end, "and nothing lies past it");

        assert_eq!(line_after(KeyCode::Home, KeyModifiers::NONE), 0);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sweeping_the_page_copies_the_text_without_what_is_drawn_around_it() {
        let text = "> A quote that is long enough to be wrapped over two rows of this page.\n\n- item\n\n```\nlet x = 1;\n```\n";

        let (dir, mut app) = open_in("copy", &[("a.md", text)]);

        let from = find_on_screen(&mut app, 50, 20, "A quote");

        let to = find_on_screen(&mut app, 50, 20, "x = 1;");

        mouse(&mut app, LEFT, from.0, from.1);

        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to.0 + 5, to.1);

        assert_eq!(
            app.reader.selected_text().unwrap(),
            "A quote that is long enough to be wrapped over two rows of this page.\n\nitem\n\nlet x = 1",
        );

        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        assert!(app.reader.selected_text().is_none() && app.buffer.is_some(), "Esc lets go of the selection first");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_double_click_takes_the_word_and_a_triple_click_the_paragraph() {
        let text = "one two three four five six seven eight nine ten eleven twelve\n";

        let (dir, mut app) = open_in("clicks", &[("a.md", text)]);

        let at = find_on_screen(&mut app, 40, 10, "three");

        mouse(&mut app, LEFT, at.0 + 1, at.1);

        mouse(&mut app, LEFT, at.0 + 1, at.1);

        assert_eq!(app.reader.selected_text().as_deref(), Some("three"));

        mouse(&mut app, LEFT, at.0 + 1, at.1);

        assert_eq!(app.reader.selected_text().as_deref(), Some(text.trim_end()));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_reaches_across_a_wrapped_line_and_starts_over_at_the_end() {
        let (dir, mut app) = open_in("find", &[("a.md", "alpha beta gamma delta\n\n**needle** one\n\nneedle two\n")]);

        // Narrow, so that "gamma delta" is broken over two rows.
        let _ = render_to_string(&mut app, 24, 12);

        press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);

        for c in "gamma delta".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert_eq!(app.reader.selected_text().as_deref(), Some("gamma delta"));

        for _ in 0.."gamma delta".len() {
            press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        }

        for c in "needle".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }

        let mut rows = Vec::new();

        for _ in 0..3 {
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

            rows.push(app.reader.selection().unwrap().0.0);
        }

        assert!(rows[0] < rows[1] && rows[2] == rows[0], "first, second, first again: {rows:?}");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_link_says_where_it_leads_then_goes_there_and_ctrl_o_comes_back() {
        let (dir, mut app) = open_in(
            "links",
            &[("a.md", "Read [the other](b.md#second-part) or [the code](c.rs#L3).\n"), ("b.md", &long_b()), ("c.rs", "fn a() {}\n\nfn c() {}\n")],
        );

        let at = find_on_screen(&mut app, 80, 12, "the other");

        mouse(&mut app, LEFT, at.0, at.1);

        assert!(render_to_string(&mut app, 80, 12).contains("Enter opens b.md#second-part"), "the first click only shows it");

        mouse(&mut app, LEFT, at.0, at.1);

        let other = render_to_string(&mut app, 80, 12);

        assert!(other.contains("Second part") && !other.contains("First part"), "opened at its heading:\n{other}");

        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);

        assert!(render_to_string(&mut app, 80, 12).contains("Read the other"));

        // The same with the keyboard, to a line of code.
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        let _ = render_to_string(&mut app, 80, 12);

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!((buf.file_name().as_str(), buf.cursor_line), ("c.rs", 2));

        let _ = fs::remove_dir_all(dir);
    }

    fn long_b() -> String {
        format!("# First part\n\n{}\n# Second part\n\n{}", "filler\n\n".repeat(30), "more\n\n".repeat(30))
    }

    #[test]
    fn unsaved_changes_are_not_lost_to_a_link() {
        let (dir, mut app) = open_in("unsaved", &[("a.md", "[b](b.md)\n"), ("b.md", "other\n")]);

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);

        press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);

        let _ = render_to_string(&mut app, 80, 10);

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "x[b](b.md)\n");

        assert!(render_to_string(&mut app, 80, 10).contains("Save first"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn indent_guides_run_through_blank_lines_and_stay_out_of_the_text() {
        let text = "fn a() {\n    if b {\n        c();\n\n        d();\n    }\n}\n";

        let (dir, mut app) = open_in("guides", &[("a.rs", text)]);

        let screen = render_to_string(&mut app, 40, 10);

        let rows: Vec<&str> = screen.lines().collect();

        // After the three-digit number and a space.
        for (row, code) in [(1, "│   if b {"), (2, "│   │   c();"), (3, "│   │"), (4, "│   │   d();"), (5, "│   }"), (6, "}")] {
            assert!(rows[row].contains(&format!("{} {code}", row + 1)), "row {row}: {:?}", rows[row]);
        }

        press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);

        assert_eq!(app.buffer.as_ref().unwrap().selected_text().as_deref(), Some(text), "they are only drawn");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_status_bar_gives_up_the_folder_before_the_name() {
        let (dir, mut app) = open_in("bar", &[("a_file_name.rs", "x\n")]);

        let whole = format!("ocode_page_bar{}a_file_name.rs", std::path::MAIN_SEPARATOR);

        assert!(render_to_string(&mut app, 80, 5).contains(&whole));

        let narrow = render_to_string(&mut app, 46, 5);

        assert!(narrow.contains(" EDIT ") && narrow.contains("a_file_name.rs") && narrow.contains("Ln 1, Col 1"), "{narrow}");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tree_renders_directory() {
        let dir = std::env::temp_dir().join("ocode_tree_test");

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("readme.md"), "# hi").unwrap();

        let mut app = App::new(PathBuf::from(&dir), false).unwrap();

        app.picker = None;

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter)); // open the browser

        let screen = render_to_string(&mut app, 80, 24);

        assert!(screen.contains("readme.md"), "tree entry missing:\n{screen}");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn welcome_screen_shows_logo_when_no_file() {
        let dir = std::env::temp_dir().join("ocode_welcome_test");

        let _ = std::fs::create_dir_all(&dir);

        std::fs::write(dir.join("x.txt"), "x").unwrap();

        let mut app = App::new(PathBuf::from(&dir), false).unwrap();

        app.picker = None;

        assert!(app.buffer.is_none(), "directory launch should open no file");

        let screen = render_to_string(&mut app, 100, 26);

        assert!(screen.contains("terminal code reader"), "welcome tagline missing:\n{screen}");

        assert!(!screen.contains("no file open"), "old empty-state text should be gone");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_keeps_indentation() {
        let path = std::env::temp_dir().join("ocode_indent.rs");

        std::fs::write(&path, "x").unwrap();

        let mut app = App::new(path.clone(), true).unwrap();

        let screen = render_to_string(&mut app, 110, 26);

        // The body lines must keep their leading whitespace in the preview.
        assert!(
            screen.contains("    seen.insert"),
            "preview lost indentation:\n{screen}"
        );

        assert!(
            screen.contains("        format!"),
            "preview lost nested indentation"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn picker_lists_styles_with_preview() {
        let path = std::env::temp_dir().join("ocode_picker_test.rs");

        fs::write(&path, "fn x() {}\n").unwrap();

        let mut app = App::new(path.clone(), true).unwrap();

        assert!(app.picker.is_some(), "picker should show when forced");

        let screen = render_to_string(&mut app, 110, 30);

        assert!(screen.contains("choose a style"), "title missing:\n{screen}");

        assert!(screen.contains("Dracula"), "bundled theme missing from list");

        assert!(screen.contains("Preview"), "preview pane missing");

        assert!(screen.contains("greet"), "preview snippet missing");

        let _ = fs::remove_file(path);
    }
}
