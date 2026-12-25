//! Markdown laid out for reading, the way a web page shows it: headings,
//! wrapped paragraphs, lists, tables, boxed code, and the HTML that READMEs
//! lean on. Pure layout: text and a width go in, styled rows come out.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};

use crate::highlight::{mix, UiPalette};
use crate::measure;
use crate::pictures::Frame as Picture;
use crate::tex;

/// Nesting drawn before the marks of deeper quotes and lists are left out, and
/// nesting kept track of at all, so that a hostile file cannot make every row
/// thousands of columns long or slow to place.
const MAX_DEPTH: usize = 12;
const MAX_FRAMES: usize = 64;

/// The narrowest a block is set, however deep it is nested.
const MIN_WIDTH: usize = 12;

/// The narrowest a column of a table can be read in.
const MIN_COLUMN: usize = 8;

pub type Span = (Style, String);

/// How a row carries on from the one above, which decides what a copy puts
/// between the two.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Join {
    /// A line of its own.
    Line,

    /// The same paragraph, wrapped at a space.
    Space,

    /// The same run of characters, cut to fit.
    Cut,

    /// Drawn around the text, a border or a rule: a copy leaves it out.
    Drawn,
}

pub struct Row {
    pub spans: Vec<Span>,

    /// The chars of the row that are the document's own; bars, bullets and
    /// borders drawn around them are neither searched nor copied.
    pub body: Range<usize>,

    pub join: Join,

    /// Line of the source this row was made from.
    pub line: usize,

    /// Char ranges that are links, with the index of each in [`Page::links`].
    pub links: Vec<(Range<usize>, usize)>,

    /// The picture the row shows a strip of.
    pub picture: Option<Picture>,

    code: Option<CodeRow>,
}

impl Row {
    pub fn text(&self) -> String {
        self.spans.iter().map(|(_, t)| t.as_str()).collect()
    }
}

/// Which piece of a code block a row shows.
struct CodeRow {
    line: usize,

    from: usize,

    /// The span holding the code, between the borders.
    span: usize,
}

struct CodeBlock {
    tag: String,

    text: String,

    rows: Range<usize>,

    painted: bool,
}

#[derive(Default)]
pub struct Page {
    pub rows: Vec<Row>,

    pub links: Vec<String>,

    /// The row of every heading.
    pub headings: Vec<usize>,

    /// The row a link to `#name` leads to: headings go by the name GitHub makes
    /// for them, and any place by the one the document gives it. In lower case.
    pub anchors: HashMap<String, usize>,

    blocks: Vec<CodeBlock>,
}

impl Page {
    /// Colour the code blocks that reach into `rows`, each once. Done as they
    /// come into view, so a long document opens at once whatever it holds.
    pub fn paint(&mut self, rows: Range<usize>, highlight: impl Fn(&str, &str) -> Vec<Vec<Span>>) {
        for block in &mut self.blocks {
            if block.painted || block.rows.end <= rows.start || block.rows.start >= rows.end {
                continue;
            }

            block.painted = true;

            let lines = highlight(&block.text, &block.tag);

            for row in &mut self.rows[block.rows.clone()] {
                let Some(code) = &row.code else {
                    continue;
                };

                let Some(line) = lines.get(code.line) else {
                    continue;
                };

                let piece = slice(line, code.from, row.body.len());

                // A grammar that failed on a line gives nothing back for it.
                if piece.iter().map(|(_, t)| t.chars().count()).sum::<usize>() == row.body.len() {
                    row.spans.splice(code.span..=code.span, piece);
                }
            }
        }
    }
}

/// The chars `from..from + len` of styled text.
fn slice(spans: &[Span], from: usize, len: usize) -> Vec<Span> {
    let mut out = Vec::new();

    let mut at = 0;

    for (style, text) in spans {
        let count = text.chars().count();

        let skip = from.saturating_sub(at).min(count);

        let take = (from + len).saturating_sub(at).min(count).saturating_sub(skip);

        if take > 0 {
            out.push((*style, text.chars().skip(skip).take(take).collect()));
        }

        at += count;
    }

    out
}

/// One character on its way into a row. `\n` is a break the author asked for.
#[derive(Clone, Copy)]
struct Glyph {
    ch: char,

    style: Style,

    link: Option<usize>,

    line: usize,
}

/// Something that indents the rows inside it: a quote, a list item, an HTML
/// element.
struct Frame {
    /// The HTML element that opened it, or `None` for Markdown's own.
    tag: Option<String>,

    /// Drawn once in place of `rest`: the bullet of a list item.
    first: Option<Span>,

    rest: Span,

    centre: Option<bool>,

    /// Whether a row has been drawn through it yet.
    begun: bool,
}

#[derive(Default)]
struct Type {
    bold: usize,

    italic: usize,

    code: usize,

    struck: usize,

    underlined: usize,

    marked: usize,

    superscript: usize,

    subscript: usize,

    image: usize,
}

#[derive(Default)]
struct Table {
    aligns: Vec<Alignment>,

    rows: Vec<Vec<Vec<Glyph>>>,

    /// Rows at the top that are headings.
    head: usize,

    in_head: bool,

    cell_open: bool,

    /// Tables open inside the cell. They have no rows of their own to draw.
    nested: usize,

    /// One row of a wider table, its cells listed down the page.
    record: bool,
}

/// Finds the place for a picture: its address, the width the document asks
/// for, and the columns there are. `None` leaves it a line of text.
pub type PlacePicture<'a> = &'a mut dyn FnMut(&str, Option<&str>, usize) -> Option<Picture>;

struct Layout<'a> {
    pal: UiPalette,

    width: usize,

    place_picture: PlacePicture<'a>,

    /// Inside the description of a picture that is drawn, so not needed.
    in_picture: usize,

    page: Page,

    frames: Vec<Frame>,

    /// Markdown's frames past [`MAX_FRAMES`], still to be closed.
    beyond: usize,

    /// One entry per open list: the number of its next item, or `None` for
    /// bullets.
    lists: Vec<Option<u64>>,

    /// Source line of what is being laid out.
    line: usize,

    inline: Vec<Glyph>,

    kind: Type,

    links: Vec<usize>,

    heading: Option<u8>,

    heading_centre: bool,

    /// Names given to the place where the next row comes.
    names: Vec<String>,

    /// Whether the next row is set off from the last by an empty one.
    gap: bool,

    table: Option<Table>,

    slugs: HashMap<String, usize>,
}

/// Lay `text` out in rows at most `width` columns wide.
pub fn lay_out(text: &str, width: usize, pal: UiPalette, place_picture: PlacePicture) -> Page {
    let mut layout = Layout {
        pal,
        width: width.max(MIN_WIDTH),
        place_picture,
        in_picture: 0,
        page: Page::default(),
        frames: Vec::new(),
        beyond: 0,
        lists: Vec::new(),
        line: 0,
        inline: Vec::new(),
        kind: Type::default(),
        links: Vec::new(),
        heading: None,
        heading_centre: false,
        names: Vec::new(),
        gap: false,
        table: None,
        slugs: HashMap::new(),
    };

    layout.run(text);

    layout.page
}

impl Layout<'_> {
    fn run(&mut self, text: &str) {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM;

        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();

        // Code and raw HTML arrive in pieces and are set once whole.
        let mut code: Option<(String, String, usize)> = None;

        let mut html: Option<(String, usize)> = None;

        for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
            let line = starts.partition_point(|s| *s <= range.start).saturating_sub(1);

            if let Some((_, body, first)) = code.as_mut() {
                match event {
                    Event::Text(piece) => {
                        if body.is_empty() {
                            *first = line;
                        }

                        body.push_str(&piece);
                    }

                    Event::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => {
                        if let Some((tag, body, first)) = code.take() {
                            self.set_code(&tag, &body, first);
                        }
                    }

                    _ => {}
                }

                continue;
            }

            if let Some((body, _)) = html.as_mut() {
                match event {
                    Event::Html(piece) => body.push_str(&piece),

                    Event::End(TagEnd::HtmlBlock) => {
                        if let Some((body, first)) = html.take() {
                            self.html(&body, first);

                            // A paragraph never outlives the block it opened in,
                            // nor does a style nobody closed.
                            self.close("p");

                            self.flush();

                            self.settle();
                        }
                    }

                    _ => {}
                }

                continue;
            }

            self.line = line;

            if self.in_picture > 0 {
                match event {
                    Event::Start(Tag::Image { .. }) => self.in_picture += 1,

                    Event::End(TagEnd::Image) => self.in_picture -= 1,

                    _ => {}
                }

                continue;
            }

            match event {
                Event::Start(Tag::CodeBlock(kind)) => {
                    self.flush();

                    let tag = match kind {
                        CodeBlockKind::Fenced(info) => info.split([' ', ',', '{']).next().unwrap_or_default().to_string(),

                        CodeBlockKind::Indented => String::new(),
                    };

                    code = Some((tag, String::new(), line));
                }

                Event::Start(Tag::MetadataBlock(_)) => code = Some(("yaml".to_string(), String::new(), line)),

                Event::Start(Tag::HtmlBlock) => html = Some((String::new(), line)),

                Event::Start(tag) => self.start(tag),

                Event::End(tag) => self.end(tag),

                Event::Text(text) => self.text(&text),

                Event::Code(text) => {
                    self.kind.code += 1;

                    self.text(&text);

                    self.kind.code -= 1;
                }

                Event::InlineMath(text) => self.math(&text, "$"),

                Event::DisplayMath(text) => self.math(&text, "$$"),

                Event::Html(piece) | Event::InlineHtml(piece) => self.html(&piece, line),

                Event::FootnoteReference(name) => {
                    let style = self.style().fg(self.pal.accent);

                    let line = self.line;

                    self.inline.extend(note_mark(&name).chars().map(|ch| Glyph { ch, style, link: None, line }));
                }

                Event::SoftBreak => self.glyph(' '),

                Event::HardBreak => self.glyph('\n'),

                Event::Rule => {
                    self.flush();

                    self.gap = true;

                    self.rule(self.pal.dim, self.pal.faint);

                    self.gap = true;
                }

                Event::TaskListMarker(done) => {
                    let (mark, colour) = if done { ("☑ ", self.pal.ok) } else { ("☐ ", self.pal.dim) };

                    if let Some(frame) = self.frames.last_mut().filter(|f| f.first.is_some()) {
                        frame.first = Some((Style::default().fg(colour), mark.to_string()));

                        frame.rest = (Style::default(), "  ".to_string());
                    }
                }
            }
        }

        // A table nobody closed is still there to be read.
        if self.table.is_some() {
            self.end_html_cell();

            self.set_table();
        }

        self.flush();

        let last = self.page.rows.len().saturating_sub(1);

        for name in std::mem::take(&mut self.names) {
            self.page.anchors.entry(name).or_insert(last);
        }
    }

    fn start(&mut self, tag: Tag) {
        // A table in a cell of another: a line for each of its rows.
        if let Some(table) = self.table.as_mut() {
            match tag {
                Tag::Table(_) => {
                    table.nested += 1;

                    return self.flush();
                }

                Tag::TableHead | Tag::TableRow if table.nested > 0 => return self.flush(),

                Tag::TableCell if table.nested > 0 => return,

                _ => {}
            }
        }

        match tag {
            Tag::Heading { level, id, .. } => {
                self.flush();

                self.heading = Some(level as u8);

                self.names.extend(id.map(|id| id.to_lowercase()));
            }

            Tag::BlockQuote(kind) => {
                self.flush();

                let (colour, label) = match kind {
                    None => (self.pal.second, None),

                    Some(BlockQuoteKind::Note) => (self.pal.accent, Some("Note")),

                    Some(BlockQuoteKind::Tip) => (self.pal.ok, Some("Tip")),

                    Some(BlockQuoteKind::Important) => (self.pal.second, Some("Important")),

                    Some(BlockQuoteKind::Warning) => (self.pal.warn, Some("Warning")),

                    Some(BlockQuoteKind::Caution) => (self.pal.err, Some("Caution")),
                };

                self.open(None, None, (Style::default().fg(colour), "▎ ".to_string()), None);

                let style = Style::default().fg(colour).add_modifier(Modifier::BOLD);

                match label {
                    Some(label) if self.table.is_some() => {
                        self.text(label);

                        self.flush();
                    }

                    Some(label) => self.draw(vec![(style, label.to_string())]),

                    None => {}
                }
            }

            Tag::List(first) => {
                self.flush();

                self.lists.push(first);
            }

            Tag::Item => {
                self.flush();

                self.open_item();
            }

            Tag::FootnoteDefinition(name) => {
                self.flush();

                self.gap = true;

                let mark = format!("{} ", note_mark(&name));

                let indent = " ".repeat(measure::width(&mark));

                self.open(None, Some((Style::default().fg(self.pal.accent), mark)), (Style::default(), indent), None);
            }

            Tag::Table(aligns) => {
                self.flush();

                self.table = Some(Table { aligns, ..Table::default() });
            }

            Tag::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = true;

                    table.rows.push(Vec::new());
                }
            }

            Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.rows.push(Vec::new());
                }
            }

            Tag::TableCell => self.inline.clear(),

            Tag::Emphasis => self.kind.italic += 1,

            Tag::Strong => self.kind.bold += 1,

            Tag::Strikethrough => self.kind.struck += 1,

            Tag::Superscript => self.kind.superscript += 1,

            Tag::Subscript => self.kind.subscript += 1,

            Tag::Link { dest_url, .. } => self.open_link(&dest_url),

            Tag::Image { dest_url, .. } => {
                if self.draw_picture(&dest_url, None) {
                    self.in_picture = 1;
                } else {
                    self.open_image(&dest_url);
                }
            }

            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        if let Some(table) = self.table.as_mut().filter(|t| t.nested > 0) {
            match tag {
                TagEnd::Table => {
                    table.nested -= 1;

                    return self.flush();
                }

                TagEnd::TableHead | TagEnd::TableRow => return,

                TagEnd::TableCell => return self.text("\u{a0}\u{a0} "),

                _ => {}
            }
        }

        match tag {
            TagEnd::Paragraph => {
                self.flush();

                self.settle();

                self.gap = true;
            }

            TagEnd::Heading(_) => {
                self.set_heading();

                self.settle();
            }

            TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition => {
                self.flush();

                self.close_markdown();

                self.gap = true;
            }

            TagEnd::List(_) => {
                self.lists.pop();

                if self.lists.is_empty() {
                    self.gap = true;
                }
            }

            TagEnd::Item => self.close_item(),

            TagEnd::Table => self.set_table(),

            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = false;

                    table.head = table.rows.len();
                }
            }

            TagEnd::TableCell => {
                self.close_cell();

                self.settle();
            }

            TagEnd::Emphasis => less(&mut self.kind.italic),

            TagEnd::Strong => less(&mut self.kind.bold),

            TagEnd::Strikethrough => less(&mut self.kind.struck),

            TagEnd::Superscript => less(&mut self.kind.superscript),

            TagEnd::Subscript => less(&mut self.kind.subscript),

            TagEnd::Link => {
                self.links.pop();
            }

            TagEnd::Image => self.close_image(),

            _ => {}
        }
    }

    /// Drop styles an HTML tag left open: like Markdown's own, they end with
    /// the paragraph.
    fn settle(&mut self) {
        self.kind = Type::default();

        self.links.clear();
    }

    // ---- What rows are drawn inside of ----

    fn open(&mut self, tag: Option<&str>, first: Option<Span>, rest: Span, centre: Option<bool>) {
        if self.frames.len() >= MAX_FRAMES {
            self.beyond += usize::from(tag.is_none());

            return;
        }

        let drawn = self.frames.iter().filter(|f| !f.rest.1.is_empty()).count() < MAX_DEPTH;

        let (first, rest) = if drawn { (first, rest) } else { (None, Span::default()) };

        self.frames.push(Frame { tag: tag.map(str::to_string), first, rest, centre, begun: false });
    }

    /// Close Markdown's innermost frame, with any HTML left open inside it.
    fn close_markdown(&mut self) {
        if self.beyond > 0 {
            self.beyond -= 1;

            return;
        }

        while let Some(frame) = self.frames.pop() {
            if frame.tag.is_none() {
                break;
            }
        }
    }

    /// Close the innermost open `<tag>`, unless Markdown opened something
    /// inside it since: a stray closing tag closes nothing.
    fn close(&mut self, tag: &str) -> bool {
        let inside = self.frames.iter().rposition(|f| f.tag.is_none()).map_or(0, |i| i + 1);

        let Some(at) = self.frames[inside..].iter().rposition(|f| f.tag.as_deref() == Some(tag)) else {
            return false;
        };

        self.flush();

        self.frames.truncate(inside + at);

        true
    }

    fn open_item(&mut self) {
        let depth = self.lists.len();

        let mark = match self.lists.last_mut() {
            Some(Some(number)) => {
                let mark = format!("{number}. ");

                *number = number.saturating_add(1);

                mark
            }

            _ => ["• ", "◦ ", "▪ "][depth.saturating_sub(1) % 3].to_string(),
        };

        if self.table.is_some() {
            self.text(&("\u{a0}\u{a0}".repeat(depth.saturating_sub(1)) + &mark));

            return self.open(None, None, Span::default(), None);
        }

        let indent = " ".repeat(measure::width(&mark));

        self.open(None, Some((Style::default().fg(self.pal.second), mark)), (Style::default(), indent), None);
    }

    fn close_item(&mut self) {
        self.flush();

        // An item with nothing in it still shows its bullet.
        if self.frames.last().is_some_and(|f| f.first.is_some()) {
            self.draw(Vec::new());
        }

        self.close_markdown();
    }

    fn available(&self) -> usize {
        let taken: usize = self.frames.iter().map(|f| measure::width(&f.rest.1)).sum();

        self.width.saturating_sub(taken).max(MIN_WIDTH)
    }

    /// Tables line their columns up from the left whatever surrounds them.
    fn centred(&self) -> bool {
        self.table.is_none() && (self.heading_centre || self.frames.iter().rev().find_map(|f| f.centre).unwrap_or(false))
    }

    // ---- Text ----

    fn style(&self) -> Style {
        let in_head = self.table.as_ref().is_some_and(|t| t.in_head);

        let quoted = self.frames.iter().any(|f| f.rest.1.starts_with('▎'));

        let mut style = match self.heading {
            Some(1 | 3) => Style::default().fg(self.pal.accent).add_modifier(Modifier::BOLD),

            Some(2) => Style::default().fg(self.pal.second).add_modifier(Modifier::BOLD),

            Some(_) => Style::default().fg(self.pal.fg).add_modifier(Modifier::BOLD),

            None if in_head => Style::default().fg(self.pal.second).add_modifier(Modifier::BOLD),

            None if quoted => Style::default().fg(mix(self.pal.fg, self.pal.dim, 0.4)),

            None => Style::default().fg(self.pal.fg),
        };

        if self.kind.code > 0 && self.heading.is_none() {
            style = style.fg(self.pal.code);
        }

        if self.kind.image > 0 {
            style = style.fg(self.pal.second).add_modifier(Modifier::ITALIC);
        } else if !self.links.is_empty() {
            style = style.fg(self.pal.accent).add_modifier(Modifier::UNDERLINED);
        }

        for (on, modifier) in [
            (self.kind.bold, Modifier::BOLD),
            (self.kind.italic, Modifier::ITALIC),
            (self.kind.underlined, Modifier::UNDERLINED),
            (self.kind.struck, Modifier::CROSSED_OUT),
        ] {
            if on > 0 {
                style = style.add_modifier(modifier);
            }
        }

        if self.kind.struck > 0 {
            style = style.fg(self.pal.dim);
        }

        if self.kind.marked > 0 {
            style = style.bg(self.pal.search_match);
        }

        style
    }

    fn glyph(&mut self, ch: char) {
        // The picture above has ended its line already.
        let below_picture = self.inline.is_empty() && !self.gap && self.page.rows.last().is_some_and(|r| r.picture.is_some());

        if ch == '\n' && below_picture {
            return;
        }

        let glyph = Glyph { ch, style: self.style(), link: self.links.last().copied(), line: self.line };

        self.inline.push(glyph);
    }

    fn text(&mut self, text: &str) {
        let style = self.style();

        let link = self.links.last().copied();

        for ch in text.chars() {
            let ch = if self.kind.superscript > 0 {
                tex::small(ch, '^').unwrap_or(ch)
            } else if self.kind.subscript > 0 {
                tex::small(ch, '_').unwrap_or(ch)
            } else {
                ch
            };

            self.inline.push(Glyph { ch, style, link, line: self.line });

            if ch == '\n' {
                // Only code and HTML hold one; in prose it is just a space.
                if let Some(last) = self.inline.last_mut() {
                    last.ch = ' ';
                }

                self.line += 1;
            }
        }
    }

    /// A formula. Money and shell variables also sit between dollars, so text
    /// that shows no sign of being mathematics keeps them.
    fn math(&mut self, source: &str, dollars: &str) {
        let formula = source.contains(['\\', '^', '_', '=', '<', '>', '+']) || source.trim().chars().count() == 1;

        if !formula {
            return self.text(&format!("{dollars}{source}{dollars}"));
        }

        let display = dollars.len() == 2 && self.table.is_none() && self.heading.is_none();

        if display {
            self.flush();
        }

        self.kind.code += 1;

        self.kind.italic += 1;

        for (i, line) in tex::plain(source).lines().enumerate() {
            if i > 0 {
                self.glyph(if display { '\n' } else { ' ' });
            }

            self.text(line);
        }

        self.kind.italic -= 1;

        self.kind.code -= 1;

        if display {
            self.heading_centre = true;

            self.flush();

            self.heading_centre = false;

            self.gap = true;
        }
    }

    fn open_link(&mut self, target: &str) {
        self.page.links.push(target.to_string());

        self.links.push(self.page.links.len() - 1);
    }

    /// A picture shows as its description. It links to the file, unless it
    /// already sits in a link, as a badge does.
    fn open_image(&mut self, target: &str) {
        match self.links.last().copied() {
            Some(outer) => self.links.push(outer),

            None => self.open_link(target),
        }

        self.kind.image += 1;

        self.text("▣ ");
    }

    fn close_image(&mut self) {
        // Nothing followed the mark: the file's name has to do.
        if self.inline.last().is_some_and(|g| g.ch == ' ') && self.inline.iter().rev().nth(1).is_some_and(|g| g.ch == '▣') {
            let name = self.links.last().and_then(|l| self.page.links[*l].rsplit('/').next()).unwrap_or_default().to_string();

            self.text(&name);
        }

        less(&mut self.kind.image);

        self.links.pop();
    }

    /// Draw a picture on rows of its own, if there is a way to: in headings and
    /// tables, and where the terminal cannot, it stays a line of text.
    fn draw_picture(&mut self, target: &str, width: Option<&str>) -> bool {
        if self.heading.is_some() || self.table.is_some() {
            return false;
        }

        let room = self.available();

        let Some(picture) = (self.place_picture)(target, width, room) else {
            return false;
        };

        self.flush();

        self.separate();

        let link = self.links.last().copied().unwrap_or_else(|| {
            self.page.links.push(target.to_string());

            self.page.links.len() - 1
        });

        let margin = if self.centred() { room.saturating_sub(picture.cols as usize) / 2 } else { 0 };

        let line = self.placed(self.line);

        for row in 0..picture.rows {
            let mut spans = self.lead();

            spans.push((Style::default(), " ".repeat(margin)));

            let start = spans.iter().map(|(_, t)| t.chars().count()).sum();

            let strip = picture.row(row);

            let end = start + strip.chars().count();

            spans.push((Style::default().fg(picture.colour()), strip));

            self.page.rows.push(Row {
                spans,
                body: end..end,
                join: Join::Drawn,
                line,
                links: vec![(start..end, link)],
                picture: Some(picture),
                code: None,
            });
        }

        true
    }

    // ---- Rows ----

    /// Set the text gathered so far as a paragraph. In a cell of a table,
    /// whose rows come later, it only ends its line there.
    fn flush(&mut self) {
        let nothing = self.inline.iter().all(|g| g.ch.is_whitespace());

        if self.table.is_some() && !nothing {
            while self.inline.last().is_some_and(|g| g.ch != '\n' && g.ch.is_whitespace()) {
                self.inline.pop();
            }

            if self.inline.last().is_some_and(|g| g.ch != '\n') {
                self.glyph('\n');
            }

            return;
        }

        let glyphs = std::mem::take(&mut self.inline);

        if nothing {
            return;
        }

        for (line, join) in wrap(&glyphs, self.available()) {
            self.push(&line, join);
        }
    }

    /// Get to where the next row goes: past an empty one, if it is to be set
    /// off from the last. Names given to the place are given to that row.
    fn separate(&mut self) {
        if std::mem::take(&mut self.gap) && !self.page.rows.is_empty() {
            self.push_gap();
        }

        for name in std::mem::take(&mut self.names) {
            self.page.anchors.entry(name).or_insert(self.page.rows.len());
        }
    }

    fn push_gap(&mut self) {
        // A quote's bar runs through the space between its paragraphs, but
        // not above its first.
        let spans: Vec<Span> = self
            .frames
            .iter()
            .take_while(|f| f.begun)
            .map(|f| f.rest.clone())
            .filter(|(_, t)| !t.is_empty())
            .collect();

        let end = spans.iter().map(|(_, t)| t.chars().count()).sum();

        let line = self.placed(0);

        self.page.rows.push(Row { spans, body: end..end, join: Join::Line, line, links: Vec::new(), picture: None, code: None });
    }

    /// The source line to give the next row. Never before the last one's: a
    /// place in the source is looked up by it.
    fn placed(&self, line: usize) -> usize {
        self.page.rows.last().map_or(line, |r| r.line.max(line))
    }

    fn lead(&mut self) -> Vec<Span> {
        self.frames
            .iter_mut()
            .map(|f| {
                f.begun = true;

                f.first.take().unwrap_or_else(|| f.rest.clone())
            })
            .filter(|(_, t)| !t.is_empty())
            .collect()
    }

    /// A row of the document's own text.
    fn push(&mut self, glyphs: &[Glyph], join: Join) {
        self.separate();

        let centred = self.centred();

        let slack = self.available().saturating_sub(breadth(glyphs));

        let mut spans = self.lead();

        if centred && slack > 1 {
            spans.push((Style::default(), " ".repeat(slack / 2)));
        }

        let start: usize = spans.iter().map(|(_, t)| t.chars().count()).sum();

        let mut body: Vec<Span> = Vec::new();

        let mut links: Vec<(Range<usize>, usize)> = Vec::new();

        for (i, g) in glyphs.iter().enumerate() {
            match body.last_mut() {
                Some((style, text)) if *style == g.style => text.push(g.ch),

                _ => body.push((g.style, g.ch.to_string())),
            }

            let at = start + i;

            match (links.last_mut(), g.link) {
                (Some((range, last)), Some(link)) if *last == link && range.end == at => range.end += 1,

                (_, Some(link)) => links.push((at..at + 1, link)),

                _ => {}
            }
        }

        spans.extend(body);

        let line = self.placed(glyphs.first().map_or(self.line, |g| g.line));

        self.page.rows.push(Row { spans, body: start..start + glyphs.len(), join, line, links, picture: None, code: None });
    }

    /// A row drawn around the text rather than taken from it.
    fn draw(&mut self, spans: Vec<Span>) {
        self.separate();

        let mut all = self.lead();

        all.extend(spans);

        let end = all.iter().map(|(_, t)| t.chars().count()).sum();

        let line = self.placed(self.line);

        self.page.rows.push(Row { spans: all, body: end..end, join: Join::Drawn, line, links: Vec::new(), picture: None, code: None });
    }

    /// A hairline that fades as it runs, from the middle out when centred.
    fn rule(&mut self, from: Color, to: Color) {
        if self.table.is_some() {
            return;
        }

        let width = self.available();

        let centred = self.centred();

        let spans = (0..width)
            .map(|x| {
                let t = x as f32 / (width.max(2) - 1) as f32;

                let t = if centred { (t - 0.5).abs() * 2.0 } else { t };

                (Style::default().fg(mix(from, to, t)), "─".to_string())
            })
            .collect();

        self.draw(spans);
    }

    fn set_heading(&mut self) {
        let Some(level) = self.heading else {
            return;
        };

        // In a cell it is a line like the others, in the style of a heading.
        if self.table.is_some() {
            self.heading = None;

            return self.flush();
        }

        let glyphs = std::mem::take(&mut self.inline);

        let title: String = glyphs.iter().map(|g| g.ch).collect();

        if !title.trim().is_empty() {
            let slug = self.slug(&title);

            self.names.push(slug);

            self.gap = true;

            self.separate();

            self.page.headings.push(self.page.rows.len());

            let lines = wrap(&glyphs, self.available());

            let widest = lines.iter().map(|(l, _)| l.len()).max().unwrap_or(1).max(2);

            for (mut line, join) in lines {
                if level == 1 {
                    for (x, g) in line.iter_mut().enumerate() {
                        g.style = g.style.fg(mix(self.pal.accent, self.pal.second, x as f32 / (widest - 1) as f32));
                    }
                }

                self.push(&line, join);
            }

            if level <= 2 {
                let from = if level == 1 { self.pal.accent } else { self.pal.second };

                self.rule(mix(from, self.pal.faint, 0.35), self.pal.faint);
            }

            self.gap = level == 1;
        }

        self.heading = None;

        self.heading_centre = false;
    }

    fn slug(&mut self, title: &str) -> String {
        let slug: String = title
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();

        let seen = self.slugs.entry(slug.clone()).or_insert(0);

        *seen += 1;

        if *seen == 1 { slug } else { format!("{slug}-{}", *seen - 1) }
    }

    fn set_code(&mut self, tag: &str, text: &str, first_line: usize) {
        let text = text.trim_end_matches(['\n', '\r']).replace("\r\n", "\n").replace('\t', "    ");

        if self.table.is_some() {
            return self.set_code_in_cell(&text);
        }

        let width = self.available();

        let inner = width.saturating_sub(4).max(1);

        let edge = Style::default().fg(self.pal.faint);

        let mut label = measure::clip(tag, width.saturating_sub(8));

        if !label.is_empty() {
            label = format!(" {label} ");
        }

        let used = measure::width(&label) + 3;

        self.line = first_line;

        self.gap |= !self.page.rows.is_empty();

        self.draw(vec![
            (edge, "╭─".to_string()),
            (Style::default().fg(self.pal.dim), label),
            (edge, format!("{}╮", "─".repeat(width.saturating_sub(used)))),
        ]);

        let start = self.page.rows.len();

        for (n, source) in text.split('\n').enumerate() {
            let chars: Vec<char> = source.chars().collect();

            let columns: Vec<usize> = measure::columns(source.chars()).collect();

            let mut from = 0;

            loop {
                let mut to = from;

                let mut used = 0;

                while to < chars.len() && (used + columns[to] <= inner || to == from) {
                    used += columns[to];

                    to += 1;
                }

                let mut spans = self.lead();

                spans.push((edge, "│ ".to_string()));

                let lead: usize = spans.iter().map(|(_, t)| t.chars().count()).sum();

                let span = spans.len();

                spans.push((Style::default().fg(self.pal.fg), chars[from..to].iter().collect()));

                spans.push((edge, format!("{} │", " ".repeat(inner.saturating_sub(used)))));

                let line = self.placed(first_line + n);

                self.page.rows.push(Row {
                    spans,
                    body: lead..lead + (to - from),
                    join: if from == 0 { Join::Line } else { Join::Cut },
                    line,
                    links: Vec::new(),
                    picture: None,
                    code: Some(CodeRow { line: n, from, span }),
                });

                from = to;

                if from >= chars.len() {
                    break;
                }
            }
        }

        let rows = start..self.page.rows.len();

        self.line = first_line + text.matches('\n').count();

        self.page.blocks.push(CodeBlock { tag: tag.to_string(), text, rows, painted: false });

        self.draw(vec![(edge, format!("╰{}╯", "─".repeat(width.saturating_sub(2))))]);

        self.gap = true;
    }

    // ---- Tables ----

    fn set_code_in_cell(&mut self, text: &str) {
        self.flush();

        self.kind.code += 1;

        for line in text.split('\n') {
            // Spaces that are kept, and at which the line is not broken.
            self.text(&line.replace(' ', "\u{a0}"));

            self.glyph('\n');
        }

        less(&mut self.kind.code);
    }

    fn close_cell(&mut self) {
        let cell = std::mem::take(&mut self.inline);

        if let Some(table) = self.table.as_mut() {
            table.cell_open = false;

            if let Some(row) = table.rows.last_mut() {
                row.push(cell);
            }
        }
    }

    /// HTML leaves out `</td>` as it likes: the next cell, row or the end of
    /// the table closes it.
    fn end_html_cell(&mut self) {
        if self.table.as_ref().is_some_and(|t| t.cell_open) {
            self.close_cell();
        }
    }

    fn set_table(&mut self) {
        let Some(table) = self.table.as_mut() else {
            return;
        };

        // Left in place, empty, while its rows are pushed: what is drawn
        // meanwhile belongs to a table.
        let table = std::mem::take(table);

        self.set_table_rows(&table);

        self.table = None;
    }

    fn set_table_rows(&mut self, table: &Table) {
        let count = table.rows.iter().map(Vec::len).max().unwrap_or(0);

        if count == 0 {
            return;
        }

        let natural: Vec<usize> = (0..count)
            .map(|c| {
                table
                    .rows
                    .iter()
                    .filter_map(|r| r.get(c))
                    .flat_map(|cell| wrap(cell, usize::MAX))
                    .map(|(line, _)| breadth(&line))
                    .max()
                    .unwrap_or(0)
                    .max(3)
            })
            .collect();

        let widths = share(&natural, self.available().saturating_sub(3 * (count - 1)));

        let squeezed = widths.iter().zip(&natural).any(|(width, natural)| *width < MIN_COLUMN.min(*natural));

        if squeezed && count > 2 && table.rows.len() > table.head {
            return self.set_records(table);
        }

        let cells: Vec<Vec<Vec<Vec<Glyph>>>> = table
            .rows
            .iter()
            .map(|row| {
                (0..count)
                    .map(|c| row.get(c).map(|cell| wrap(cell, widths[c]).into_iter().map(|(l, _)| l).collect()).unwrap_or_default())
                    .collect()
            })
            .collect();

        let tall = |row: &Vec<Vec<Vec<Glyph>>>| row.iter().map(Vec::len).max().unwrap_or(1).max(1);

        // A row over several lines is told from the next by its first cell,
        // which starts it. Where that is not enough, a line goes between them.
        let body = cells.iter().skip(table.head);

        let wrapped = body.clone().filter(|row| tall(row) > 1).count();

        let unnamed = |row: &Vec<Vec<Vec<Glyph>>>| row[0].len() != 1 || row[0][0].is_empty();

        let ruled = !table.record && wrapped > 0 && (wrapped * 2 >= body.len() || body.clone().any(unnamed));

        self.gap = true;

        for (r, row) in cells.iter().enumerate() {
            for k in 0..tall(row) {
                let line = self.table_line(row, k, &widths, &table.aligns);

                self.push(&line, Join::Line);
            }

            let under_head = r + 1 == table.head;

            if under_head || (ruled && r + 1 < cells.len() && r >= table.head) {
                let colour = if under_head { self.pal.dim } else { self.pal.faint };

                let line = widths.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─");

                self.draw(vec![(Style::default().fg(colour), line)]);
            }
        }

        self.gap = true;
    }

    /// More columns than can stand side by side: each row becomes a small
    /// table of its own, with the headings down the left.
    fn set_records(&mut self, table: &Table) {
        let heads = table.rows.first().filter(|_| table.head > 0);

        for row in &table.rows[table.head..] {
            let head = |c: usize| heads.and_then(|h| h.get(c)).cloned().unwrap_or_default();

            let rows = row.iter().enumerate().map(|(c, cell)| vec![head(c), cell.clone()]).collect();

            self.set_table_rows(&Table { rows, record: true, ..Table::default() });
        }
    }

    fn table_line(&self, row: &[Vec<Vec<Glyph>>], k: usize, widths: &[usize], aligns: &[Alignment]) -> Vec<Glyph> {
        let plain = |ch: char, style: Style| Glyph { ch, style, link: None, line: self.line };

        let bar = Style::default().fg(self.pal.faint);

        let mut out: Vec<Glyph> = Vec::new();

        for (c, width) in widths.iter().enumerate() {
            if c > 0 {
                out.extend(" │ ".chars().map(|ch| plain(ch, bar)));
            }

            let empty = Vec::new();

            let text = row.get(c).and_then(|cell| cell.get(k)).unwrap_or(&empty);

            let slack = width.saturating_sub(breadth(text));

            let before = match aligns.get(c) {
                Some(Alignment::Right) => slack,

                Some(Alignment::Center) => slack / 2,

                _ => 0,
            };

            out.extend(std::iter::repeat_n(plain(' ', Style::default()), before));

            out.extend(text);

            if c + 1 < widths.len() {
                out.extend(std::iter::repeat_n(plain(' ', Style::default()), slack - before));
            }
        }

        // Rows are placed by the source line of their first glyph.
        if let Some(line) = row.iter().flatten().flatten().map(|g| g.line).next() {
            for g in &mut out {
                g.line = line;
            }
        }

        out
    }

    // ---- HTML ----

    /// The HTML READMEs are written with: what a browser would show of it,
    /// with every tag it does not know left out and its text kept.
    fn html(&mut self, source: &str, first_line: usize) {
        let mut at = 0;

        let mut here = first_line;

        let mut counted = 0;

        // Past the last `>` nothing can be a tag, and looking for its end from
        // every `<` in turn would take forever on a file full of them.
        let last_close = source.rfind('>').unwrap_or(0);

        while at < source.len() {
            let rest = &source[at..];

            here += source[counted..at].matches('\n').count();

            counted = at;

            if let Some(after) = rest.strip_prefix("<!--") {
                at += after.find("-->").map_or(rest.len(), |end| 4 + end + 3);

                continue;
            }

            if rest.starts_with("<!") || rest.starts_with("<?") {
                at += rest.find('>').map_or(rest.len(), |end| end + 1);

                continue;
            }

            if let Some((tag, len)) = parse_tag(rest).filter(|_| at <= last_close) {
                self.line = here;

                at += len;

                // What these hold is not for reading, or is to be kept as it is.
                if !tag.closing && matches!(tag.name.as_str(), "script" | "style" | "pre") {
                    let end = format!("</{}", tag.name);

                    let body = &source[at..];

                    let stop = body.as_bytes().windows(end.len()).position(|w| w.eq_ignore_ascii_case(end.as_bytes())).unwrap_or(body.len());

                    if tag.name == "pre" {
                        self.flush();

                        self.set_code("", &decode(&strip_tags(&body[..stop])), here);
                    }

                    at += stop;

                    continue;
                }

                self.html_tag(&tag);

                continue;
            }

            // Text, up to the next thing that could be a tag.
            let end = next_tag(rest);

            self.line = here;

            self.text(&decode(&rest[..end]));

            at += end;
        }
    }

    /// Take a tag that belongs to a table in a cell of another, which becomes a
    /// line for each of its rows. Returns whether it was one.
    fn nested_table(&mut self, tag: &HtmlTag) -> bool {
        let Some(table) = self.table.as_mut() else {
            return false;
        };

        match (tag.name.as_str(), tag.closing) {
            ("table", false) if table.cell_open => table.nested += 1,

            ("table", true) if table.nested > 0 => table.nested -= 1,

            ("tr" | "td" | "th", _) if table.nested > 0 => {}

            _ => return false,
        }

        match (tag.name.as_str(), tag.closing) {
            ("td" | "th", true) => self.text("\u{a0}\u{a0} "),

            ("td" | "th", false) => {}

            _ => self.flush(),
        }

        true
    }

    fn html_tag(&mut self, tag: &HtmlTag) {
        if !tag.closing {
            let names = ["id", "name"].into_iter().filter_map(|key| tag.get(key));

            self.names.extend(names.filter(|name| !name.is_empty()).map(str::to_lowercase));
        }

        if self.nested_table(tag) {
            return;
        }

        let centre = match tag.get("align") {
            Some(align) => Some(align.eq_ignore_ascii_case("center")),

            None => (tag.name == "center").then_some(true),
        };

        let step = |count: &mut usize| if tag.closing { less(count) } else { *count += 1 };

        match tag.name.as_str() {
            "b" | "strong" => step(&mut self.kind.bold),

            "i" | "em" | "cite" | "var" | "dfn" => step(&mut self.kind.italic),

            "code" | "kbd" | "samp" | "tt" => step(&mut self.kind.code),

            "s" | "del" | "strike" => step(&mut self.kind.struck),

            "u" | "ins" => step(&mut self.kind.underlined),

            "mark" => step(&mut self.kind.marked),

            "sup" => step(&mut self.kind.superscript),

            "sub" => step(&mut self.kind.subscript),

            "br" => self.glyph('\n'),

            "a" if tag.closing => {
                self.links.pop();
            }

            // An anchor with no target still has a closing tag to match.
            "a" => match tag.get("href") {
                Some(target) => self.open_link(target),

                None => self.links.extend(self.links.last().copied()),
            },

            "img" if !tag.closing && self.draw_picture(tag.get("src").unwrap_or_default(), tag.get("width")) => {}

            "img" if !tag.closing => {
                self.open_image(tag.get("src").unwrap_or_default());

                self.text(tag.get("alt").unwrap_or_default());

                self.close_image();

                self.glyph(' ');
            }

            "hr" => {
                self.flush();

                self.gap = true;

                self.rule(self.pal.dim, self.pal.faint);

                self.gap = true;
            }

            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if tag.closing {
                    self.heading_centre = self.heading_centre || self.centred();

                    self.set_heading();
                } else {
                    self.close("p");

                    self.flush();

                    self.heading = Some(tag.name.as_bytes()[1] - b'0');

                    self.heading_centre = centre.unwrap_or(false);
                }
            }

            "ul" | "ol" => {
                self.flush();

                if tag.closing {
                    self.close(&format!("li{}", self.lists.len()));

                    self.lists.pop();

                    self.gap |= self.lists.is_empty();
                } else {
                    self.lists.push((tag.name == "ol").then_some(1));
                }
            }

            "li" => {
                // Told apart by depth: the next item closes the one before it
                // in the same list, never the item its list sits in.
                let name = format!("li{}", self.lists.len());

                self.close(&name);

                if !tag.closing && !self.lists.is_empty() && self.frames.len() < MAX_FRAMES {
                    self.open_item();

                    if let Some(frame) = self.frames.last_mut() {
                        frame.tag = Some(name);
                    }
                }
            }

            "table" => {
                self.end_html_cell();

                if tag.closing {
                    self.set_table();
                } else {
                    self.flush();

                    self.table = Some(Table::default());
                }
            }

            "tr" => {
                self.end_html_cell();

                if let Some(table) = self.table.as_mut().filter(|_| !tag.closing) {
                    table.rows.push(Vec::new());
                }
            }

            "th" | "td" => {
                self.end_html_cell();

                let heads = tag.name == "th" && !tag.closing;

                if let Some(table) = self.table.as_mut() {
                    table.in_head = heads;

                    table.cell_open = !tag.closing;

                    if table.cell_open && table.rows.len() == 1 {
                        table.aligns.push(match tag.get("align").map(str::to_lowercase).as_deref() {
                            Some("center") => Alignment::Center,

                            Some("right") => Alignment::Right,

                            _ => Alignment::None,
                        });
                    }

                    if heads && table.rows.len() == 1 {
                        table.head = 1;
                    }

                    self.inline.clear();
                }
            }

            "summary" => {
                if tag.closing {
                    less(&mut self.kind.bold);

                    self.flush();

                    self.gap = true;
                } else {
                    self.flush();

                    self.kind.bold += 1;

                    self.text("▾ ");
                }
            }

            "blockquote" => {
                if tag.closing {
                    self.gap |= self.close("blockquote");
                } else {
                    self.flush();

                    self.open(Some("blockquote"), None, (Style::default().fg(self.pal.second), "▎ ".to_string()), None);
                }
            }

            "p" | "div" | "center" | "section" | "article" | "header" | "footer" | "main" | "figure" | "figcaption" | "details" | "dl"
            | "dt" | "dd" => {
                if tag.closing {
                    if self.close(&tag.name) {
                        self.gap = true;
                    }
                } else {
                    self.close("p");

                    self.flush();

                    self.open(Some(&tag.name), None, Span::default(), centre);
                }
            }

            _ => {}
        }
    }
}

fn less(count: &mut usize) {
    *count = count.saturating_sub(1);
}

fn breadth(glyphs: &[Glyph]) -> usize {
    measure::columns(glyphs.iter().map(|g| g.ch)).sum()
}

/// Break text into lines at most `width` columns wide: at spaces, between wide
/// characters, and inside a word only when it is longer than a whole line.
fn wrap(glyphs: &[Glyph], width: usize) -> Vec<(Vec<Glyph>, Join)> {
    let width = width.max(1);

    let mut lines: Vec<(Vec<Glyph>, Join)> = Vec::new();

    let mut line: Vec<Glyph> = Vec::new();

    let mut join = Join::Line;

    let mut used = 0;

    let mut space: Option<Glyph> = None;

    let mut i = 0;

    let columns: Vec<usize> = measure::columns(glyphs.iter().map(|g| g.ch)).collect();

    let breaks = |ch: char| ch.is_whitespace() && ch != '\u{a0}';

    while i < glyphs.len() {
        let g = glyphs[i];

        if g.ch == '\n' {
            lines.push((std::mem::take(&mut line), join));

            (join, used, space) = (Join::Line, 0, None);

            i += 1;

            continue;
        }

        if breaks(g.ch) {
            if !line.is_empty() {
                space = Some(Glyph { ch: ' ', ..g });
            }

            i += 1;

            continue;
        }

        let start = i;

        let mut word = 0;

        while i < glyphs.len() && !breaks(glyphs[i].ch) && glyphs[i].ch != '\n' {
            let wide = columns[i] > 1;

            if wide && i > start {
                break;
            }

            word += columns[i];

            i += 1;

            if wide {
                break;
            }
        }

        if !line.is_empty() && used + usize::from(space.is_some()) + word > width {
            lines.push((std::mem::take(&mut line), join));

            join = if space.is_some() { Join::Space } else { Join::Cut };

            (used, space) = (0, None);
        }

        if let Some(space) = space.take() {
            line.push(space);

            used += 1;
        }

        for (g, columns) in glyphs[start..i].iter().zip(&columns[start..i]) {
            if !line.is_empty() && used + columns > width {
                lines.push((std::mem::take(&mut line), join));

                (join, used) = (Join::Cut, 0);
            }

            line.push(*g);

            used += columns;
        }
    }

    if !line.is_empty() || lines.is_empty() {
        lines.push((line, join));
    }

    lines
}

/// Divide `room` columns between a table's columns: those that fit an equal
/// share take what they need, and the wide ones split what is left.
fn share(natural: &[usize], room: usize) -> Vec<usize> {
    let mut widths = natural.to_vec();

    if natural.iter().sum::<usize>() <= room {
        return widths;
    }

    let mut order: Vec<usize> = (0..natural.len()).collect();

    order.sort_by_key(|c| natural[*c]);

    let mut left = room;

    for (done, c) in order.iter().enumerate() {
        let fair = (left / (order.len() - done)).max(3);

        widths[*c] = natural[*c].min(fair);

        left = left.saturating_sub(widths[*c]);
    }

    widths
}

/// A footnote's mark: raised digits for a number, its name otherwise.
fn note_mark(name: &str) -> String {
    let digits: Option<String> = name.chars().map(|c| tex::small(c, '^').filter(|_| c.is_ascii_digit())).collect();

    digits.filter(|d| !d.is_empty()).unwrap_or_else(|| format!("[{name}]"))
}

/// Where the next `<` after the first character is, or the end.
fn next_tag(source: &str) -> usize {
    source.char_indices().skip(1).find(|(_, c)| *c == '<').map_or(source.len(), |(i, _)| i)
}

struct HtmlTag {
    name: String,

    attrs: Vec<(String, String)>,

    closing: bool,
}

impl HtmlTag {
    fn get(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// The tag `source` starts with, and its length. `None` when the `<` is only
/// a less-than sign.
fn parse_tag(source: &str) -> Option<(HtmlTag, usize)> {
    let bytes = source.as_bytes();

    if bytes.first() != Some(&b'<') {
        return None;
    }

    let closing = bytes.get(1) == Some(&b'/');

    let start = 1 + usize::from(closing);

    let mut at = start;

    while bytes.get(at).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-') {
        at += 1;
    }

    if at == start || !bytes[start].is_ascii_alphabetic() {
        return None;
    }

    let name = source[start..at].to_ascii_lowercase();

    let mut attrs = Vec::new();

    let is_space = |b: &u8| b.is_ascii_whitespace();

    loop {
        while bytes.get(at).is_some_and(|b| is_space(b) || *b == b'/') {
            at += 1;
        }

        match bytes.get(at) {
            None => return None,

            Some(b'>') => return Some((HtmlTag { name, attrs, closing }, at + 1)),

            Some(_) => {}
        }

        let key = at;

        while bytes.get(at).is_some_and(|b| !is_space(b) && !matches!(b, b'=' | b'>' | b'/')) {
            at += 1;
        }

        // A stray `=` is skipped, so the loop always moves on.
        if at == key {
            at += 1;

            continue;
        }

        let key = source[key..at].to_ascii_lowercase();

        while bytes.get(at).is_some_and(is_space) {
            at += 1;
        }

        if bytes.get(at) != Some(&b'=') {
            attrs.push((key, String::new()));

            continue;
        }

        at += 1;

        while bytes.get(at).is_some_and(is_space) {
            at += 1;
        }

        let value = match bytes.get(at) {
            Some(quote @ (b'"' | b'\'')) => {
                let open = at + 1;

                let close = open + bytes[open..].iter().position(|b| b == quote)?;

                at = close + 1;

                &source[open..close]
            }

            _ => {
                let open = at;

                while bytes.get(at).is_some_and(|b| !is_space(b) && *b != b'>') {
                    at += 1;
                }

                &source[open..at]
            }
        };

        attrs.push((key, decode(value)));
    }
}

fn strip_tags(source: &str) -> String {
    let mut out = String::with_capacity(source.len());

    let last_close = source.rfind('>').unwrap_or(0);

    let mut at = 0;

    while at < source.len() {
        let rest = &source[at..];

        if let Some((_, len)) = parse_tag(rest).filter(|_| at <= last_close) {
            at += len;

            continue;
        }

        let end = next_tag(rest);

        out.push_str(&rest[..end]);

        at += end;
    }

    out
}

/// HTML's character references written as the characters they stand for.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    let mut rest = text;

    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);

        rest = &rest[at..];

        let found = rest
            .char_indices()
            .take(10)
            .find(|(_, c)| *c == ';')
            .and_then(|(end, _)| Some((entity(&rest[1..end])?, end)));

        match found {
            Some((ch, end)) => {
                out.push(ch);

                rest = &rest[end + 1..];
            }

            None => {
                out.push('&');

                rest = &rest[1..];
            }
        }
    }

    out.push_str(rest);

    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,

            None => number.parse().ok()?,
        };

        return char::from_u32(code).filter(|c| !c.is_control());
    }

    Some(match name {
        "amp" => '&',

        "lt" => '<',

        "gt" => '>',

        "quot" => '"',

        "apos" => '\'',

        "nbsp" => '\u{a0}',

        "copy" => '©',

        "reg" => '®',

        "trade" => '™',

        "hellip" => '…',

        "mdash" => '—',

        "ndash" => '–',

        "middot" => '·',

        "bull" => '•',

        "times" => '×',

        "rarr" => '→',

        "larr" => '←',

        "uarr" => '↑',

        "darr" => '↓',

        "check" => '✓',

        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;

    use crate::highlight::SyntaxHighlighter;

    fn page(text: &str, width: usize) -> Page {
        static PALETTE: OnceLock<UiPalette> = OnceLock::new();

        // One picture can be drawn, on 4 by 2 cells; every other is text.
        let mut place = |target: &str, _: Option<&str>, _| (target == "drawn.png").then_some(Picture { id: 7, cols: 4, rows: 2 });

        lay_out(text, width, *PALETTE.get_or_init(|| SyntaxHighlighter::new().ui_palette()), &mut place)
    }

    /// The page as it looks, one string a row, without the spaces at the end.
    fn shown(text: &str, width: usize) -> Vec<String> {
        page(text, width).rows.iter().map(|r| r.text().trim_end().to_string()).collect()
    }

    fn style_of(page: &Page, piece: &str) -> Style {
        let found = page.rows.iter().flat_map(|r| &r.spans).find(|(_, t)| t.contains(piece));

        found.unwrap_or_else(|| panic!("{piece:?} is on the page")).0
    }

    #[test]
    fn marks_become_styles() {
        let page = page("A **bold** and *slanted* and ~~gone~~ and `code` word.", 80);

        assert_eq!(page.rows[0].text(), "A bold and slanted and gone and code word.");

        for (piece, modifier) in [("bold", Modifier::BOLD), ("slanted", Modifier::ITALIC), ("gone", Modifier::CROSSED_OUT)] {
            assert!(style_of(&page, piece).add_modifier.contains(modifier), "{piece}");
        }

        assert_ne!(style_of(&page, "code").fg, style_of(&page, "word").fg, "code has a colour of its own");
    }

    #[test]
    fn paragraphs_wrap_at_words_and_join_soft_breaks() {
        assert_eq!(shown("one two three\nfour five", 14), ["one two three", "four five"]);

        assert_eq!(shown("a\n\nb", 20), ["a", "", "b"], "an empty row sets paragraphs apart");

        assert_eq!(shown("a  \nb", 20), ["a", "b"], "two spaces break the line");

        assert_eq!(shown("abcdefghijklmnopqrstuvwxyz", 12), ["abcdefghijkl", "mnopqrstuvwx", "yz"], "a word longer than a row is cut");
    }

    #[test]
    fn wide_characters_wrap_by_the_columns_they_take() {
        assert_eq!(shown("日本語日本語日本", 12), ["日本語日本語", "日本"]);

        let rows = shown("Tiếng Việt có dấu vẫn phải xuống dòng đúng chỗ", 20);

        assert!(rows.iter().all(|r| measure::width(r) <= 20), "{rows:?}");

        assert_eq!(rows.join(" "), "Tiếng Việt có dấu vẫn phải xuống dòng đúng chỗ");
    }

    #[test]
    fn lists_hang_their_text_and_count_on() {
        assert_eq!(
            shown("- one two three four\n  - deep\n- last\n\n3. third\n4. fourth", 14),
            ["• one two", "  three four", "  ◦ deep", "• last", "", "3. third", "4. fourth"],
        );

        assert_eq!(shown("- [x] done\n- [ ] open", 20), ["☑ done", "☐ open"]);

        assert_eq!(shown("-\n- b", 20), ["•", "• b"], "an empty item keeps its bullet");
    }

    #[test]
    fn quotes_carry_their_bar_through_every_row() {
        assert_eq!(shown("> one\n>\n> two\n> > three", 20), ["▎ one", "▎", "▎ two", "▎", "▎ ▎ three"]);

        assert_eq!(shown("> [!WARNING]\n> Careful.", 20), ["▎ Warning", "▎ Careful."]);
    }

    #[test]
    fn code_keeps_its_shape_in_a_box() {
        assert_eq!(
            shown("```rust\nfn x() {\n\ty();\n}\n```", 20),
            ["╭─ rust ───────────╮", "│ fn x() {         │", "│     y();         │", "│ }                │", "╰──────────────────╯"],
        );

        let page = page("```\nabcdefghijklmnop\n```", 12);

        assert_eq!(page.rows[2].join, Join::Cut, "a long line goes on in the next row");

        assert_eq!(page.rows[2].text(), "│ ijklmnop │");
    }

    #[test]
    fn code_is_coloured_when_it_comes_into_view() {
        let mut page = page("intro\n\n```rust\nlet x = 1;\n```\n\n```rust\nlet y = 2;\n```", 40);

        let first = page.rows.iter().position(|r| r.text().contains("let x")).unwrap();

        let highlighter = SyntaxHighlighter::new();

        page.paint(0..first + 1, |code, tag| highlighter.highlight_tagged(code, tag));

        assert!(page.rows[first].spans.len() > 3, "the block on screen is coloured");

        assert_eq!(page.rows[first].text(), format!("│ {:36} │", "let x = 1;"), "and reads the same");

        let second = page.rows.iter().position(|r| r.text().contains("let y")).unwrap();

        assert_eq!(page.rows[second].spans.len(), 3, "the one below is left for later");
    }

    #[test]
    fn a_table_lines_up_and_wraps_its_widest_column() {
        assert_eq!(
            shown("| a | b |\n|---|--:|\n| x | 10 |\n| long | 2 |", 40),
            ["a    │   b", "─────┼────", "x    │  10", "long │   2"],
        );

        let rows = shown("| key | what |\n|---|---|\n| a | one two three four five six |\n| b | short |\n| c | short |", 22);

        assert_eq!(
            rows,
            ["key │ what", "────┼─────────────────", "a   │ one two three", "    │ four five six", "b   │ short", "c   │ short"],
        );

        let emoji = shown("| a | b |\n|---|---|\n| ⚠\u{fe0f} | x |\n| 日本 | y |", 40);

        assert!(emoji[2].ends_with(" │ x") && emoji[3].ends_with(" │ y"), "{emoji:?}");

        assert_eq!(measure::width(&emoji[2]), measure::width(&emoji[3]), "wide cells still line up: {emoji:?}");
    }

    #[test]
    fn rows_that_cannot_be_told_apart_get_a_line_between_them() {
        let rows = shown("| a | b |\n|---|---|\n| one two three four | five six seven eight |\n| x | y |", 24);

        assert!(rows.iter().filter(|r| r.contains('┼')).count() == 2, "{rows:?}");
    }

    #[test]
    fn a_table_with_too_many_columns_is_set_row_by_row() {
        assert_eq!(
            shown("| name | first value | second value |\n|---|---|---|\n| one | 1111111111 | 2222222222 |\n| two | 3 | 4 |", 24),
            [
                "name        │ one",
                "first value │ 1111111111",
                "second      │ 2222222222",
                "value       │",
                "",
                "name         │ two",
                "first value  │ 3",
                "second value │ 4",
            ],
        );
    }

    #[test]
    fn html_reads_the_way_a_browser_shows_it() {
        let html = "<h1 align=\"center\">ocode</h1>\n\n<p align=\"center\"><b>fast</b> &amp; small &copy;<br>second</p>\n\n<!-- hidden -->\n\nPress <kbd>Esc</kbd>.";

        let rows = shown(html, 41);

        assert_eq!(rows[0], format!("{}ocode", " ".repeat(18)));

        assert_eq!(rows[3], format!("{}fast & small ©", " ".repeat(13)));

        assert_eq!(rows[4], format!("{}second", " ".repeat(17)));

        assert_eq!(rows.last().unwrap(), "Press Esc.");

        assert!(!rows.concat().contains("hidden"));

        assert_eq!(shown("a < b and c > d", 30), ["a < b and c > d"], "a less-than sign is no tag");

        assert_eq!(shown("<script>alert(1)</script>\n\ntext", 30), ["text"]);
    }

    #[test]
    fn html_lists_and_tables_are_laid_out_like_markdown_ones() {
        assert_eq!(
            shown("<ul>\n<li>one\n<ol><li>in</ol>\n<li>two</li>\n</ul>", 30),
            ["• one", "  1. in", "• two"],
            "closing tags may be left out",
        );

        assert_eq!(
            shown("<table><tr><th>k<th>v<tr><td>a<td>1</table>", 30),
            ["k   │ v", "────┼────", "a   │ 1"],
        );

        assert_eq!(shown("<details><summary>More</summary>\n\nhere\n\n</details>", 30), ["▾ More", "", "here"]);
    }

    /// Blocks inside a cell have no rows of their own yet, and must not be set
    /// above the table they stand in.
    #[test]
    fn blocks_in_a_cell_stay_in_it() {
        assert_eq!(shown("<table><tr><td>A</td><td><p>B</p><p>C</p></td></tr></table>", 30), ["A   │ B", "    │ C"]);

        assert_eq!(
            shown("<table>\n<tr><td>\n\n### Fast\n\n- one\n- two\n\n```sh\na  b\n```\n\n</td><td>\n\n> quoted\n\n---\n\nlast\n\n</td></tr>\n</table>\n\nafter", 40),
            ["Fast  │ quoted", "• one │ last", "• two │", "a\u{a0}\u{a0}b  │", "", "after"],
        );

        let nested = "<table><tr><td><table><tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></table></td><td>\n\n| a | b |\n|---|---|\n| c | d |\n\n</td></tr></table>";

        assert_eq!(shown(nested, 40), ["1\u{a0}\u{a0} 2 │ a\u{a0}\u{a0} b", "3     │ c\u{a0}\u{a0} d"], "a table in a table is a line for each row");

        assert_eq!(shown("<table><tr><td>never closed", 30), ["never closed"]);

        assert_eq!(shown("<table><tr><td align=\"right\">1</td></tr><tr><td>long</td></tr></table>", 30), ["   1", "long"]);
    }

    #[test]
    fn an_unclosed_tag_does_not_leak_into_the_next_paragraph() {
        let page = page("a <b>b\n\nplain", 30);

        assert!(style_of(&page, "b").add_modifier.contains(Modifier::BOLD));

        assert!(!style_of(&page, "plain").add_modifier.contains(Modifier::BOLD));

        let page = self::page("<p><b>loud</p>\n\nplain", 30);

        assert!(!style_of(&page, "plain").add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn links_know_their_place_and_target() {
        let page = page("See [the docs](docs/a.md#part) and ![a picture](pic.png).", 60);

        let row = &page.rows[0];

        assert_eq!(row.text(), "See the docs and ▣ a picture.");

        assert_eq!(page.links, ["docs/a.md#part", "pic.png"]);

        assert_eq!(row.links, [(4..12, 0), (17..28, 1)]);

        let badge = self::page("[![build](b.svg)](https://ci.example)", 60);

        assert_eq!(badge.links, ["https://ci.example"], "a badge leads where its link does");
    }

    #[test]
    fn a_picture_that_can_be_drawn_takes_rows_of_its_own() {
        let page = page("before ![some *words*](drawn.png) after\n\n<p align=\"center\"><img src=\"drawn.png\"><br><b>below</b></p>", 24);

        let looks: Vec<String> = page
            .rows
            .iter()
            .map(|r| if r.picture.is_some() { format!("{}[picture]", " ".repeat(r.links[0].0.start)) } else { r.text() })
            .collect();

        assert_eq!(
            looks,
            ["before", "[picture]", "[picture]", "after", "", "          [picture]", "          [picture]", "         below"],
        );

        assert!(page.rows.iter().all(|r| measure::width(&r.text()) <= 24));

        assert_eq!(page.links, ["drawn.png", "drawn.png"], "a click on it opens the file");

        assert_eq!(self::page("| ![a](drawn.png) |\n|---|", 24).rows[0].text(), "▣ a", "a table keeps its rows");
    }

    #[test]
    fn headings_are_named_like_github_names_them() {
        let page = page("# Hello, World!\n\n## Cài đặt\n\n## Cài đặt\n\n### `code` & more", 40);

        for (at, name) in ["hello-world", "cài-đặt", "cài-đặt-1", "code--more"].into_iter().enumerate() {
            assert_eq!(page.anchors.get(name), Some(&page.headings[at]), "{name}");
        }

        assert_eq!(page.rows[page.headings[1]].text(), "Cài đặt");
    }

    #[test]
    fn places_go_by_the_names_the_document_gives_them() {
        let page = page("<a id=\"readme-top\"></a>\n\n# Title\n\n## Setup guide {#Setup}\n\ntext <a name=\"here\"></a> more\n\n<h3 id=\"last\">End</h3>", 40);

        let row = |name: &str| page.rows[page.anchors[name]].text();

        assert_eq!(row("readme-top"), "Title");

        assert_eq!((row("setup").as_str(), row("setup-guide").as_str()), ("Setup guide", "Setup guide"));

        assert_eq!(row("here"), "text more");

        assert_eq!(row("last"), "End");
    }

    #[test]
    fn formulas_are_written_in_unicode_and_money_is_not() {
        assert_eq!(shown("$\\frac{a+b}{c}$ and $q^{n-k}$", 40), ["(a+b)/c and qⁿ⁻ᵏ"]);

        assert_eq!(shown("$$a \\\\ b+c$$", 21), ["          a", "         b+c"], "on rows of its own, in the middle");

        assert_eq!(shown("from $5 to $10 today", 40), ["from $5 to $10 today"]);
    }

    #[test]
    fn footnotes_are_numbered_marks() {
        assert_eq!(shown("text[^1]\n\n[^1]: the note", 40), ["text¹", "", "¹ the note"]);
    }

    #[test]
    fn rows_point_back_at_their_source() {
        let source = "# Title\n\npara one\nstill one\n\n- item\n\n```\ncode a\ncode b\n```\n\nlast";

        let page = page(source, 40);

        let line_of = |piece: &str| page.rows.iter().find(|r| r.text().contains(piece)).unwrap().line;

        for (piece, line) in [("Title", 0), ("para one", 2), ("item", 5), ("code a", 8), ("code b", 9), ("last", 12)] {
            assert_eq!(line_of(piece), line, "{piece}");
        }

        assert!(page.rows.windows(2).all(|w| w[0].line <= w[1].line), "in order, so a place can be looked up");
    }

    /// Whatever a file holds, laying it out ends, and no row runs past the
    /// width, however narrow.
    #[test]
    fn hostile_input_stays_within_the_page() {
        let deep_quote = "> ".repeat(5000) + "x";

        let deep_list: String = (0..300).map(|i| format!("{}- x\n", "  ".repeat(i))).collect();

        let nested_html = "<ul><li>".repeat(3000) + "x";

        let cases = [
            deep_quote,
            deep_list,
            nested_html,
            "<".repeat(100_000),
            "<a ".repeat(30_000),
            "&".repeat(100_000),
            "$\\frac{".repeat(5000) + "$",
            "^{".repeat(2000) + "$x^{" + &"{".repeat(2000) + "$",
            "|a".repeat(500) + "|\n" + &"|-".repeat(500) + "|\n" + &"|b".repeat(500) + "|",
            "<table><tr><td><table><tr><td>x".to_string(),
            "[a](<b> \"c".repeat(2000),
            "\u{200d}\u{fe0f}\u{1f3fb}".repeat(200),
            "```\n\u{1b}[31mred\u{7}\n```".to_string(),
            "</li></ul></table></p></details>".repeat(100),
        ];

        for (i, case) in cases.iter().enumerate() {
            for width in [1, 13, 80] {
                let page = page(case, width);

                let widest = page.rows.iter().map(|r| measure::width(&r.text())).max().unwrap_or(0);

                // Nesting may take what is left of a narrow page, and then a
                // table still needs three columns for each of its own.
                assert!(widest <= width.max(MIN_WIDTH) + 2 * MAX_DEPTH + 500 * 6, "case {i} at {width}: {widest}");
            }
        }
    }
}
