//! The formatted view of a Markdown file: the page as laid out, the place in
//! it, and what is selected there.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use ropey::Rope;

use crate::buffer;
use crate::highlight::UiPalette;
use crate::markdown::{self, Join, Page, Row, Span};
use crate::measure;
use crate::pictures::Pictures;

/// A row of the page, and a char of that row.
pub type Spot = (usize, usize);

/// What a page is laid out for. When any of it changes, so does the page.
#[derive(Clone, Copy, PartialEq)]
pub struct View {
    pub width: usize,

    pub height: usize,

    pub theme: usize,

    /// The state of the pictures (see `Pictures::generation`).
    pub pictures: u32,
}

/// Where to go once the page is laid out.
enum Goal {
    /// Show this source line, about `below` rows down from the top.
    Line { line: usize, below: usize },

    /// Show what this name was given to: a heading, or a place marked in HTML.
    Heading(String),
}

#[derive(Default)]
pub struct Reader {
    page: Page,

    /// The text and the view the page was laid out for.
    source: Option<(Rope, View)>,

    scroll: usize,

    height: usize,

    /// The scroll the page was opened at. Anywhere else, it has been read on
    /// from there, and editing starts at the place reached.
    opened_at: usize,

    goal: Option<Goal>,

    /// Where the selection starts and where it has been swept to.
    swept: Option<(Spot, Spot)>,

    /// The link clicked last: a second click on it follows it.
    pub pointed: Option<usize>,
}

impl Reader {
    /// Bring the page up to date with the text and the view. The text at the
    /// top stays there, whatever became of the rows above it. `locate` finds
    /// the file a picture's address means.
    pub fn lay_out(
        &mut self,
        text: &Rope,
        view: View,
        pal: UiPalette,
        pictures: &mut Pictures,
        locate: impl Fn(&str) -> Option<PathBuf>,
    ) {
        self.height = view.height;

        let current = self.source.as_ref().is_some_and(|(laid_out, seen)| *seen == view && laid_out.is_instance(text));

        if !current {
            let top = self.source.is_some().then(|| self.page.rows.get(self.scroll)).flatten().map(|r| r.line);

            // Low enough to be seen whole.
            let most_rows = view.height.saturating_sub(2) as u16;

            pictures.begin_page();

            let mut place = |target: &str, asked: Option<&str>, room: usize| {
                pictures.on().then(|| locate(target)).flatten().and_then(|path| pictures.frame(&path, asked, (room as u16, most_rows)))
            };

            self.page = markdown::lay_out(&text.to_string(), view.width, pal, &mut place);

            pictures.end_page();

            self.source = Some((text.clone(), view));

            self.swept = None;

            self.pointed = None;

            if let Some(line) = top {
                self.scroll = self.row_of(line);
            }
        }

        if let Some(goal) = self.goal.take() {
            let row = match goal {
                // Never so far down that the text after it is out of sight.
                Goal::Line { line, below } => Some(self.row_of(line).saturating_sub(below.min(self.height / 2))),

                Goal::Heading(name) => self.page.anchors.get(&name).copied(),
            };

            self.scroll = row.unwrap_or(self.scroll);

            self.opened_at = self.scroll.min(self.last_scroll());
        }

        self.scroll = self.scroll.min(self.last_scroll());

        // Following a link that is not in sight would be a surprise.
        let in_sight = |link: &usize| self.page.rows[self.on_screen()].iter().any(|r| r.links.iter().any(|(_, l)| l == link));

        self.pointed = self.pointed.filter(in_sight);
    }

    /// Colour the code on screen; `highlight` takes a block and its language.
    pub fn paint(&mut self, highlight: impl Fn(&str, &str) -> Vec<Vec<Span>>) {
        self.page.paint(self.on_screen(), highlight);
    }

    pub fn rows(&self) -> &[Row] {
        &self.page.rows
    }

    pub fn on_screen(&self) -> Range<usize> {
        self.scroll..(self.scroll + self.height).min(self.page.rows.len())
    }

    // ---- The place ----

    fn last_scroll(&self) -> usize {
        self.page.rows.len().saturating_sub(self.height)
    }

    /// How far down the page is, from 0 to 100.
    pub fn progress(&self) -> usize {
        match self.last_scroll() {
            0 => 100,

            last => self.scroll * 100 / last,
        }
    }

    /// The row showing a source line, or the last one before it.
    fn row_of(&self, line: usize) -> usize {
        let at = self.page.rows.partition_point(|r| r.line < line);

        match self.page.rows.get(at) {
            Some(row) if row.line == line => at,

            _ => at.saturating_sub(1),
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta).min(self.last_scroll());
    }

    /// A screenful, less a line or two to find the place again by.
    pub fn turn_page(&mut self, forward: bool) {
        let step = self.height.saturating_sub(2).max(1) as isize;

        self.scroll_by(if forward { step } else { -step });
    }

    pub fn go_to_start(&mut self) {
        self.scroll = 0;
    }

    pub fn go_to_end(&mut self) {
        self.scroll = self.last_scroll();
    }

    pub fn next_heading(&mut self, forward: bool) {
        let mut rows = self.page.headings.iter().copied();

        let to = if forward { rows.find(|r| *r > self.scroll) } else { rows.rfind(|r| *r < self.scroll) };

        match to {
            Some(row) => self.scroll = row.min(self.last_scroll()),

            None if forward => self.go_to_end(),

            None => self.go_to_start(),
        }
    }

    pub fn go_to_heading(&mut self, name: &str) -> bool {
        let Some(row) = self.page.anchors.get(name).copied() else {
            return false;
        };

        self.scroll = row.min(self.last_scroll());

        true
    }

    pub fn open_at_line(&mut self, line: usize, below: usize) {
        self.goal = Some(Goal::Line { line, below });
    }

    pub fn open_at_heading(&mut self, slug: &str) {
        self.goal = Some(Goal::Heading(slug.to_string()));
    }

    /// The source line to edit at: the selection's, or the first on screen
    /// once the page has been read on from where it was opened.
    pub fn place(&self) -> Option<usize> {
        if let Some(((row, _), _)) = self.selection() {
            return self.page.rows.get(row).map(|r| r.line);
        }

        if self.scroll == self.opened_at {
            return None;
        }

        self.page.rows[self.on_screen()].iter().find(|r| !r.body.is_empty()).map(|r| r.line)
    }

    /// The source line at the top of the screen.
    pub fn top_line(&self) -> usize {
        self.page.rows.get(self.scroll).map_or(0, |r| r.line)
    }

    // ---- The mouse ----

    /// The char under a screen column of a row, which may lie past its text.
    fn char_at(row: &Row, column: usize) -> usize {
        let text = row.text();

        let mut used = 0;

        for (i, columns) in measure::columns(text.chars()).enumerate() {
            used += columns;

            if column < used {
                return i;
            }
        }

        text.chars().count()
    }

    /// The text nearest a cell of the page, `line` rows below its top.
    pub fn spot(&self, line: usize, column: usize) -> Option<Spot> {
        let at = (self.scroll + line).min(self.page.rows.len().checked_sub(1)?);

        let row = &self.page.rows[at];

        Some((at, Self::char_at(row, column).clamp(row.body.start, row.body.end)))
    }

    pub fn link_at(&self, line: usize, column: usize) -> Option<usize> {
        let row = self.page.rows.get(self.scroll + line)?;

        let at = Self::char_at(row, column);

        row.links.iter().find(|(range, _)| range.contains(&at)).map(|(_, link)| *link)
    }

    /// Where the link pointed at leads.
    pub fn pointed_at(&self) -> Option<&str> {
        self.page.links.get(self.pointed?).map(String::as_str)
    }

    /// Point at the next link, starting from those on screen.
    pub fn next_link(&mut self, forward: bool) {
        let rows = self.page.rows.iter().enumerate();

        let mut links: Vec<(usize, usize)> = rows.flat_map(|(at, row)| row.links.iter().map(move |(_, link)| (at, *link))).collect();

        // One that is wrapped shows on several rows, and in a table those of
        // two links take turns.
        let mut seen = HashSet::new();

        links.retain(|(_, link)| seen.insert(*link));

        let here = self.pointed.and_then(|pointed| links.iter().position(|(_, link)| *link == pointed));

        let screen = self.on_screen();

        let next = match (here, forward) {
            (Some(here), true) => links.get(here + 1),

            (Some(here), false) => here.checked_sub(1).and_then(|before| links.get(before)),

            (None, true) => links.iter().find(|(row, _)| *row >= screen.start),

            (None, false) => links.iter().rfind(|(row, _)| *row < screen.end),
        };

        if let Some((row, link)) = next.copied() {
            self.pointed = Some(link);

            self.show(row);
        }
    }

    // ---- The selection ----

    pub fn press(&mut self, spot: Spot) {
        self.swept = Some((spot, spot));
    }

    pub fn sweep(&mut self, to: Spot) {
        let from = self.swept.map_or(to, |(from, _)| from);

        self.swept = Some((from, to));
    }

    pub fn clear_selection(&mut self) -> bool {
        let had = self.selection().is_some();

        self.swept = None;

        had
    }

    pub fn select_all(&mut self) {
        let Some(last) = self.page.rows.len().checked_sub(1) else {
            return;
        };

        self.swept = Some(((0, 0), (last, self.page.rows[last].body.end)));
    }

    /// The word at a spot, or the run of symbols there.
    pub fn select_word(&mut self, (row, at): Spot) {
        let Some(line) = self.page.rows.get(row) else {
            return;
        };

        let chars: Vec<char> = line.text().chars().collect();

        let kind = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };

        let Some(here) = chars.get(at).filter(|_| line.body.contains(&at)).map(|c| kind(*c)) else {
            return;
        };

        let from = (line.body.start..at).rev().take_while(|i| kind(chars[*i]) == here).last().unwrap_or(at);

        let to = (at..line.body.end).take_while(|i| kind(chars[*i]) == here).last().unwrap_or(at);

        self.swept = Some(((row, from), (row, to + 1)));
    }

    /// The whole paragraph, list item or line of code a row belongs to.
    pub fn select_line(&mut self, (row, _): Spot) {
        let rows = self.whole_line(row);

        let Some(last) = self.page.rows.get(rows.end.saturating_sub(1)) else {
            return;
        };

        self.swept = Some(((rows.start, self.page.rows[rows.start].body.start), (rows.end - 1, last.body.end)));
    }

    pub fn selection(&self) -> Option<(Spot, Spot)> {
        self.swept.filter(|(a, b)| a != b).map(|(a, b)| (a.min(b), a.max(b)))
    }

    /// The selected chars of one row, for drawing.
    pub fn selected_on(&self, row: usize) -> Option<(usize, usize)> {
        self.stretch_on(self.selection()?, row)
    }

    /// The part of a stretch of text that lies on one row.
    pub fn stretch_on(&self, (from, to): (Spot, Spot), row: usize) -> Option<(usize, usize)> {
        if !(from.0..=to.0).contains(&row) {
            return None;
        }

        let body = &self.page.rows.get(row)?.body;

        let start = if row == from.0 { from.1.max(body.start) } else { body.start };

        let end = if row == to.0 { to.1.min(body.end) } else { body.end };

        (start < end).then_some((start, end))
    }

    /// The selected text as the document has it: paragraphs whole again, and
    /// none of what is drawn around them.
    pub fn selected_text(&self) -> Option<String> {
        let (from, to) = self.selection()?;

        let mut out = String::new();

        for at in from.0..=to.0 {
            let row = &self.page.rows[at];

            if row.join == Join::Drawn {
                continue;
            }

            if !out.is_empty() {
                match row.join {
                    Join::Line => out.push('\n'),

                    Join::Space => out.push(' '),

                    Join::Cut | Join::Drawn => {}
                }
            }

            if let Some((start, end)) = self.selected_on(at) {
                // Spaces that only kept a line together are plain ones again.
                out.extend(row.text().chars().skip(start).take(end - start).map(|c| if c == '\u{a0}' { ' ' } else { c }));
            }
        }

        Some(out)
    }

    // ---- Finding ----

    /// The rows one line of the document was wrapped into.
    fn whole_line(&self, row: usize) -> Range<usize> {
        let carries_on = |r: usize| self.page.rows.get(r).is_some_and(|r| matches!(r.join, Join::Space | Join::Cut));

        let mut start = row;

        while start > 0 && carries_on(start) {
            start -= 1;
        }

        let mut end = row + 1;

        while carries_on(end) {
            end += 1;
        }

        start..end
    }

    /// Where `query` occurs in the line made of `rows`, also across the places
    /// it was wrapped at.
    fn matches_in(&self, rows: Range<usize>, query: &str) -> Vec<(Spot, Spot)> {
        let mut text = String::new();

        let mut spots: Vec<Spot> = Vec::new();

        for at in rows {
            let Some(row) = self.page.rows.get(at) else {
                break;
            };

            if row.join == Join::Space && !text.is_empty() {
                text.push(' ');

                spots.push((at, row.body.start));
            }

            for (i, ch) in row.text().chars().enumerate().skip(row.body.start).take(row.body.len()) {
                text.push(ch);

                spots.push((at, i));
            }
        }

        buffer::match_columns(&text, query)
            .into_iter()
            .filter_map(|(from, to)| {
                let last = spots.get(to.checked_sub(1)?)?;

                Some((*spots.get(from)?, (last.0, last.1 + 1)))
            })
            .collect()
    }

    /// Every occurrence that shows on screen.
    pub fn hits(&self, query: &str) -> Vec<(Spot, Spot)> {
        let mut out = Vec::new();

        let shown = self.on_screen();

        if query.is_empty() || shown.is_empty() {
            return out;
        }

        let mut at = shown.start;

        while at < shown.end {
            let line = self.whole_line(at);

            at = line.end;

            out.extend(self.matches_in(line, query));
        }

        out
    }

    /// Select the next occurrence after the selection, or from the top of the
    /// screen, starting over at the end. Returns whether there is one.
    pub fn find_next(&mut self, query: &str) -> bool {
        let count = self.page.rows.len();

        let from = self.selection().map_or((self.scroll, 0), |(_, end)| end);

        let mut at = self.whole_line(from.0.min(count.saturating_sub(1))).start;

        let mut wrapped = false;

        loop {
            if at >= count {
                if wrapped || count == 0 {
                    return false;
                }

                (at, wrapped) = (0, true);
            }

            let line = self.whole_line(at);

            at = line.end;

            let found = self.matches_in(line, query).into_iter().find(|(start, _)| wrapped || *start >= from);

            if let Some(found) = found {
                self.swept = Some(found);

                self.show(found.0.0);

                return true;
            }
        }
    }

    /// Scroll only when a row is off screen, and then leave room around it.
    fn show(&mut self, row: usize) {
        if !self.on_screen().contains(&row) {
            self.scroll = row.saturating_sub(self.height / 3).min(self.last_scroll());
        }
    }
}
