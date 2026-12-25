use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::abbrev;
use crate::buffer::{self, Buffer, DiskEvent};
use crate::complete::{self, Popup};
use crate::highlight::SyntaxHighlighter;
use crate::lean;
use crate::media::{self, Loaded, Media};
use crate::pictures::{self, Pictures};
use crate::reader::Reader;
use crate::tree::FileTree;

/// A place to come back to after following a definition or a link.
struct Jump {
    path: PathBuf,

    /// Char index of the caret there.
    at: usize,

    read_only: bool,
}

/// Changes Lean offered for the caret's line, such as several proofs `apply?`
/// found, waiting for one to be chosen.
pub struct Choice {
    pub actions: Vec<lean::Action>,

    pub selected: usize,
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Focus {
    Tree,

    Editor,
}

pub struct Search {
    pub query: String,
}

/// Longest selection that seeds the find query when Ctrl+F opens it.
const SEARCH_SEED_MAX: usize = 100;

/// Lines the editor view moves per wheel event.
const EDITOR_SCROLL_STEP: isize = 3;

/// How soon a second press must follow to make a double click: macOS's own
/// default, since a terminal does not pass the system setting on.
const MULTI_CLICK: Duration = Duration::from_millis(500);

/// Rows the file tree scrolls per wheel event. Deliberately one: a trackpad
/// emits a burst of events per gesture, and a bigger step makes the list bolt.
const TREE_SCROLL_STEP: isize = 1;

/// How long the welcome screen's wordmark takes to form.
const INTRO: Duration = Duration::from_millis(900);

/// How to install Lean, short enough for the status bar and to copy from it.
pub const INSTALL_LEAN: &str = "brew install elan-init && elan default stable";

/// A dependency's or a toolchain's Lean source is read, never edited, however
/// it was reached: from the command line, the tree or a definition.
fn mark_dependency(buf: &mut Buffer) {
    if buf.is_lean() && lean::in_dependency(&buf.path) {
        buf.read_only = true;
    }
}

/// Where a link in a document leads.
#[derive(Debug, PartialEq)]
pub enum Destination {
    Web(String),

    /// A heading of the same document.
    Heading(String),

    /// A file, and the part of it named after the `#`.
    File(PathBuf, Option<String>),

    /// Nowhere ocode goes, and why.
    Nowhere(String),
}

/// Work out where `target`, written in the document `from`, leads. Paths go by
/// the document's folder; one starting with `/` by `root`, the way GitHub reads
/// it. Of web addresses only the schemes documents link with are let through.
pub fn destination(target: &str, from: &Path, root: &Path) -> Destination {
    let target = target.trim();

    if let Some(slug) = target.strip_prefix('#') {
        return Destination::Heading(percent_decode(slug).to_lowercase());
    }

    if target.starts_with("//") {
        return Destination::Web(format!("https:{target}"));
    }

    let scheme = target.split(['/', '?', '#']).next().and_then(|head| head.split_once(':')).map(|(scheme, _)| scheme);

    match scheme.map(str::to_lowercase).as_deref() {
        Some("http" | "https" | "mailto") => return Destination::Web(target.to_string()),

        Some(other) => return Destination::Nowhere(format!("ocode does not open {other}: links")),

        None => {}
    }

    let (path, part) = match target.split_once('#') {
        Some((path, part)) => (path, Some(percent_decode(part).to_lowercase())),

        None => (target, None),
    };

    let path = percent_decode(path.split('?').next().unwrap_or_default());

    if path.is_empty() {
        return Destination::Nowhere("The link is empty".to_string());
    }

    // On Windows `\\server\share` is a file like any other, and to look whether
    // it is there would already call that server and sign in to it.
    if path.starts_with(['/', '\\']) && path[1..].starts_with(['/', '\\']) {
        return Destination::Nowhere("ocode does not open files on other machines".to_string());
    }

    let found = match path.strip_prefix('/') {
        Some(inside) if root.join(inside).exists() => root.join(inside),

        _ => buffer::parent_dir(from).join(&path),
    };

    // A folder shows its README, the way it does on GitHub.
    let found = if found.is_dir() { found.join("README.md") } else { found };

    if found.is_file() {
        Destination::File(found, part)
    } else {
        Destination::Nowhere(format!("No such file: {path}"))
    }
}

fn percent_decode(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());

    let bytes = text.as_bytes();

    let mut i = 0;

    while i < bytes.len() {
        let pair = bytes.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');

        let byte = pair.and_then(|p| std::str::from_utf8(p).ok()).and_then(|p| u8::from_str_radix(p, 16).ok());

        out.push(byte.unwrap_or(bytes[i]));

        i += if byte.is_some() { 3 } else { 1 };
    }

    String::from_utf8_lossy(&out).into_owned()
}

/// Hand a web address to the system's own opener. No shell sees it, and
/// [`destination`] has made sure it is a web address.
fn open_outside(url: &str) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut command = Command::new("rundll32");

        command.arg("url.dll,FileProtocolHandler");

        command
    } else {
        Command::new("xdg-open")
    };

    let mut child = command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;

    // Waited for out of the way, so it does not linger as a zombie.
    std::thread::spawn(move || child.wait());

    Ok(())
}

fn in_area(area: Option<(u16, u16, u16, u16)>, (col, row): (u16, u16)) -> bool {
    let Some((x, y, w, h)) = area else {
        return false;
    };

    col >= x && col < x + w && row >= y && row < y + h
}

pub struct App {
    pub buffer: Option<Buffer>,

    /// A non-text file (image or other binary) open in place of a text buffer;
    /// `buffer` and `media` are never both `Some`.
    pub media: Option<Media>,

    /// Cell box (x, y, cols, rows) where the run loop should paint the open
    /// image; set by the renderer each frame, `None` when no image is shown.
    pub image_cells: Option<(u16, u16, u16, u16)>,

    /// Bumped every time `media` is replaced, so the run loop can tell one open
    /// image from the next even when both land on the same cell box. Must be
    /// bumped alongside any assignment to `media`.
    media_epoch: u64,

    /// First visible row of the media inspector (metadata, then the hex dump).
    pub media_scroll: u64,

    /// Whether an open image is showing its metadata instead of the picture.
    /// Binaries always show the inspector, so this only applies to images.
    pub media_info: bool,

    /// Rows the inspector can show at once, recorded each render so paging and
    /// clamping know the step.
    pub media_rows: usize,

    /// Whether Markdown is shown formatted. Ctrl+P flips it, and the next
    /// Markdown file opens the way the last one was left.
    pub reading: bool,

    /// Whether the open file was empty when a key came for it. It is being
    /// written then, and turns into a page when Ctrl+P says so, not under the
    /// second letter.
    writing: bool,

    pub reader: Reader,

    pub pictures: Pictures,

    /// Where the formatted page was last drawn, and the column its text starts
    /// in, to map the mouse to it.
    pub reader_area: Option<(u16, u16, u16, u16)>,

    pub reader_left: u16,

    /// When the welcome screen's wordmark started to form; `None` once it has.
    intro: Option<Instant>,

    /// Whether the terminal has the symbols for file icons.
    pub icons: bool,

    pub tree: FileTree,

    pub highlighter: SyntaxHighlighter,

    pub focus: Focus,

    pub tree_visible: bool,

    pub search: Option<Search>,

    /// When `Some(idx)` the startup style picker is shown with `idx` highlighted;
    /// `None` once a style has been chosen and the editor is active.
    pub picker: Option<usize>,

    pub status: String,

    /// When set, `status` is a success "flash" (green) that auto-clears at this
    /// instant; `None` means a persistent message (or none).
    pub status_until: Option<Instant>,

    pub status_ok: bool,

    pub quit_confirm: bool,

    /// Set after a refused save when the file changed on disk; a second Ctrl+S
    /// then overwrites it.
    pub overwrite_confirm: bool,

    /// Set when Esc has nothing left to cancel; a second Esc then quits.
    pub esc_confirm: bool,

    /// A file the user asked to open while the current buffer has unsaved edits;
    /// opening it again confirms discarding those edits.
    pub pending_open: Option<PathBuf>,

    pub should_quit: bool,

    /// Visible editor text rows, updated every render so paging knows the step.
    pub page_rows: usize,

    /// Editor text area (x, y, w, h) and its gutter width, recorded each render
    /// so a mouse position can be mapped back to a buffer line and column.
    pub editor_area: Option<(u16, u16, u16, u16)>,

    pub gutter_w: u16,

    /// Inner area of the file tree from the last render, for routing the mouse.
    pub tree_area: Option<(u16, u16, u16, u16)>,

    /// Set while the wheel has scrolled the view away from the caret, so the
    /// renderer stops pulling the view back until the caret moves again.
    pub scroll_free: bool,

    /// Same, for the file tree: the wheel scrolls the list without dragging the
    /// selection along, so the renderer must not chase the selection either.
    pub tree_scroll_free: bool,

    /// Row a previous click selected. Clicking it again opens it, so a stray
    /// click only moves the selection. Tracked separately from `tree.selected`
    /// because row 0 starts selected and would otherwise open on first click.
    pub tree_click: Option<usize>,

    /// System clipboard handle (`None` if the platform has none); copies also go
    /// to `clip_internal` so paste still works without a system clipboard.
    clipboard: Option<arboard::Clipboard>,

    clip_internal: String,

    /// Lean's server, while a Lean file is open and Lean is installed.
    pub lean: Option<lean::Session>,

    /// The Lean file the server could not be started for, so it is not tried
    /// again on every turn of the loop.
    lean_failed: Option<PathBuf>,

    /// Lean was looked for and is not installed: the panel says how to get it.
    pub lean_missing: bool,

    /// Whether the goals panel is shown beside a Lean file (Ctrl+G).
    pub infoview: bool,

    /// Where the goals panel was last drawn, for the mouse wheel.
    pub infoview_area: Option<(u16, u16, u16, u16)>,

    /// Lines of the goals panel scrolled past. A long context in Mathlib
    /// pushes the `⊢` target below the fold.
    pub infoview_scroll: usize,

    /// The caret the panel was scrolled for; moving it starts from the top.
    infoview_caret: Option<usize>,

    /// The names Lean offers for the word being typed in a Lean file.
    pub completion: Option<Popup>,

    /// A completion asked for by a keystroke, sent once the server has the
    /// text that keystroke made.
    completion_wanted: bool,

    /// Where the caret was drawn, to put the completion list under it.
    pub caret_cell: Option<(u16, u16)>,

    /// The last press of the left button in the editor: when, on which cell,
    /// and how many presses in a row, to tell a double or triple click.
    last_click: Option<(Instant, (u16, u16), u8)>,

    /// Several suggestions from Lean to choose between.
    pub choice: Option<Choice>,

    /// Ctrl+T asked Lean what it can apply; its answer is acted on when it
    /// comes.
    actions_wanted: bool,

    /// Ctrl+D asked Lean where the name at the caret is defined.
    definition_wanted: bool,

    /// Where definitions were followed from, latest last, for Ctrl+O.
    jumps: Vec<Jump>,
}

impl App {
    pub fn new(path: PathBuf, force_picker: bool) -> Result<Self> {
        let mut highlighter = SyntaxHighlighter::new();

        let is_dir = path.is_dir();

        let (buffer, media, tree_root, focus, tree_visible) = if is_dir {
            // Open on the welcome screen alone; the file browser is one Enter (or
            // Ctrl+B) away rather than taking half the screen unprompted.
            (None, None, path.clone(), Focus::Editor, false)
        } else {
            let root = buffer::parent_dir(&path);

            // Spelled the way the tree spells it, which knows it by that.
            let path = root.join(path.file_name().unwrap_or_default());

            match media::classify(&path)? {
                Loaded::Text => {
                    let syntax = highlighter.syntax_name_for_path(&path);

                    let mut buf = Buffer::open(path.clone(), syntax)?;

                    mark_dependency(&mut buf);

                    (Some(buf), None, root, Focus::Editor, false)
                }

                Loaded::Media(m) => (None, Some(m), root, Focus::Editor, false),
            }
        };

        // Use the saved style and skip the picker, unless this is the first run
        // or the user explicitly asked to re-pick with `--style`.
        let saved = crate::config::saved_theme().and_then(|name| highlighter.theme_index(&name));

        let picker = match saved {
            Some(idx) => {
                highlighter.set_theme(idx);

                if force_picker { Some(idx) } else { None }
            }

            None => Some(highlighter.current_theme()),
        };

        let mut app = Self {
            buffer,
            media,
            image_cells: None,
            media_epoch: 0,
            media_scroll: 0,
            media_info: false,
            media_rows: 1,
            reading: crate::config::setting("markdown").as_deref() != Some("source"),
            writing: false,
            reader: Reader::default(),
            pictures: Pictures::new(pictures::wanted()),
            reader_area: None,
            reader_left: 0,
            intro: None,
            icons: crate::icons::wanted(),
            tree: FileTree::new(tree_root),
            highlighter,
            focus,
            tree_visible,
            search: None,
            picker,
            status: String::new(),
            status_until: None,
            status_ok: false,
            quit_confirm: false,
            overwrite_confirm: false,
            esc_confirm: false,
            pending_open: None,
            should_quit: false,
            page_rows: 1,
            editor_area: None,
            gutter_w: 0,
            tree_area: None,
            scroll_free: false,
            tree_scroll_free: false,
            tree_click: None,
            clipboard: arboard::Clipboard::new().ok(),
            clip_internal: String::new(),
            lean: None,
            lean_failed: None,
            lean_missing: false,
            infoview: true,
            infoview_area: None,
            infoview_scroll: 0,
            infoview_caret: None,
            completion: None,
            completion_wanted: false,
            caret_cell: None,
            last_click: None,
            choice: None,
            actions_wanted: false,
            definition_wanted: false,
            jumps: Vec::new(),
        };

        if let Some(path) = app.open_path().map(Path::to_path_buf) {
            app.tree.select(&path);
        }

        Ok(app)
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        // Any keystroke hands both views back to their cursors after a scroll,
        // and drops a half-finished click (the selection may have moved since).
        self.scroll_free = false;

        self.tree_scroll_free = false;

        self.tree_click = None;

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if self.picker.is_some() {
            self.on_picker_key(key, ctrl);

            return;
        }

        self.settle_abbreviation(&key);

        self.writing |= self.buffer.as_ref().is_some_and(|b| b.rope.len_chars() == 0);

        let is_quit_key = ctrl && key.code == KeyCode::Char('q');

        if !is_quit_key {
            self.quit_confirm = false;
        }

        if !(ctrl && key.code == KeyCode::Char('s')) {
            self.overwrite_confirm = false;
        }

        if key.code != KeyCode::Esc {
            self.esc_confirm = false;
        }

        if self.search.is_some() {
            self.on_search_key(key);

            return;
        }

        if key.code == KeyCode::F(12) {
            return self.ask_definition();
        }

        if ctrl && key.code == KeyCode::Char('p') {
            return self.toggle_reading();
        }

        if self.reading_here() && self.focus == Focus::Editor && self.on_reader_key(&key) {
            return;
        }

        if self.refuses_edit(&key) {
            return self.set_error("Read-only: a library file, opened to read (Ctrl+O goes back)".to_string());
        }

        if ctrl {
            match key.code {
                KeyCode::Char('q') => return self.request_quit(),

                KeyCode::Char('s') => return self.save(),

                KeyCode::Char('b') => return self.toggle_tree(),

                KeyCode::Char('f') => return self.open_search(),

                KeyCode::Char('c') => return self.copy(),

                KeyCode::Char('x') => return self.cut(),

                KeyCode::Char('v') => return self.paste(),

                KeyCode::Char('a') => return self.select_all(),

                KeyCode::Char('r') => return self.reload(),

                KeyCode::Char('g') => return self.toggle_infoview(),

                KeyCode::Char('t') => return self.ask_suggestion(),

                KeyCode::Char('d') => return self.ask_definition(),

                KeyCode::Char('o') => return self.jump_back(),

                // Ctrl+Space, where the system has not taken it for switching
                // input sources; the list also opens by itself as names are typed.
                KeyCode::Char(' ') => return self.open_completion(),

                // Toggle comment. A legacy terminal sends Ctrl+/ as byte 0x1F,
                // which crossterm cannot tell from Ctrl+7; a terminal speaking
                // the kitty keyboard protocol reports Ctrl+/ directly. Accept
                // both so the key works everywhere.
                KeyCode::Char('7') | KeyCode::Char('/') => return self.comment_toggle(),

                // Other Ctrl combos (Ctrl+arrows, Ctrl+Z/Y, …) fall through to
                // the focused pane.
                _ => {}
            }
        }

        // Esc peels back one layer at a time, then quits (search is handled
        // above): selection → file tree → quit (confirmed with a second Esc).
        if key.code == KeyCode::Esc {
            self.handle_escape();

            return;
        }

        match self.focus {
            Focus::Tree => self.on_tree_key(key),

            Focus::Editor => self.on_editor_key(key),
        }
    }

    /// A Lean abbreviation is settled by anything that is not part of typing
    /// it, before that thing runs, so Enter, a paste or a save see `∀` rather
    /// than `\forall`. Undo drops it instead, as it is about to bring back text
    /// from before the abbreviation, and Esc is left to keep it as typed.
    fn settle_abbreviation(&mut self, key: &KeyEvent) {
        let typing = self.focus == Focus::Editor && self.search.is_none();

        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        if buf.abbrev.is_none() {
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match key.code {
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Tab if typing && plain => {}

            KeyCode::Esc => {}

            KeyCode::Char('z' | 'Z' | 'y') if ctrl => buf.abbrev = None,

            _ => abbrev::commit_pending(buf),
        }
    }

    /// True only on the empty welcome screen — no file is open, text or media.
    fn on_welcome(&self) -> bool {
        self.buffer.is_none() && self.media.is_none()
    }

    /// Whether the open file is on screen as a formatted page. An empty one
    /// never is: there is nothing to read, only to write.
    pub fn reading_here(&self) -> bool {
        self.reading && !self.writing && self.buffer.as_ref().is_some_and(|b| b.is_markdown() && b.rope.len_chars() > 0)
    }

    /// Ctrl+P: between the formatted page and its source, keeping the place.
    fn toggle_reading(&mut self) {
        let reading = self.reading_here();

        let Some(buf) = self.buffer.as_mut().filter(|b| b.is_markdown()) else {
            return self.set_error("Only Markdown has a formatted view".to_string());
        };

        if buf.rope.len_chars() == 0 {
            return self.set_error("Nothing to show formatted yet".to_string());
        }

        if reading {
            // Left where it was opened, the caret is still where it was too.
            if let Some(line) = self.reader.place() {
                buf.clear_selection();

                buf.move_to_pos(line, 0);

                buf.scroll_row = line;
            }

            self.reader.clear_selection();
        } else {
            self.reader.open_at_line(buf.cursor_line, buf.cursor_line.saturating_sub(buf.scroll_row));
        }

        self.reading = !reading;

        self.writing = false;

        self.focus = Focus::Editor;

        self.clear_flash();
    }

    /// The keys of the formatted page: moving about in it, and a word on how
    /// to edit for those that would. No plain letter starts editing: a paste
    /// arrives as typed keys, and the rest of it would land in the file.
    /// Returns whether the key was taken.
    fn on_reader_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        let alt = key.modifiers.contains(KeyModifiers::ALT);

        let nav = if cfg!(target_os = "macos") { alt } else { ctrl };

        match key.code {
            KeyCode::Up if nav => self.reader.next_heading(false),

            KeyCode::Down if nav => self.reader.next_heading(true),

            KeyCode::Up => self.reader.scroll_by(-1),

            KeyCode::Down => self.reader.scroll_by(1),

            KeyCode::PageUp => self.reader.turn_page(false),

            KeyCode::PageDown => self.reader.turn_page(true),

            KeyCode::Home => self.reader.go_to_start(),

            KeyCode::End => self.reader.go_to_end(),

            KeyCode::Left | KeyCode::Right => {}

            KeyCode::Tab => self.reader.next_link(true),

            KeyCode::BackTab => self.reader.next_link(false),

            KeyCode::Enter if self.reader.pointed_at().is_some() => {
                let target = self.reader.pointed_at().map(str::to_string);

                self.follow_link(&target.unwrap_or_default());

                return true;
            }

            KeyCode::Char(' ') if !ctrl && !alt => self.reader.turn_page(true),

            // Commands that do not touch the text go on to do what they do.
            KeyCode::Char(c) if ctrl && !matches!(c, 'v' | 'x' | 'k' | 'K' | 'z' | 'Z' | 'y' | '/' | '7') => return false,

            // Option with an arrow, the way some terminals send it.
            KeyCode::Char(_) if alt => {}

            KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete => {
                self.set_error("This is the formatted view: Ctrl+P to edit".to_string());

                return true;
            }

            _ => return false,
        }

        self.clear_flash();

        true
    }

    fn handle_escape(&mut self) {
        if self.choice.take().is_some() {
            return;
        }

        if self.reading_here() && (self.reader.clear_selection() || self.reader.pointed.take().is_some()) {
            return;
        }

        if self.completion.as_ref().is_some_and(|p| p.shown) {
            self.close_completion();

            return;
        }

        if let Some(buf) = self.buffer.as_mut() {
            // A Lean abbreviation being typed is the innermost layer: Esc keeps
            // it as typed instead of replacing it.
            if abbrev::cancel(buf) {
                return;
            }

            if buf.selection().is_some() {
                buf.clear_selection();

                return;
            }
        }

        // Working in the code with the list still up (where a mouse click leaves
        // things): peel the sidebar away. This is a layer of its own, so it does
        // not arm the quit; the next Esc then offers the browser again exactly
        // like the keyboard path does.
        if self.tree_visible && self.focus == Focus::Editor && !self.on_welcome() {
            self.tree_visible = false;

            self.esc_confirm = false;

            self.clear_flash();

            return;
        }

        // A second Esc in a row confirms the quit, wherever focus landed (the
        // arming Esc below may have moved it into the freshly-opened tree).
        if self.esc_confirm {
            self.should_quit = true;

            return;
        }

        self.esc_confirm = true;

        let dirty = self.buffer.as_ref().map(|b| b.modified).unwrap_or(false);

        if dirty {
            self.set_error("Unsaved changes — Esc again to discard and quit".to_string());
        } else if !self.on_welcome() && !self.tree_visible {
            // A file is open (text or image/binary) with nothing to cancel: pop
            // the browser open AND focus it, so one Esc jumps to picking another
            // file. If it's already open (or we're on the welcome screen) leave
            // it untouched — just arm the quit.
            self.show_tree();

            self.set_error("Esc again to quit · or pick a file".to_string());
        } else {
            self.set_error("Esc again to quit".to_string());
        }
    }

    fn on_picker_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(sel) = self.picker else {
            return;
        };

        if ctrl && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('c')) {
            self.should_quit = true;

            return;
        }

        let count = self.highlighter.theme_count();

        match key.code {
            KeyCode::Up => self.picker = Some(sel.saturating_sub(1)),

            KeyCode::Down => self.picker = Some((sel + 1).min(count - 1)),

            KeyCode::Enter => self.apply_style(sel),

            KeyCode::Esc | KeyCode::Char('q') => self.should_quit = true,

            _ => {}
        }
    }

    fn apply_style(&mut self, idx: usize) {
        self.highlighter.set_theme(idx);

        if let Some(name) = self.highlighter.theme_names().get(idx) {
            let _ = crate::config::save_theme(name);
        }

        if let Some(buf) = self.buffer.as_mut() {
            buf.hl.invalidate(0);
        }

        self.picker = None;
    }

    fn on_tree_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.tree.move_up(),

            KeyCode::Down => self.tree.move_down(),

            KeyCode::Left => self.tree.collapse(),

            KeyCode::Right => self.tree.expand(),

            KeyCode::Tab => self.focus = Focus::Editor,

            // Enter or Space both open a file / toggle a directory.
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_tree_entry(false),

            _ => {}
        }
    }

    /// Route a mouse event to whichever pane the pointer is over. The picker is
    /// keyboard-only, so it swallows the mouse rather than acting on stale areas.
    pub fn on_mouse(&mut self, ev: MouseEvent) {
        if self.picker.is_some() {
            return;
        }

        // Mouse input disarms the same one-shot confirmations a keystroke does.
        // Without this an Esc armed before a click stays armed, and the next Esc
        // quits instead of re-arming.
        self.quit_confirm = false;

        self.overwrite_confirm = false;

        self.esc_confirm = false;

        // A click moves the caret off a Lean abbreviation being typed, which
        // settles it first, as any other keystroke would.
        if matches!(ev.kind, MouseEventKind::Down(_)) {
            if let Some(buf) = self.buffer.as_mut() {
                abbrev::commit_pending(buf);
            }
        }

        let at = (ev.column, ev.row);

        if self.tree_visible && in_area(self.tree_area, at) {
            self.on_tree_mouse(ev);
        } else if in_area(self.editor_area, at) {
            self.on_editor_mouse(ev);
        } else if in_area(self.reader_area, at) {
            self.on_reader_mouse(ev);
        } else if in_area(self.infoview_area, at) {
            match ev.kind {
                MouseEventKind::ScrollUp => self.scroll_infoview(-EDITOR_SCROLL_STEP),

                MouseEventKind::ScrollDown => self.scroll_infoview(EDITOR_SCROLL_STEP),

                _ => {}
            }
        }
    }

    /// Scroll the goals panel. The renderer clamps the far end, since only it
    /// knows how long the panel's text is at its width.
    fn scroll_infoview(&mut self, delta: isize) {
        self.infoview_scroll = self.infoview_scroll.saturating_add_signed(delta);
    }

    fn on_tree_mouse(&mut self, ev: MouseEvent) {
        let Some((_, y, _, _)) = self.tree_area else {
            return;
        };

        match ev.kind {
            // The wheel scrolls the list itself and leaves the selection alone,
            // the way any file browser behaves.
            MouseEventKind::ScrollUp => self.scroll_tree(-TREE_SCROLL_STEP),

            MouseEventKind::ScrollDown => self.scroll_tree(TREE_SCROLL_STEP),

            MouseEventKind::Down(MouseButton::Left) => {
                let idx = self.tree.scroll + (ev.row - y) as usize;

                if idx < self.tree.nodes.len() {
                    self.tree.selected = idx;

                    self.focus = Focus::Tree;

                    self.scroll_free = false;

                    self.tree_scroll_free = false;

                    // Expanding a folder is cheap and reversible, so it happens on
                    // the first click. Opening a file is not, so it takes two.
                    // Either way the row indices below may shift, which retires
                    // any half-finished click aimed at the old layout.
                    if self.tree.nodes[idx].is_dir {
                        self.tree_click = None;

                        self.activate_tree_entry(true);
                    } else if self.tree_click == Some(idx) {
                        self.tree_click = None;

                        // Opened with the mouse: keep the sidebar up so the next
                        // file is a click away (the keyboard still collapses it).
                        self.activate_tree_entry(true);
                    } else {
                        // First click only moves the selection, so a misclick
                        // never opens the wrong file.
                        self.tree_click = Some(idx);
                    }
                }
            }

            _ => {}
        }
    }

    fn scroll_tree(&mut self, delta: isize) {
        let visible = self.tree_area.map(|(_, _, _, h)| h as usize).unwrap_or(1);

        self.tree.scroll_view(delta, visible);

        self.tree_scroll_free = true;
    }

    /// Count presses on the same cell in quick succession: twice takes the
    /// word, three times the line, a fourth starts over.
    fn count_presses(&mut self, ev: &MouseEvent, extend: bool) -> u8 {
        let cell = (ev.column, ev.row);

        let presses = match self.last_click {
            Some((at, last, n)) if !extend && last == cell && at.elapsed() <= MULTI_CLICK => n % 3 + 1,

            _ => 1,
        };

        self.last_click = Some((Instant::now(), cell, presses));

        presses
    }

    fn on_reader_mouse(&mut self, ev: MouseEvent) {
        let Some((_, y, _, _)) = self.reader_area else {
            return;
        };

        let line = (ev.row - y) as usize;

        let column = ev.column.saturating_sub(self.reader_left) as usize;

        match ev.kind {
            MouseEventKind::ScrollUp => self.reader.scroll_by(-EDITOR_SCROLL_STEP),

            MouseEventKind::ScrollDown => self.reader.scroll_by(EDITOR_SCROLL_STEP),

            MouseEventKind::Down(MouseButton::Left) => {
                self.focus = Focus::Editor;

                self.clear_flash();

                let extend = ev.modifiers.contains(KeyModifiers::SHIFT);

                let presses = self.count_presses(&ev, extend);

                let Some(spot) = self.reader.spot(line, column) else {
                    return;
                };

                if extend {
                    return self.reader.sweep(spot);
                }

                // Like a file in the tree: the first click shows where a link
                // leads, in the status bar, and the second goes there.
                let link = self.reader.link_at(line, column);

                let again = link.is_some() && link == self.reader.pointed;

                if let Some(target) = self.reader.pointed_at().filter(|_| again).map(str::to_string) {
                    return self.follow_link(&target);
                }

                self.reader.pointed = link;

                match presses {
                    2 => self.reader.select_word(spot),

                    3 => self.reader.select_line(spot),

                    _ => self.reader.press(spot),
                }
            }

            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(spot) = self.reader.spot(line, column) {
                    self.reader.sweep(spot);
                }
            }

            _ => {}
        }
    }

    /// Go where a link in the document leads: a heading, another file, or the
    /// browser. The place left is remembered for Ctrl+O.
    fn follow_link(&mut self, target: &str) {
        self.reader.pointed = None;

        let Some(buf) = self.buffer.as_ref() else {
            return;
        };

        let line = self.reader.top_line().min(buf.last_line());

        let here = Jump { path: buf.path.clone(), at: buf.rope.line_to_char(line), read_only: buf.read_only };

        match destination(target, &buf.path, &self.tree.root) {
            Destination::Web(url) => match open_outside(&url) {
                Ok(()) => self.flash(format!("Opened {url}")),

                Err(e) => self.set_error(format!("Could not open the browser: {e}")),
            },

            Destination::Heading(slug) => {
                if self.reader.go_to_heading(&slug) {
                    self.jumps.push(here);
                } else {
                    self.set_error(format!("No heading called #{slug}"));
                }
            }

            Destination::File(path, part) => {
                if buf.modified {
                    return self.set_error("Save first (Ctrl+S): the link opens another file".to_string());
                }

                self.open_file(path.clone(), self.tree_visible);

                // Opening failed and said why.
                if self.open_path() != Some(path.as_path()) {
                    return;
                }

                self.jumps.push(here);

                let Some(part) = part else {
                    return;
                };

                // GitHub's `#L42` is a line of code; anything else a heading.
                let line = part.strip_prefix('l').and_then(|n| n.split('-').next()).and_then(|n| n.parse::<usize>().ok());

                match (line, self.buffer.as_mut()) {
                    (Some(line), Some(buf)) => {
                        buf.move_to_pos(line.saturating_sub(1), 0);

                        self.reader.open_at_line(buf.cursor_line, 0);
                    }

                    _ => self.reader.open_at_heading(&part),
                }
            }

            Destination::Nowhere(why) => self.set_error(why),
        }
    }

    /// The file on screen, text or not.
    pub fn open_path(&self) -> Option<&Path> {
        match (&self.buffer, &self.media) {
            (Some(buf), _) => Some(&buf.path),

            (None, Some(Media::Image(doc))) => Some(&doc.path),

            (None, Some(Media::Binary(doc))) => Some(&doc.path),

            (None, None) => None,
        }
    }

    fn on_editor_mouse(&mut self, ev: MouseEvent) {
        // A media view has no caret to place, so the wheel drives the inspector
        // and the other buttons do nothing.
        if self.buffer.is_none() && self.media.is_some() {
            match ev.kind {
                MouseEventKind::ScrollUp => self.scroll_media(-EDITOR_SCROLL_STEP as i64),

                MouseEventKind::ScrollDown => self.scroll_media(EDITOR_SCROLL_STEP as i64),

                _ => {}
            }

            return;
        }

        match ev.kind {
            MouseEventKind::ScrollUp => self.scroll_view(-EDITOR_SCROLL_STEP),

            MouseEventKind::ScrollDown => self.scroll_view(EDITOR_SCROLL_STEP),

            MouseEventKind::Down(MouseButton::Left) => {
                self.focus = Focus::Editor;

                // Shift+click extends the selection from the caret (or the
                // existing anchor) to the click; a plain click collapses it.
                let extend = ev.modifiers.contains(KeyModifiers::SHIFT);

                let presses = self.count_presses(&ev, extend);

                self.place_caret(ev.column, ev.row, extend);

                if let Some(buf) = self.buffer.as_mut() {
                    match presses {
                        2 => {
                            if let Some(range) = buf.word_range_at(buf.char_idx()) {
                                buf.select_range(range);
                            }
                        }

                        3 => {
                            let range = buf.line_range(buf.cursor_line);

                            buf.select_range(range);
                        }

                        _ => {}
                    }
                }
            }

            // Dragging with the button held sweeps a selection from the press.
            MouseEventKind::Drag(MouseButton::Left) => self.place_caret(ev.column, ev.row, true),

            _ => {}
        }
    }

    /// Map a screen cell to a buffer position and move the caret there; with
    /// `extend` the move sweeps a selection instead of collapsing it.
    fn place_caret(&mut self, col: u16, row: u16, extend: bool) {
        let Some((x, y, _, _)) = self.editor_area else {
            return;
        };

        let gutter = self.gutter_w;

        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        let line = buf.scroll_row + (row - y) as usize;

        // A click on the gutter lands on the first visible column of that line.
        let column = buf.scroll_col + col.saturating_sub(x + gutter) as usize;

        buf.sel(extend);

        buf.move_to_pos(line, column);

        self.scroll_free = false;
    }

    /// Scroll the media inspector. The renderer clamps against the real row
    /// count, which it alone knows, so `u64::MAX` is a valid "go to the end".
    fn scroll_media(&mut self, delta: i64) {
        self.media_scroll = if delta < 0 {
            self.media_scroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.media_scroll.saturating_add(delta as u64)
        };
    }

    fn scroll_view(&mut self, delta: isize) {
        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        buf.scroll_view(delta);

        self.scroll_free = true;
    }

    fn on_editor_key(&mut self, key: KeyEvent) {
        if self.choice_key(key) || self.completion_key(key) {
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        let alt = key.modifiers.contains(KeyModifiers::ALT);

        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // One navigation modifier per platform — Option on macOS, Ctrl on the
        // rest — so each combo maps to exactly one action (no Ctrl/Alt aliasing).
        let nav = if cfg!(target_os = "macos") { alt } else { ctrl };

        let Some(buf) = self.buffer.as_mut() else {
            match key.code {
                KeyCode::Tab if self.tree_visible => self.focus = Focus::Tree,

                // On the welcome screen, Enter opens the file browser (so does
                // Ctrl+B). Once it's open Enter does nothing here — it only acts
                // again after Ctrl+B closes it back to the welcome screen.
                // Enter opens the browser only from the welcome screen — not
                // while viewing an image / binary (also a no-buffer view).
                KeyCode::Enter if self.on_welcome() && !self.tree_visible => self.show_tree(),

                // A media view takes no typed text, so plain letters are free
                // to act as commands here.
                KeyCode::Char('i') | KeyCode::Char('I') if self.media.is_some() => {
                    self.media_info = !self.media_info;

                    self.media_scroll = 0;
                }

                KeyCode::Up => self.scroll_media(-1),

                KeyCode::Down => self.scroll_media(1),

                KeyCode::PageUp => self.scroll_media(-(self.media_rows as i64)),

                KeyCode::PageDown => self.scroll_media(self.media_rows as i64),

                KeyCode::Home => self.media_scroll = 0,

                KeyCode::End => self.media_scroll = u64::MAX,

                _ => {}
            }

            return;
        };

        // `Shift` turns any motion into a selection; without it the motion
        // collapses the selection. `nav` makes the step bigger (word / block).
        match key.code {
            KeyCode::Up => {
                buf.sel(shift);

                if nav { buf.move_para_up() } else { buf.move_up() }
            }

            KeyCode::Down => {
                buf.sel(shift);

                if nav { buf.move_para_down() } else { buf.move_down() }
            }

            KeyCode::Left => {
                buf.sel(shift);

                if nav { buf.move_word_left() } else { buf.move_left() }
            }

            KeyCode::Right => {
                buf.sel(shift);

                if nav { buf.move_word_right() } else { buf.move_right() }
            }

            KeyCode::Home => {
                buf.sel(shift);

                if ctrl { buf.move_doc_start() } else { buf.move_home() }
            }

            KeyCode::End => {
                buf.sel(shift);

                if ctrl { buf.move_doc_end() } else { buf.move_end() }
            }

            KeyCode::PageUp => {
                buf.sel(shift);

                buf.page(-(self.page_rows as isize));
            }

            KeyCode::PageDown => {
                buf.sel(shift);

                buf.page(self.page_rows as isize);
            }

            KeyCode::Enter => buf.insert_newline(),

            KeyCode::Backspace if nav => buf.delete_word_left(),

            KeyCode::Backspace => {
                if buf.is_lean() { abbrev::backspace(buf) } else { buf.backspace() }
            }

            KeyCode::Delete if nav => buf.delete_word_right(),

            KeyCode::Delete => buf.delete(),

            // Ctrl+K rather than a Delete variant: Delete is one keystroke on a
            // PC keyboard, too easy to hit for something this destructive, and
            // overloading it would leave no plain forward delete.
            KeyCode::Char('k') | KeyCode::Char('K') if ctrl => buf.delete_line(),

            // Undo / redo (Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z). macOS terminals do not
            // forward Cmd, so Ctrl is used on both platforms.
            KeyCode::Char('z') | KeyCode::Char('Z') if ctrl && shift => buf.redo(),

            KeyCode::Char('z') | KeyCode::Char('Z') if ctrl => buf.undo(),

            KeyCode::Char('y') if ctrl => buf.redo(),

            // macOS terminals with Option-as-Meta / "Natural Text Editing" send
            // ESC-b / ESC-f for Option+←/→ (and the upper-case form when Shift is
            // held). Map them to word motion so Option+arrow works there too.
            KeyCode::Char('b') if alt => {
                buf.sel(false);

                buf.move_word_left();
            }

            KeyCode::Char('B') if alt => {
                buf.sel(true);

                buf.move_word_left();
            }

            KeyCode::Char('f') if alt => {
                buf.sel(false);

                buf.move_word_right();
            }

            KeyCode::Char('F') if alt => {
                buf.sel(true);

                buf.move_word_right();
            }

            // meta-d (Option+Fn+Delete on macOS) deletes the word ahead.
            KeyCode::Char('d') if alt => buf.delete_word_right(),

            // Shift+Tab outdents the current line (Tab below indents).
            KeyCode::BackTab => buf.outdent(),

            // Finishes a Lean abbreviation being typed; otherwise always indents,
            // sidebar open or not, to match Shift+Tab and the documented
            // behaviour. Ctrl+B is the way to reach the sidebar; Tab going there
            // would swallow indentation for as long as it is up.
            KeyCode::Tab => {
                let completed = abbrev::complete(buf);

                if !completed {
                    buf.indent();
                }
            }

            KeyCode::Char(c) if !ctrl && !alt => {
                if buf.is_lean() {
                    abbrev::type_char(buf, c);

                    self.note_typed(c);
                } else {
                    buf.insert_char(c);
                }
            }

            _ => {}
        }
    }

    fn on_search_key(&mut self, key: KeyEvent) {
        let Some(search) = self.search.as_mut() else {
            return;
        };

        // A modified key is a command, not text. Without this Ctrl+S typed an
        // "s" into the query instead of saving, and every other Ctrl combo
        // likewise leaked its letter.
        let modified = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match key.code {
            KeyCode::Esc => {
                self.search = None;

                self.clear_flash();
            }

            KeyCode::Backspace if !modified => {
                search.query.pop();

                self.drop_current_match();
            }

            KeyCode::Enter => self.find_next(),

            KeyCode::Char(c) if !modified => {
                search.query.push(c);

                self.drop_current_match();
            }

            _ => {}
        }
    }

    /// The selection marks the current match, so editing the query drops it:
    /// otherwise text that no longer matches would keep the current-match
    /// highlight until the next Enter.
    fn drop_current_match(&mut self) {
        self.reader.clear_selection();

        if let Some(buf) = self.buffer.as_mut() {
            buf.clear_selection();
        }
    }

    /// Open the selected file (or expand/collapse a directory). `keep_tree`
    /// leaves the sidebar up, which is what a mouse click wants: browsing by
    /// clicking should not collapse the list you are clicking in.
    fn activate_tree_entry(&mut self, keep_tree: bool) {
        let Some(node) = self.tree.selected_node() else {
            return;
        };

        if node.is_dir {
            if node.expanded {
                self.tree.collapse();
            } else {
                self.tree.expand();
            }

            return;
        }

        let path = node.path.clone();

        let dirty = self.buffer.as_ref().map(|b| b.modified).unwrap_or(false);

        // Switching files must never silently lose edits: warn once, then let a
        // second Enter on the same file discard them (or Ctrl+S to keep them).
        if dirty && self.pending_open.as_deref() != Some(path.as_path()) {
            self.pending_open = Some(path);

            self.set_error("Unsaved changes — Ctrl+S to save, or Enter again to discard & open".to_string());

            return;
        }

        self.open_file(path, keep_tree);
    }

    fn open_file(&mut self, path: PathBuf, keep_tree: bool) {
        // Opening a file again is the way to retry Lean after fixing whatever
        // stopped it.
        self.lean_failed = None;

        // Lists offered for the old file point into its text.
        self.choice = None;

        self.completion = None;

        let loaded = match media::classify(&path) {
            Ok(Loaded::Text) => {
                let syntax = self.highlighter.syntax_name_for_path(&path);

                match Buffer::open(path, syntax) {
                    Ok(buf) => Some((Some(buf), None)),

                    Err(e) => {
                        self.set_error(format!("Error: {e}"));

                        None
                    }
                }
            }

            Ok(Loaded::Media(m)) => Some((None, Some(m))),

            Err(e) => {
                self.set_error(format!("Error: {e}"));

                None
            }
        };

        let Some((mut buffer, media)) = loaded else {
            return;
        };

        if let Some(buf) = buffer.as_mut() {
            mark_dependency(buf);
        }

        self.buffer = buffer;

        self.media = media;

        self.media_epoch = self.media_epoch.wrapping_add(1);

        // A new file starts at the top, showing the picture rather than the
        // metadata it was last left on.
        self.media_scroll = 0;

        self.media_info = false;

        self.reader = Reader::default();

        self.writing = false;

        self.pictures.forget();

        self.focus = Focus::Editor;

        // Close the file list so the view goes full-screen; Ctrl+B brings it
        // back to pick another file. A mouse click keeps it up instead.
        if !keep_tree {
            self.tree_visible = false;
        }

        self.pending_open = None;

        self.clear_flash();
    }

    /// Where the run loop should paint the open image (only when one is shown);
    /// `None` for text, binaries, or while the tree covers the view.
    pub fn image_placement(&self) -> Option<(u64, (u16, u16, u16, u16))> {
        let Some(Media::Image(doc)) = &self.media else {
            return None;
        };

        let (x, y, w, h) = self.image_cells?;

        let (cols, rows) = doc.fitted_cells(w, h);

        // Centre it in the pane rather than pinning it to the top-left corner.
        let cx = x + w.saturating_sub(cols) / 2;

        let cy = y + h.saturating_sub(rows) / 2;

        // The epoch rides along so the run loop notices a switch between images
        // that land on the same cell box, including re-opening the same path
        // after the file changed on disk.
        Some((self.media_epoch, (cx, cy, cols, rows)))
    }

    /// kitty escape to paint the open image into a `cols`×`rows` cell box.
    pub fn kitty_image_sequence(&self, cols: u16, rows: u16) -> Vec<u8> {
        match &self.media {
            Some(Media::Image(doc)) => doc.kitty_sequence(cols, rows),

            _ => Vec::new(),
        }
    }

    fn save(&mut self) {
        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        // Guard against clobbering an external change with a single keystroke.
        if buf.disk_changed && !self.overwrite_confirm {
            self.overwrite_confirm = true;

            self.set_error(
                "⚠ Changed on disk — Ctrl+S again to overwrite, or Ctrl+R to reload".to_string(),
            );

            return;
        }

        match buf.save() {
            Ok(()) => {
                let name = buf.file_name();

                self.overwrite_confirm = false;

                self.pending_open = None;

                self.flash(format!("✓ Saved {name}"));
            }

            Err(e) => self.set_error(format!("Error: {e}")),
        }
    }

    fn reload(&mut self) {
        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        match buf.reload_from_disk() {
            Ok(()) => self.flash("↻ Reloaded from disk".to_string()),

            Err(e) => self.set_error(format!("Error: {e}")),
        }
    }

    /// Check the open file against disk (called on idle ticks). Clean buffers
    /// auto-reload; the conflict warning is derived from `buf.disk_changed`.
    fn poll_disk(&mut self) {
        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        if buf.poll_disk() == DiskEvent::Reloaded {
            self.flash("↻ Reloaded from disk".to_string());
        }
    }

    /// How long the run loop should wait before waking itself: the sooner of a
    /// fading flash and the disk-poll interval (only while a file is open).
    pub fn wake_after(&self) -> Option<Duration> {
        let mut wake: Option<Duration> = None;

        if let Some(until) = self.status_until {
            wake = Some(until.saturating_duration_since(Instant::now()));
        }

        // Poll once a second while a file is open (watch it on disk) or while the
        // tree is up (watch the folder for new / removed files).
        if self.buffer.is_some() || self.tree_visible {
            let poll = Duration::from_millis(1000);

            wake = Some(wake.map_or(poll, |w| w.min(poll)));
        }

        if self.intro.is_some() && self.on_welcome() {
            let frame = Duration::from_millis(33);

            wake = Some(wake.map_or(frame, |w| w.min(frame)));
        }

        // Quickly while Lean is working, so its results show as they come; an
        // idle server costs nothing.
        if self.lean.as_ref().is_some_and(|s| s.busy()) {
            let poll = Duration::from_millis(50);

            wake = Some(wake.map_or(poll, |w| w.min(poll)));
        }

        wake
    }

    /// Keep Lean's server in step with the open file: start it for a Lean file,
    /// hand it the edits, take in what it reports, and stop it once no Lean
    /// file is open. Runs once per turn of the main loop, never from `new`, so
    /// building an `App` (as every test does) starts no process.
    pub fn service_lean(&mut self) {
        // The server is told of files by address, which is worked out here for
        // Unix paths only.
        let lean_file = self.buffer.as_ref().filter(|b| b.is_lean() && cfg!(unix));

        let Some(path) = lean_file.map(|b| b.path.clone()) else {
            self.stop_lean();

            return;
        };

        let attached = self.lean.as_ref().and_then(|s| s.path()) == Some(path.as_path());

        let read_only = self.buffer.as_ref().is_some_and(|b| b.read_only);

        // A library file being read is never handed to Lean: the server keeps
        // the project's own file, and comes back to it with Ctrl+O.
        if !attached && !read_only && self.lean_failed.as_ref() != Some(&path) {
            self.attach_lean(&path);
        }

        let Some(session) = self.lean.as_mut() else {
            return;
        };

        let here = session.path() == Some(path.as_path());

        if let Some(buf) = self.buffer.as_ref().filter(|_| here) {
            // A half-typed `\forall` is not worth checking: the server would
            // flash an error for every letter of it.
            if buf.abbrev.is_none() {
                session.sync(&buf.rope);

                session.ask_goals(buf.char_idx());

                if std::mem::take(&mut self.completion_wanted) {
                    session.ask_completions(buf.char_idx());
                }
            }

            if self.infoview_caret != Some(buf.char_idx()) {
                self.infoview_caret = Some(buf.char_idx());

                self.infoview_scroll = 0;
            }
        }

        if session.pump().is_err() {
            let why = session.last_log().unwrap_or_else(|| "no reason given".to_string());

            self.lean = None;

            self.lean_failed = Some(path);

            self.completion = None;

            self.set_error(format!("Lean stopped: {why}"));

            return;
        }

        if self.actions_wanted {
            if let Some(actions) = session.take_offered_actions() {
                self.actions_wanted = false;

                self.offer_actions(actions);
            }
        }

        if self.definition_wanted {
            if let Some(found) = self.lean.as_mut().and_then(|s| s.take_found_definition()) {
                self.definition_wanted = false;

                self.follow_definition(found);
            }
        }

        self.refresh_completion();
    }

    /// Lean's session, when it is checking the file on screen. What it says about
    /// another file, such as the project file left to read a library one, must
    /// not be drawn over this one.
    pub fn lean_here(&self) -> Option<&lean::Session> {
        let buf = self.buffer.as_ref()?;

        self.lean.as_ref().filter(|s| s.path() == Some(buf.path.as_path()))
    }

    fn lean_here_mut(&mut self) -> Option<(&mut lean::Session, &Buffer)> {
        let buf = self.buffer.as_ref()?;

        let session = self.lean.as_mut().filter(|s| s.path() == Some(buf.path.as_path()))?;

        Some((session, buf))
    }

    /// Point the server at `path`, starting one in its project if the running
    /// one belongs to another.
    fn attach_lean(&mut self, path: &std::path::Path) {
        let root = lean::root_of(path);

        if self.lean.as_ref().is_some_and(|s| s.root() != root) {
            self.stop_lean();
        }

        if self.lean.is_none() {
            match lean::Session::start(path) {
                Ok(session) => {
                    self.lean = Some(session);

                    self.lean_missing = false;
                }

                Err(why) => {
                    self.lean_failed = Some(path.to_path_buf());

                    self.lean_missing = matches!(why, lean::Unavailable::NotInstalled);

                    self.set_error(match why {
                        lean::Unavailable::NotInstalled => format!("Lean is not installed: {INSTALL_LEAN}"),

                        lean::Unavailable::Spawn(e) => format!("Lean could not start: {e}"),
                    });

                    return;
                }
            }
        }

        if let (Some(session), Some(buf)) = (self.lean.as_mut(), self.buffer.as_ref()) {
            session.open(path, &buf.rope);
        }
    }

    /// The keys the completion list takes while it is on screen: arrows choose,
    /// Tab or Enter take the choice. Returns whether the key was taken.
    fn completion_key(&mut self, key: KeyEvent) -> bool {
        let plain = key.modifiers.is_empty();

        let Some(popup) = self.completion.as_mut().filter(|p| p.shown) else {
            return false;
        };

        match key.code {
            KeyCode::Up if plain => popup.step(-1),

            KeyCode::Down if plain => popup.step(1),

            KeyCode::Tab | KeyCode::Enter if plain => self.accept_completion(),

            _ => return false,
        }

        true
    }

    /// After a char is typed into a Lean file: open the list after a `.` that
    /// follows a name, or once a new name is two letters long; close it when
    /// the word ends. Waiting for the second letter spares the server a
    /// question for every `h`, `n` and `x` of a proof. It goes by the text
    /// before the caret, not by `ch`: typing the last letter of `\forall`
    /// leaves `∀` there, not the letter.
    fn note_typed(&mut self, ch: char) {
        let Some(buf) = self.buffer.as_ref() else {
            return;
        };

        // An abbreviation being typed is not a name.
        if buf.abbrev.is_some() {
            return self.close_completion();
        }

        let at = buf.char_idx();

        let before = at.checked_sub(1).map(|i| buf.rope.char(i));

        if ch == '.' && before == Some('.') {
            let after_name = at
                .checked_sub(2)
                .map(|i| buf.rope.char(i))
                .is_some_and(|c| complete::is_name_char(c) || matches!(c, ')' | ']' | '⟩'));

            if after_name {
                self.completion = Some(Popup::new(at, true));

                self.completion_wanted = true;
            } else {
                self.close_completion();
            }

            return;
        }

        if !before.is_some_and(complete::is_name_char) {
            return self.close_completion();
        }

        let start = complete::word_start(&buf.rope, at);

        // A number is not a name.
        if buf.rope.char(start).is_numeric() {
            return self.close_completion();
        }

        if self.completion.as_ref().is_some_and(|p| p.start == start) {
            return;
        }

        if at - start >= complete::AUTO_AFTER {
            self.completion = Some(Popup::new(start, false));

            self.completion_wanted = true;
        } else {
            self.close_completion();
        }
    }

    fn open_completion(&mut self) {
        let Some(buf) = self.buffer.as_ref().filter(|b| b.is_lean() && b.abbrev.is_none() && !b.read_only) else {
            return;
        };

        let start = complete::word_start(&buf.rope, buf.char_idx());

        self.completion = Some(Popup::new(start, true));

        self.completion_wanted = true;
    }

    fn close_completion(&mut self) {
        self.completion = None;

        self.completion_wanted = false;

        if let Some(session) = self.lean.as_mut() {
            session.drop_completions();
        }
    }

    /// Put the selected name in place of the word typed so far.
    fn accept_completion(&mut self) {
        let chosen = self.completion.as_ref().and_then(|popup| {
            let index = *popup.matches.get(popup.selected)?;

            let (_, items) = self.lean.as_ref()?.completions()?;

            Some((popup.start, items.get(index)?.label.clone()))
        });

        if let (Some((start, label)), Some(buf)) = (chosen, self.buffer.as_mut()) {
            let end = buf.char_idx().max(start);

            buf.replace_chars(start..end, &label, start + label.chars().count());
        }

        self.close_completion();
    }

    /// Bring the completion list up to date with the caret and what has been
    /// offered: narrow it to the word typed, close it once the caret leaves
    /// the word or nothing fits, and ask for the selected name's type.
    fn refresh_completion(&mut self) {
        let (Some(popup), Some(buf), Some(session)) = (self.completion.as_mut(), self.buffer.as_ref(), self.lean.as_mut())
        else {
            return;
        };

        let at = buf.char_idx();

        let line_start = buf.rope.line_to_char(buf.cursor_line);

        let in_word = (line_start..=at).contains(&popup.start)
            && (popup.start..at).all(|i| complete::is_name_char(buf.rope.char(i)));

        let typed = buf.rope.slice(popup.start.min(at)..at).to_string();

        let nothing_fits = match (in_word, session.completions()) {
            (true, Some((_, items))) => {
                popup.narrow(items, &typed);

                popup.matches.is_empty()
            }

            (true, None) => !session.completing() && !self.completion_wanted,

            (false, _) => true,
        };

        if nothing_fits {
            return self.close_completion();
        }

        popup.shown = popup.visible(typed.chars().count());

        if popup.shown {
            if let Some(&index) = popup.matches.get(popup.selected) {
                session.resolve(index);
            }
        }
    }

    /// Ctrl+T: ask Lean what it can apply on the caret's line, such as the
    /// proof `exact?` found. Its answer is acted on when it comes.
    fn ask_suggestion(&mut self) {
        let Some((session, buf)) = self.lean_here_mut() else {
            return;
        };

        let line = buf.cursor_line;

        let len = buf.rope.len_chars();

        let anything = session.diagnostics().iter().any(|d| buf.rope.char_to_line(d.start.min(len)) == line);

        if !anything {
            return self.set_error("Lean has nothing to apply on this line".to_string());
        }

        session.ask_actions(buf.char_idx());

        self.actions_wanted = true;
    }

    /// Act on what Lean offered: apply a single change, or let the user pick
    /// between several.
    fn offer_actions(&mut self, actions: Vec<lean::Action>) {
        let in_step = match (self.lean.as_ref(), self.buffer.as_ref()) {
            (Some(session), Some(buf)) => session.in_step(&buf.rope),

            _ => false,
        };

        // Its ranges point into the text it had; typing since moved them.
        if !in_step {
            return self.set_error("The text changed before Lean answered: press Ctrl+T again".to_string());
        }

        match actions.len() {
            0 => self.set_error("Lean has nothing to apply on this line".to_string()),

            1 => self.apply_action(&actions[0]),

            _ => self.choice = Some(Choice { actions, selected: 0 }),
        }
    }

    fn apply_action(&mut self, action: &lean::Action) {
        if let Some(buf) = self.buffer.as_mut() {
            buf.apply_edits(&action.edits);
        }

        self.flash(format!("Applied: {}", action.title));
    }

    /// The keys the list of suggestions takes: arrows choose, Enter or Tab
    /// applies. Returns whether the key was taken.
    fn choice_key(&mut self, key: KeyEvent) -> bool {
        let plain = key.modifiers.is_empty();

        let Some(choice) = self.choice.as_mut() else {
            return false;
        };

        let len = choice.actions.len();

        match key.code {
            KeyCode::Up if plain => choice.selected = (choice.selected + len - 1) % len,

            KeyCode::Down if plain => choice.selected = (choice.selected + 1) % len,

            KeyCode::Enter | KeyCode::Tab if plain => {
                if let Some(choice) = self.choice.take() {
                    self.apply_action(&choice.actions[choice.selected]);
                }
            }

            // Anything else leaves the list behind and does what it does.
            _ => {
                self.choice = None;

                return false;
            }
        }

        true
    }

    /// Whether `key` would edit a read-only buffer: typing, deleting, pasting,
    /// indenting, commenting, undoing.
    fn refuses_edit(&self, key: &KeyEvent) -> bool {
        let read_only = self.focus == Focus::Editor && self.buffer.as_ref().is_some_and(|b| b.read_only);

        if !read_only {
            return false;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        let alt = key.modifiers.contains(KeyModifiers::ALT);

        match key.code {
            KeyCode::Char(c) if ctrl => matches!(c, 'v' | 'x' | 'k' | 'K' | 'z' | 'Z' | 'y' | '/' | '7' | 't'),

            KeyCode::Char('d') if alt => true,

            KeyCode::Char(_) => !alt,

            KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete | KeyCode::Tab | KeyCode::BackTab => true,

            _ => false,
        }
    }

    /// Ctrl+D or F12: ask Lean where the name at the caret is defined. Its
    /// answer is followed when it comes.
    fn ask_definition(&mut self) {
        let Some((session, buf)) = self.lean_here_mut() else {
            if self.buffer.as_ref().is_some_and(|b| b.read_only) {
                self.set_error("Lean does not check library files here: Ctrl+O goes back".to_string());
            }

            return;
        };

        session.ask_definition(buf.char_idx());

        self.definition_wanted = true;
    }

    /// Go where Lean said the name is defined. A file outside the project, in
    /// Mathlib or Lean itself, opens read-only, so it cannot be changed by
    /// accident, and the place left is remembered for Ctrl+O.
    fn follow_definition(&mut self, found: Option<lean::Place>) {
        let Some(place) = found else {
            return self.set_error("Lean knows of no definition here".to_string());
        };

        let Some(buf) = self.buffer.as_ref() else {
            return;
        };

        let here = Jump { path: buf.path.clone(), at: buf.char_idx(), read_only: buf.read_only };

        let same_file = lean::inside(&place.path, &buf.path) && lean::inside(&buf.path, &place.path);

        if same_file {
            let at = lean::char_at(&buf.rope, &place);

            self.jumps.push(here);

            if let Some(buf) = self.buffer.as_mut() {
                buf.clear_selection();

                buf.move_to_char(at);
            }

            return;
        }

        // A single buffer: opening the definition would put the edits away.
        if buf.modified {
            return self.set_error("Save first (Ctrl+S): the definition is in another file".to_string());
        }

        let library = self.lean.as_ref().is_none_or(|s| lean::is_library(s.root(), &place.path));

        self.jumps.push(here);

        self.open_at(place.path.clone(), library, |text| lean::char_at(text, &place));
    }

    /// Ctrl+O: back to where the last definition or link was followed from.
    fn jump_back(&mut self) {
        let Some(back) = self.jumps.last() else {
            return self.set_error("Nowhere to go back to".to_string());
        };

        if let Some(buf) = self.buffer.as_mut().filter(|b| b.path == back.path) {
            buf.clear_selection();

            buf.move_to_char(back.at);

            self.reader.open_at_line(buf.cursor_line, 0);

            self.jumps.pop();

            return;
        }

        // A link may have led to a picture, which has nothing to lose.
        if self.buffer.as_ref().is_some_and(|b| b.modified) {
            return self.set_error("Save first (Ctrl+S): going back opens another file".to_string());
        }

        let Some(back) = self.jumps.pop() else {
            return;
        };

        self.open_at(back.path, back.read_only, |_| back.at);
    }

    /// Open `path` with the caret at the char index `at` works out from its
    /// text, read-only if asked. The tree stays as it is.
    fn open_at(&mut self, path: PathBuf, read_only: bool, at: impl FnOnce(&ropey::Rope) -> usize) {
        let keep_tree = self.tree_visible;

        self.open_file(path.clone(), keep_tree);

        let Some(buf) = self.buffer.as_mut().filter(|b| b.path == path) else {
            // Opening failed and said why; the jump that led here is void.
            return;
        };

        buf.read_only = read_only;

        let at = at(&buf.rope);

        buf.move_to_char(at);

        self.reader.open_at_line(buf.cursor_line, 0);
    }

    /// Show or hide the goals panel beside a Lean file.
    fn toggle_infoview(&mut self) {
        self.infoview = !self.infoview;
    }

    /// Stop Lean's server, if one is running. Quitting calls this so no server
    /// outlives the editor.
    pub fn stop_lean(&mut self) {
        if let Some(session) = self.lean.take() {
            session.stop();
        }
    }

    /// Idle housekeeping done when the loop wakes without a keypress.
    pub fn tick(&mut self) {
        if let Some(until) = self.status_until {
            if Instant::now() >= until {
                self.clear_flash();
            }
        }

        self.poll_disk();

        if self.intro_progress() >= 1.0 {
            self.intro = None;
        }

        // A refresh reorders rows as files appear or disappear, so a click armed
        // against the old list would now point at a different file.
        if self.tree_visible && self.tree.poll() {
            self.tree_click = None;
        }
    }

    /// Let the wordmark form on the welcome screen. Asked for by the main loop
    /// only, so that a test always sees it formed.
    pub fn start_intro(&mut self) {
        if self.on_welcome() && self.picker.is_none() {
            self.intro = Some(Instant::now());
        }
    }

    /// How far the wordmark has formed, from 0.0 to 1.0.
    pub fn intro_progress(&self) -> f32 {
        self.intro.map_or(1.0, |start| (start.elapsed().as_secs_f32() / INTRO.as_secs_f32()).min(1.0))
    }

    /// What is selected, on the formatted page or in the text.
    fn selected_text(&self) -> Option<String> {
        if self.reading_here() { self.reader.selected_text() } else { self.buffer.as_ref()?.selected_text() }
    }

    fn copy(&mut self) {
        let Some(text) = self.selected_text() else {
            self.set_error("Nothing selected".to_string());

            return;
        };

        self.set_clipboard(text);

        self.flash("Copied".to_string());
    }

    fn cut(&mut self) {
        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        let Some(text) = buf.selected_text() else {
            self.set_error("Nothing selected".to_string());

            return;
        };

        buf.delete_selection();

        self.set_clipboard(text);

        self.flash("Cut".to_string());
    }

    fn paste(&mut self) {
        let text = self.read_clipboard();

        if let Some(buf) = self.buffer.as_mut() {
            buf.insert_str(&text);
        }
    }

    fn select_all(&mut self) {
        if self.reading_here() {
            self.reader.select_all();
        } else if let Some(buf) = self.buffer.as_mut() {
            buf.select_all();
        }
    }

    fn comment_toggle(&mut self) {
        if let Some(buf) = self.buffer.as_mut() {
            buf.toggle_comment();
        }
    }

    fn set_clipboard(&mut self, text: String) {
        if let Some(cb) = self.clipboard.as_mut() {
            let _ = cb.set_text(text.clone());
        }

        self.clip_internal = text;
    }

    fn read_clipboard(&mut self) -> String {
        if let Some(cb) = self.clipboard.as_mut() {
            if let Ok(text) = cb.get_text() {
                return text;
            }
        }

        self.clip_internal.clone()
    }

    /// A green success message that disappears on its own after a moment.
    fn flash(&mut self, msg: String) {
        self.status = msg;

        self.status_ok = true;

        self.status_until = Some(Instant::now() + Duration::from_millis(1500));
    }

    /// A message that stays until the next action (e.g. an error).
    fn set_error(&mut self, msg: String) {
        self.status = msg;

        self.status_ok = false;

        self.status_until = None;
    }

    pub fn clear_flash(&mut self) {
        self.status.clear();

        self.status_ok = false;

        self.status_until = None;
    }

    /// Open the file browser and focus it, re-reading the folder so newly
    /// created / deleted files show up.
    fn show_tree(&mut self) {
        self.tree.refresh();

        self.tree_visible = true;

        self.focus = Focus::Tree;
    }

    /// Ctrl+B as a three-step cycle so one key both opens the file list and
    /// returns to it: hidden → show & focus → (from editor) focus it → hide.
    fn toggle_tree(&mut self) {
        if !self.tree_visible {
            self.show_tree();
        } else if self.focus != Focus::Tree {
            self.focus = Focus::Tree;
        } else {
            self.tree_visible = false;

            self.focus = Focus::Editor;
        }
    }

    fn open_search(&mut self) {
        if self.buffer.is_none() {
            return;
        }

        // Seed the query from the selection, the way an editor does. Only a
        // single-line selection: the query cannot contain a newline (Enter runs
        // the search), so a multi-line one could never match anything. The cap
        // keeps a stray Ctrl+A out of the status bar.
        let seed = self
            .selected_text()
            .filter(|t| !t.contains('\n') && t.chars().count() <= SEARCH_SEED_MAX)
            .unwrap_or_default();

        self.search = Some(Search { query: seed });
    }

    fn find_next(&mut self) {
        let Some(query) = self.search.as_ref().map(|s| s.query.clone()) else {
            return;
        };

        if query.is_empty() {
            return;
        }

        if self.reading_here() {
            return if self.reader.find_next(&query) {
                self.flash(format!("Found '{query}'"));
            } else {
                self.set_error(format!("Not found: '{query}'"));
            };
        }

        let Some(buf) = self.buffer.as_mut() else {
            return;
        };

        // Start at the caret, which sits at the end of the current match, so
        // the next hit is the next non-overlapping one. Searching from caret+1
        // instead would skip a match sitting exactly at the caret.
        let found = buffer::find_next(&buf.rope, &query, buf.char_idx());

        match found {
            Some(idx) => {
                // Select the hit: it shows up as the current match, and Ctrl+C
                // then copies exactly what was found.
                buf.clear_selection();

                buf.move_to_char(idx);

                buf.sel(true);

                buf.move_to_char(idx + query.chars().count());

                self.flash(format!("Found '{query}'"));
            }

            None => self.set_error(format!("Not found: '{query}'")),
        }
    }

    fn request_quit(&mut self) {
        let dirty = self.buffer.as_ref().map(|b| b.modified).unwrap_or(false);

        if dirty && !self.quit_confirm {
            self.quit_confirm = true;

            self.set_error("Unsaved changes — Ctrl+Q again to quit, or Ctrl+S to save".to_string());
        } else {
            self.should_quit = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn app_with(name: &str, text: &str) -> App {
        let path = std::env::temp_dir().join(format!("ocode_app_{name}.txt"));

        fs::write(&path, text).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        app
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }
    }

    fn shift_click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::SHIFT,
        }
    }

    /// Editor pane as the renderer would record it: full width, 3-digit gutter.
    fn with_editor_area(app: &mut App) {
        app.editor_area = Some((0, 0, 80, 10));

        app.gutter_w = 4;
    }

    #[test]
    fn links_lead_only_where_a_document_should() {
        let dir = std::env::temp_dir().join("ocode_destination");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(dir.join("docs/more")).unwrap();

        for file in ["docs/a.md", "docs/b c.md", "docs/more/README.md", "top.md"] {
            fs::write(dir.join(file), "x").unwrap();
        }

        let from = dir.join("docs/a.md");

        let to = |target: &str| destination(target, &from, &dir);

        let file = |path: &str, part: Option<&str>| Destination::File(dir.join("docs").join(path), part.map(str::to_string));

        assert_eq!(to("https://a.example/x?y#z"), Destination::Web("https://a.example/x?y#z".to_string()));

        assert_eq!(to("//a.example/x"), Destination::Web("https://a.example/x".to_string()));

        assert_eq!(to("#C%C3%A0i-%C4%91%E1%BA%B7t"), Destination::Heading("cài-đặt".to_string()));

        assert_eq!(to("b%20c.md#Part"), file("b c.md", Some("part")));

        assert_eq!(to("more"), file("more/README.md", None), "a folder shows its README");

        assert_eq!(to("/top.md"), Destination::File(dir.join("top.md"), None), "from the root of the project");

        for refused in ["javascript:alert(1)", "file:///etc/passwd", "ssh://host", "x-apple.systempreferences:", "missing.md", "", "?q"] {
            assert!(matches!(to(refused), Destination::Nowhere(_)), "{refused:?}: {:?}", to(refused));
        }

        for elsewhere in ["\\\\host\\share\\x.png", "%5C%5Chost%5Cshare%5Cx.png", "/%2Fhost/share/x.png", "/\\host\\share\\x.png", "\\\\?\\UNC\\host\\x"] {
            assert_eq!(to(elsewhere), Destination::Nowhere("ocode does not open files on other machines".to_string()), "{elsewhere}");
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mouse_click_places_the_caret() {
        let mut app = app_with("click", "fn main() {\n    let x = 1;\n    x\n}\n");

        with_editor_area(&mut app);

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4 + 8, 1));

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!((buf.cursor_line, buf.cursor_col), (1, 8));
    }

    #[test]
    fn mouse_click_clamps_past_the_line_end_and_in_the_gutter() {
        let mut app = app_with("clamp", "fn main() {\n    let x = 1;\n    x\n}\n");

        with_editor_area(&mut app);

        // Past the end of line 2 ("    x", 5 chars) but still inside the pane.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 60, 2));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 5, "clamped to line end");

        // Inside the gutter: lands on the first column, never underflows.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 1));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 0);
    }

    #[test]
    fn shift_click_extends_selection_from_the_caret() {
        let mut app = app_with("shiftclick", "hello world\nsecond line\n");

        with_editor_area(&mut app);

        // Plain click to drop the caret at line 0, column 2 (gutter is 4).
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4 + 2, 0));

        assert!(app.buffer.as_ref().unwrap().selection().is_none(), "a plain click has no selection");

        // Shift+click on line 1, column 5, selects from the caret to there.
        app.on_mouse(shift_click(4 + 5, 1));

        assert_eq!(
            app.buffer.as_ref().unwrap().selected_text().as_deref(),
            Some("llo world\nsecon")
        );
    }

    /// Repeated Shift+clicks pivot around the original anchor, not the previous
    /// click, the way a modern editor extends a selection.
    #[test]
    fn repeated_shift_click_keeps_the_original_anchor() {
        let mut app = app_with("shiftanchor", "hello world\nsecond line\n");

        with_editor_area(&mut app);

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4 + 2, 0)); // caret at (0,2)

        app.on_mouse(shift_click(4 + 8, 0)); // extend to (0,8)

        assert_eq!(app.buffer.as_ref().unwrap().selected_text().as_deref(), Some("llo wo"));

        app.on_mouse(shift_click(4 + 3, 1)); // extend again, still from (0,2)

        assert_eq!(
            app.buffer.as_ref().unwrap().selected_text().as_deref(),
            Some("llo world\nsec"),
            "the anchor stayed at the first caret, it did not jump to the last click"
        );
    }

    #[test]
    fn mouse_drag_selects_from_the_press() {
        let mut app = app_with("drag", "hello world\n");

        with_editor_area(&mut app);

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4, 0));

        app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 4 + 5, 0));

        assert_eq!(
            app.buffer.as_ref().unwrap().selected_text().as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn wheel_scrolls_the_view_without_moving_the_caret() {
        let text: String = (0..50).map(|i| format!("line {i}\n")).collect();

        let mut app = app_with("wheel", &text);

        with_editor_area(&mut app);

        app.on_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));

        {
            let buf = app.buffer.as_ref().unwrap();

            assert_eq!(buf.scroll_row, EDITOR_SCROLL_STEP as usize);

            assert_eq!(buf.cursor_line, 0, "the wheel must not drag the caret");
        }

        assert!(app.scroll_free);

        app.on_key(KeyEvent::from(KeyCode::Right));

        assert!(!app.scroll_free, "a keystroke hands the view back to the caret");
    }

    #[test]
    fn wheel_up_stops_at_the_top() {
        let mut app = app_with("wheel_top", "a\nb\nc\n");

        with_editor_area(&mut app);

        app.on_mouse(mouse(MouseEventKind::ScrollUp, 10, 1));

        assert_eq!(app.buffer.as_ref().unwrap().scroll_row, 0);
    }

    /// Esc arms the quit, then a click must disarm it: the reported bug was Esc
    /// (which pops the browser) then clicking a file then Esc quitting outright.
    #[test]
    fn a_click_disarms_a_pending_esc_quit() {
        let dir = std::env::temp_dir().join("ocode_esc_click");

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "hello\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter)); // welcome -> browser

        app.tree_area = Some((0, 0, 32, 10));

        // Arm the quit with one Esc.
        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(app.esc_confirm, "first Esc arms the quit");

        // Click a file in the sidebar (select, then open).
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(!app.esc_confirm, "a click must disarm the pending quit");

        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(!app.should_quit, "Esc after a click re-arms instead of quitting");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mouse_open_keeps_the_sidebar_but_the_keyboard_still_closes_it() {
        let dir = std::env::temp_dir().join("ocode_keep_sidebar");

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "hello\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.buffer.is_none(), "the first click only selects");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.buffer.is_some(), "the second click opened the file");

        assert!(app.tree_visible, "a mouse click keeps the sidebar up");

        // The keyboard path keeps the old behavior.
        app.focus = Focus::Tree;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        assert!(!app.tree_visible, "Enter still collapses the sidebar");

        let _ = fs::remove_dir_all(dir);
    }

    /// A stray click must never open a file: the first lands the selection, only
    /// a second click on that same row opens it.
    #[test]
    fn first_tree_click_selects_and_only_the_second_opens() {
        let dir = std::env::temp_dir().join("ocode_two_step_click");

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "aaa\n").unwrap();

        fs::write(dir.join("b.txt"), "bbb\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        // Row 0 starts selected, so this is the case that used to open at once.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.buffer.is_none(), "first click on the pre-selected row selects only");

        assert_eq!(app.tree.selected, 0);

        // Clicking a different row moves the selection instead of opening.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1));

        assert!(app.buffer.is_none(), "moving to another row must not open it");

        assert_eq!(app.tree.selected, 1);

        // Second click on that row opens it.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1));

        assert!(app.buffer.is_some(), "second click on the same row opens");

        let _ = fs::remove_dir_all(dir);
    }

    /// Esc peels the sidebar away when the user is in the code, and the ladder
    /// then rejoins the keyboard path: the next Esc offers the browser back, and
    /// only the one after that quits.
    #[test]
    fn esc_peels_the_sidebar_then_reoffers_it_before_quitting() {
        let dir = std::env::temp_dir().join("ocode_esc_peel");

        let _ = fs::remove_dir_all(&dir);

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "hello\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        // Open it with the mouse: sidebar stays up, focus lands in the code.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.tree_visible && app.focus == Focus::Editor);

        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(!app.tree_visible, "Esc hides the sidebar");

        assert!(!app.should_quit, "and does not quit yet");

        assert!(!app.esc_confirm, "peeling must not leave the quit armed");

        // Back on the keyboard ladder: this Esc offers the browser again.
        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(app.tree_visible, "the next Esc brings the browser back");

        assert_eq!(app.focus, Focus::Tree, "and focuses it");

        assert!(!app.should_quit, "still not quitting");

        // Only now does Esc quit.
        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(app.should_quit, "the third Esc quits");

        let _ = fs::remove_dir_all(dir);
    }

    /// Keyboard-only path is untouched: with focus in the tree, Esc still just
    /// arms the quit and leaves the sidebar alone.
    #[test]
    fn esc_with_focus_in_the_tree_keeps_the_old_behavior() {
        let dir = std::env::temp_dir().join("ocode_esc_tree_focus");

        let _ = fs::remove_dir_all(&dir);

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "hello\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter)); // browser, focus = Tree

        app.on_key(KeyEvent::from(KeyCode::Enter)); // open the file (hides tree)

        assert!(!app.tree_visible, "the keyboard still collapses the sidebar");

        // Esc with a file open and no sidebar: unchanged, it pops the browser.
        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(app.tree_visible && app.focus == Focus::Tree, "Esc opens the browser");

        assert!(app.esc_confirm);

        // Focus is in the tree, so the next Esc quits exactly as before.
        app.on_key(KeyEvent::from(KeyCode::Esc));

        assert!(app.should_quit);

        let _ = fs::remove_dir_all(dir);
    }

    /// Tab used to jump to the sidebar whenever it was open, so a mouse-opened
    /// file (which keeps the sidebar up) could not be indented at all, while
    /// Shift+Tab still outdented.
    #[test]
    fn tab_indents_even_with_the_sidebar_open() {
        let dir = std::env::temp_dir().join("ocode_tab_sidebar");

        let _ = fs::remove_dir_all(&dir);

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "code\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        // Two clicks to open: the sidebar stays up, focus lands in the code.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.tree_visible && app.focus == Focus::Editor);

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "    code\n",
            "Tab indents instead of jumping to the sidebar"
        );

        assert_eq!(app.focus, Focus::Editor, "focus stays in the code");

        let _ = fs::remove_dir_all(dir);
    }

    /// Tab / Shift+Tab over a selection must move every line it covers, keep
    /// the selection on the same text so it can be repeated, and undo as one.
    #[test]
    fn tab_indents_every_selected_line() {
        let mut app = app_with("multiindent", "one\ntwo\nthree\n");

        // Select from the start of line 0 down into line 2.
        app.on_key(shift(KeyCode::Down));

        app.on_key(shift(KeyCode::Down));

        app.on_key(shift(KeyCode::Right));

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "    one\n    two\n    three\n",
            "every covered line moved"
        );

        assert!(
            app.buffer.as_ref().unwrap().selection().is_some(),
            "selection survives so Tab can be pressed again"
        );

        // Repeatable.
        app.on_key(plain(KeyCode::Tab));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "        one\n        two\n        three\n"
        );

        // Shift+Tab walks it back.
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "    one\n    two\n    three\n"
        );

        // Each press is a single undo step.
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "        one\n        two\n        three\n"
        );
    }

    /// A selection ending at column 0 must not drag the next line in.
    #[test]
    fn selection_ending_at_a_line_start_does_not_indent_that_line() {
        let mut app = app_with("indentedge", "one\ntwo\nthree\n");

        // Select exactly line 0, ending at the start of line 1.
        app.on_key(shift(KeyCode::Down));

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "    one\ntwo\nthree\n",
            "only the line actually covered moved"
        );
    }

    #[test]
    fn outdent_on_unindented_selection_does_nothing() {
        let mut app = app_with("outdentnoop", "one\ntwo\n");

        app.on_key(shift(KeyCode::Down));

        app.on_key(shift(KeyCode::Right));

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "one\ntwo\n");

        assert!(!app.buffer.as_ref().unwrap().modified, "no edit, so nothing to save");
    }

    /// Ctrl+/ arrives as Ctrl+7 on a legacy terminal and as Ctrl+/ under the
    /// kitty protocol; both must toggle the comment.
    #[test]
    fn ctrl_f_seeds_the_query_from_the_selection() {
        let mut app = app_with("findseed", "alpha beta\ngamma\n");

        // Select "alpha".
        for _ in 0..5 {
            app.on_key(shift(KeyCode::Right));
        }

        app.on_key(ctrl(KeyCode::Char('f')));

        assert_eq!(app.search.as_ref().map(|s| s.query.as_str()), Some("alpha"));
    }

    /// The query can never contain a newline (Enter runs the search), so a
    /// multi-line selection could not match anything and must not seed it.
    #[test]
    fn ctrl_f_ignores_a_multi_line_selection() {
        let mut app = app_with("findmulti", "alpha\nbeta\n");

        app.on_key(shift(KeyCode::Down));

        app.on_key(shift(KeyCode::Right));

        assert!(app.buffer.as_ref().unwrap().selected_text().unwrap().contains('\n'));

        app.on_key(ctrl(KeyCode::Char('f')));

        assert_eq!(app.search.as_ref().map(|s| s.query.as_str()), Some(""));
    }

    /// Select-all on a large file must not push the whole buffer into the
    /// status bar.
    #[test]
    fn ctrl_f_ignores_an_oversized_selection() {
        let long: String = "x".repeat(SEARCH_SEED_MAX + 1);

        let mut app = app_with("findlong", &format!("{long}\n"));

        app.on_key(ctrl(KeyCode::Char('a')));

        app.on_key(ctrl(KeyCode::Char('f')));

        assert_eq!(app.search.as_ref().map(|s| s.query.as_str()), Some(""));
    }

    #[test]
    fn enter_selects_the_match_and_advances_through_hits() {
        let mut app = app_with("findnav", "foo bar\nbaz foo\nfoo end\n");

        app.on_key(ctrl(KeyCode::Char('f')));

        for c in "foo".chars() {
            app.on_key(plain(KeyCode::Char(c)));
        }

        // First Enter takes the match at the caret (line 0, col 0).
        app.on_key(plain(KeyCode::Enter));

        {
            let buf = app.buffer.as_ref().unwrap();

            assert_eq!(buf.selected_text().as_deref(), Some("foo"), "the hit is selected");

            assert_eq!((buf.cursor_line, buf.cursor_col), (0, 3), "caret sits after the hit");
        }

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_line, 1, "second hit is on line 1");

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_line, 2, "third hit is on line 2");

        // Past the last hit it wraps back to the first.
        app.on_key(plain(KeyCode::Enter));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_line, 0, "wraps to the top");
    }

    /// Overlapping text must advance rather than re-select the same hit, which
    /// would make Enter appear stuck.
    #[test]
    fn enter_advances_through_overlapping_text() {
        let mut app = app_with("findoverlap", "aaaa\n");

        app.on_key(ctrl(KeyCode::Char('f')));

        app.on_key(plain(KeyCode::Char('a')));

        app.on_key(plain(KeyCode::Char('a')));

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 2);

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 4, "moved on, not stuck");
    }

    /// While the find bar is open a modified key is a command, not text. This
    /// used to type the letter into the query, so Ctrl+S wrote "s" instead of
    /// saving.
    #[test]
    fn modified_keys_do_not_leak_into_the_query() {
        let mut app = app_with("findmod", "hello\n");

        app.on_key(ctrl(KeyCode::Char('f')));

        app.on_key(ctrl(KeyCode::Char('s')));

        app.on_key(ctrl(KeyCode::Char('c')));

        app.on_key(nav(KeyCode::Char('d')));

        assert_eq!(
            app.search.as_ref().map(|s| s.query.as_str()),
            Some(""),
            "no modified key reached the query"
        );
    }

    #[test]
    fn editing_the_query_drops_the_current_match() {
        let mut app = app_with("findedit", "foo bar\n");

        app.on_key(ctrl(KeyCode::Char('f')));

        for c in "foo".chars() {
            app.on_key(plain(KeyCode::Char(c)));
        }

        app.on_key(plain(KeyCode::Enter));

        assert!(app.buffer.as_ref().unwrap().selection().is_some());

        // Editing the query means the old hit is no longer the current match.
        app.on_key(plain(KeyCode::Backspace));

        assert!(
            app.buffer.as_ref().unwrap().selection().is_none(),
            "the stale current-match highlight is cleared"
        );
    }

    #[test]
    fn enter_on_an_empty_query_does_nothing() {
        let mut app = app_with("findempty", "hello\n");

        app.on_key(ctrl(KeyCode::Char('f')));

        app.on_key(plain(KeyCode::Enter));

        let buf = app.buffer.as_ref().unwrap();

        assert!(buf.selection().is_none());

        assert_eq!(buf.cursor_col, 0);

        assert!(app.status.is_empty(), "no 'not found' noise for an empty query");
    }

    #[test]
    fn ctrl_slash_toggles_line_comment() {
        let path = std::env::temp_dir().join("ocode_toggle_comment.rs");

        fs::write(&path, "let x = 1;\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::new(KeyCode::Char('7'), KeyModifiers::CONTROL));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "// let x = 1;\n",
            "Ctrl+7 (legacy Ctrl+/) comments"
        );

        app.on_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::CONTROL));

        assert_eq!(
            app.buffer.as_ref().unwrap().rope.to_string(),
            "let x = 1;\n",
            "Ctrl+/ (kitty protocol) uncomments"
        );

        let _ = fs::remove_file(path);
    }

    #[test]
    fn ctrl_k_deletes_the_whole_line() {
        let mut app = app_with("killline", "one\ntwo\nthree\n");

        // Caret on line 1 ("two"), somewhere in the middle.
        app.on_key(KeyEvent::from(KeyCode::Down));

        app.on_key(KeyEvent::from(KeyCode::Right));

        app.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));

        {
            let buf = app.buffer.as_ref().unwrap();

            assert_eq!(buf.rope.to_string(), "one\nthree\n", "the line is gone entirely");

            assert_eq!(
                (buf.cursor_line, buf.cursor_col),
                (1, 0),
                "caret lands on the line that moved up"
            );
        }

        // Undone as a single step.
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "one\ntwo\nthree\n");
    }

    /// The last line has no trailing break, so the one before it has to go or a
    /// blank line would be left behind.
    #[test]
    fn ctrl_k_on_the_last_line_leaves_no_blank() {
        let mut app = app_with("killlast", "one\ntwo");

        app.on_key(KeyEvent::from(KeyCode::Down));

        app.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!(buf.rope.to_string(), "one");

        assert_eq!(buf.last_line(), 0, "no empty line left over");
    }

    #[test]
    fn ctrl_k_on_the_only_line_empties_it() {
        let mut app = app_with("killonly", "solo");

        app.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "");
    }

    #[test]
    fn a_folder_expands_on_a_single_click() {
        let dir = std::env::temp_dir().join("ocode_folder_click");

        let _ = fs::remove_dir_all(&dir);

        let _ = fs::create_dir_all(dir.join("sub"));

        fs::write(dir.join("sub").join("inner.txt"), "x").unwrap();

        fs::write(dir.join("a.txt"), "a").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        let row = app.tree.nodes.iter().position(|n| n.is_dir).expect("a directory row");

        assert!(!app.tree.nodes[row].expanded, "starts collapsed");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, row as u16));

        assert!(app.tree.nodes[row].expanded, "one click expands a folder");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, row as u16));

        assert!(!app.tree.nodes[row].expanded, "clicking it again collapses");

        let _ = fs::remove_dir_all(dir);
    }

    /// Expanding a folder inserts rows, so a file click armed against the old
    /// layout must not survive to open whatever now sits on that row.
    #[test]
    fn expanding_a_folder_drops_a_half_finished_file_click() {
        let dir = std::env::temp_dir().join("ocode_click_shift");

        let _ = fs::remove_dir_all(&dir);

        let _ = fs::create_dir_all(dir.join("sub"));

        fs::write(dir.join("sub").join("inner.txt"), "x").unwrap();

        fs::write(dir.join("a.txt"), "a").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        let file_row = app.tree.nodes.iter().position(|n| !n.is_dir).expect("a file row");

        let dir_row = app.tree.nodes.iter().position(|n| n.is_dir).expect("a directory row");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, file_row as u16));

        assert_eq!(app.tree_click, Some(file_row), "file click armed");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, dir_row as u16));

        assert_eq!(app.tree_click, None, "expanding retires the armed click");

        assert!(app.buffer.is_none(), "and nothing was opened");

        let _ = fs::remove_dir_all(dir);
    }

    /// Keyboard use must re-arm the two-step, otherwise a single later click
    /// could open a row the keyboard had moved away from.
    #[test]
    fn a_keystroke_cancels_a_half_finished_click() {
        let dir = std::env::temp_dir().join("ocode_click_rearm");

        let _ = fs::create_dir_all(&dir);

        fs::write(dir.join("a.txt"), "aaa\n").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert_eq!(app.tree_click, Some(0), "click armed the row");

        app.on_key(KeyEvent::from(KeyCode::Down));

        assert_eq!(app.tree_click, None, "a keystroke disarms it");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));

        assert!(app.buffer.is_none(), "the click must select again, not open");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tree_wheel_scrolls_the_list_without_moving_the_selection() {
        let dir = std::env::temp_dir().join("ocode_tree_wheel");

        let _ = fs::create_dir_all(&dir);

        for i in 0..30 {
            fs::write(dir.join(format!("f{i:02}.txt")), "x").unwrap();
        }

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(KeyEvent::from(KeyCode::Enter));

        app.tree_area = Some((0, 0, 32, 10));

        let selected = app.tree.selected;

        app.on_mouse(mouse(MouseEventKind::ScrollDown, 2, 5));

        assert_eq!(app.tree.scroll, TREE_SCROLL_STEP as usize, "one row per event");

        assert_eq!(app.tree.selected, selected, "the wheel must not move the selection");

        assert!(app.tree_scroll_free);

        // Scrolling up stops at the top rather than underflowing.
        for _ in 0..10 {
            app.on_mouse(mouse(MouseEventKind::ScrollUp, 2, 5));
        }

        assert_eq!(app.tree.scroll, 0);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mouse_outside_the_panes_is_ignored() {
        let mut app = app_with("outside", "abc\n");

        app.editor_area = Some((0, 0, 10, 3));

        app.gutter_w = 4;

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 50));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 0);
    }

    fn plain(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    /// The platform navigation modifier the editor actually listens to.
    fn nav(code: KeyCode) -> KeyEvent {
        let m = if cfg!(target_os = "macos") {
            KeyModifiers::ALT
        } else {
            KeyModifiers::CONTROL
        };

        KeyEvent::new(code, m)
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    #[test]
    fn meta_b_f_jump_by_word() {
        // What macOS terminals send for Option+←/→ (Option-as-Meta).
        let mut app = app_with("metaword", "foo bar");

        app.on_key(alt(KeyCode::Char('f')));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 3);

        app.on_key(alt(KeyCode::Char('f')));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 7);

        app.on_key(alt(KeyCode::Char('b')));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 4);

        assert!(!app.buffer.as_ref().unwrap().modified, "meta motion must not type letters");
    }

    #[test]
    fn delete_word_forward_keys() {
        // meta-d (Option+Fn+Delete) and nav+Delete both delete the word ahead.
        let mut app = app_with("delfwd1", "foo bar");

        app.on_key(alt(KeyCode::Char('d')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), " bar");

        let mut app2 = app_with("delfwd2", "foo bar");

        app2.on_key(nav(KeyCode::Delete));

        assert_eq!(app2.buffer.as_ref().unwrap().rope.to_string(), " bar");
    }

    #[test]
    fn typing_inserts_and_marks_modified() {
        let mut app = app_with("type", "ab cd");

        app.on_key(plain(KeyCode::Char('X')));

        let buf = app.buffer.as_ref().unwrap();

        assert!(buf.modified);

        assert_eq!(buf.rope.to_string(), "Xab cd");
    }

    #[test]
    fn ctrl_letter_command_does_not_type_text() {
        let mut app = app_with("ctrlletter", "ab");

        // An unbound Ctrl+letter must never insert that letter.
        app.on_key(ctrl(KeyCode::Char('g')));

        let buf = app.buffer.as_ref().unwrap();

        assert!(!buf.modified);

        assert_eq!(buf.rope.to_string(), "ab");
    }

    #[test]
    fn home_end_are_line_motions() {
        let mut app = app_with("linemo", "hello world");

        app.on_key(plain(KeyCode::End));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 11);

        app.on_key(plain(KeyCode::Home));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 0);
    }

    #[test]
    fn ctrl_a_selects_all() {
        let mut app = app_with("selectall", "line one\nline two\n");

        app.on_key(ctrl(KeyCode::Char('a')));

        assert_eq!(
            app.buffer.as_ref().unwrap().selected_text().as_deref(),
            Some("line one\nline two\n")
        );
    }

    #[test]
    fn nav_up_reaches_doc_top_without_fn() {
        let mut app = app_with("doctop", "one\ntwo\nthree");

        app.buffer.as_mut().unwrap().cursor_line = 2;

        app.on_key(nav(KeyCode::Up)); // block jump with no blank line lands at top

        assert_eq!(app.buffer.as_ref().unwrap().cursor_line, 0);
    }

    #[test]
    fn nav_right_jumps_by_word() {
        let mut app = app_with("navword", "foo bar");

        app.on_key(nav(KeyCode::Right));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 3);
    }

    #[test]
    fn nav_up_down_jumps_blocks() {
        let mut app = app_with("blocks", "a\nb\n\nc\n");

        app.on_key(nav(KeyCode::Down));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_line, 2);
    }

    #[test]
    fn ctrl_q_guards_quit_when_modified() {
        let mut app = app_with("guard", "data");

        app.on_key(plain(KeyCode::Char('!')));

        app.on_key(ctrl(KeyCode::Char('q')));

        assert!(!app.should_quit);

        assert!(app.quit_confirm);

        app.on_key(ctrl(KeyCode::Char('q')));

        assert!(app.should_quit);
    }

    #[test]
    fn ctrl_q_quits_immediately_when_clean() {
        let mut app = app_with("clean", "data");

        app.on_key(ctrl(KeyCode::Char('q')));

        assert!(app.should_quit);
    }

    #[test]
    fn esc_clears_selection_then_quits_on_second_press() {
        let mut app = app_with("esc", "hello");

        app.on_key(shift(KeyCode::Right)); // make a selection

        app.on_key(plain(KeyCode::Esc)); // peels off the selection

        assert!(app.buffer.as_ref().unwrap().selection().is_none());

        assert!(!app.should_quit);

        app.on_key(plain(KeyCode::Esc)); // nothing left → arm quit

        assert!(app.esc_confirm && !app.should_quit);

        app.on_key(plain(KeyCode::Esc)); // confirm → quit

        assert!(app.should_quit);
    }

    #[test]
    fn esc_when_clean_arms_opens_and_focuses_file_browser() {
        let mut app = app_with("escclean", "hello");

        assert!(!app.tree_visible);

        app.on_key(plain(KeyCode::Esc)); // clean → arm quit, open AND focus the tree

        assert!(app.esc_confirm);

        assert!(app.tree_visible, "first Esc should open the file browser");

        assert_eq!(app.focus, Focus::Tree, "and focus it, ready to pick a file");

        assert!(!app.should_quit);

        app.on_key(plain(KeyCode::Esc)); // second Esc quits even from the tree

        assert!(app.should_quit);
    }

    #[test]
    fn esc_when_dirty_arms_without_opening_browser() {
        let mut app = app_with("escdirty", "hello");

        app.on_key(plain(KeyCode::Char('x'))); // make an unsaved edit

        assert!(app.buffer.as_ref().unwrap().modified);

        app.on_key(plain(KeyCode::Esc)); // dirty → just warn, no browser

        assert!(app.esc_confirm);

        assert!(!app.tree_visible, "dirty Esc must not pop the browser");

        assert!(!app.should_quit);
    }

    #[test]
    fn esc_quit_arming_resets_on_another_key() {
        let mut app = app_with("escreset", "hi");

        app.on_key(plain(KeyCode::Esc)); // arm

        assert!(app.esc_confirm);

        app.on_key(plain(KeyCode::Right)); // any other key cancels the arming

        assert!(!app.esc_confirm);

        app.on_key(plain(KeyCode::Esc)); // arms again, does not quit

        assert!(!app.should_quit);
    }

    fn app_in_dir(name: &str) -> (App, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ocode_dir_{name}"));

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("a.txt"), "x").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        (app, dir)
    }

    #[test]
    fn welcome_starts_without_sidebar_and_enter_opens_it() {
        let (mut app, dir) = app_in_dir("welcome");

        assert!(app.buffer.is_none() && !app.tree_visible, "starts on the welcome screen alone");

        assert_eq!(app.focus, Focus::Editor);

        app.on_key(plain(KeyCode::Enter)); // Enter from welcome opens + focuses the browser

        assert!(app.tree_visible);

        assert_eq!(app.focus, Focus::Tree);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn esc_on_welcome_quits_without_opening_sidebar() {
        let (mut app, dir) = app_in_dir("escwelcome");

        app.on_key(plain(KeyCode::Esc)); // arm, but no file open → don't pop the sidebar

        assert!(app.esc_confirm);

        assert!(!app.tree_visible, "Esc on the welcome screen must not open the sidebar");

        app.on_key(plain(KeyCode::Esc));

        assert!(app.should_quit);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn esc_with_sidebar_open_arms_then_quits_without_focus_bounce() {
        let (mut app, dir) = app_in_dir("escsidebar");

        app.on_key(plain(KeyCode::Enter)); // open + focus the sidebar

        assert!(app.tree_visible && app.focus == Focus::Tree);

        app.on_key(plain(KeyCode::Esc)); // already open → just arm, no re-show / no bounce

        assert!(app.esc_confirm);

        assert_eq!(app.focus, Focus::Tree, "focus stays on the sidebar");

        app.on_key(plain(KeyCode::Esc));

        assert!(app.should_quit);

        let _ = fs::remove_dir_all(dir);
    }

    fn app_with_binary(name: &str) -> (App, PathBuf) {
        let path = std::env::temp_dir().join(format!("ocode_bin_{name}.pdf"));

        fs::write(&path, b"%PDF-1.4\n\x00\x01\x02binary").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        (app, path)
    }

    #[test]
    fn esc_on_a_media_view_opens_and_focuses_the_sidebar() {
        let (mut app, path) = app_with_binary("esc");

        assert!(app.media.is_some() && app.buffer.is_none(), "binary opens as a media view");

        app.on_key(plain(KeyCode::Esc)); // a file is open → pop + focus the browser

        assert!(app.tree_visible, "Esc on a binary/image view must open the sidebar");

        assert_eq!(app.focus, Focus::Tree);

        app.on_key(plain(KeyCode::Esc));

        assert!(app.should_quit);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn enter_on_a_media_view_does_not_open_the_sidebar() {
        let (mut app, path) = app_with_binary("enter");

        app.on_key(plain(KeyCode::Enter)); // not the welcome screen → Enter is inert here

        assert!(!app.tree_visible, "Enter must not open the sidebar from a media view");

        let _ = fs::remove_file(path);
    }

    #[test]
    fn shift_arrow_selects_and_ctrl_c_copies() {
        let mut app = app_with("selcopy", "hello world");

        app.clipboard = None; // use the internal clipboard; don't touch the OS one

        app.on_key(shift(KeyCode::Right));

        app.on_key(shift(KeyCode::Right));

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!(buf.selected_text().as_deref(), Some("he"));

        app.on_key(ctrl(KeyCode::Char('c'))); // copy (no longer quit)

        assert!(!app.should_quit, "Ctrl+C must copy, not quit");

        assert_eq!(app.clip_internal, "he");
    }

    #[test]
    fn typing_over_selection_replaces_it() {
        let mut app = app_with("replace", "abcde");

        app.on_key(shift(KeyCode::Right));

        app.on_key(shift(KeyCode::Right));

        app.on_key(plain(KeyCode::Char('X')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "Xcde");
    }

    #[test]
    fn cut_then_paste_round_trips() {
        let mut app = app_with("cutpaste", "abcde");

        app.clipboard = None; // deterministic: round-trip through the internal clipboard

        app.on_key(shift(KeyCode::Right));

        app.on_key(shift(KeyCode::Right)); // select "ab"

        app.on_key(ctrl(KeyCode::Char('x'))); // cut -> "cde"

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "cde");

        app.on_key(plain(KeyCode::End)); // move to end of line

        app.on_key(ctrl(KeyCode::Char('v'))); // paste "ab"

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "cdeab");
    }

    #[test]
    fn ctrl_b_cycles_tree_open_focus_hide() {
        let mut app = app_with("tree", "x");

        assert!(!app.tree_visible);

        app.on_key(ctrl(KeyCode::Char('b')));

        assert!(app.tree_visible && app.focus == Focus::Tree);

        app.focus = Focus::Editor;

        app.on_key(ctrl(KeyCode::Char('b')));

        assert!(app.tree_visible && app.focus == Focus::Tree);

        app.on_key(ctrl(KeyCode::Char('b')));

        assert!(!app.tree_visible && app.focus == Focus::Editor);
    }

    #[test]
    fn tab_indents_backtab_outdents() {
        let mut app = app_with("indentkey", "foo");

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "    foo");

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "foo");
    }

    #[test]
    fn shift_arrow_grows_selection_plain_arrow_clears_it() {
        let mut app = app_with("selclear", "hello");

        app.on_key(shift(KeyCode::Right));

        app.on_key(shift(KeyCode::Right));

        assert_eq!(app.buffer.as_ref().unwrap().selected_text().as_deref(), Some("he"));

        app.on_key(plain(KeyCode::Right)); // a plain move collapses the selection

        assert!(app.buffer.as_ref().unwrap().selection().is_none());
    }

    #[test]
    fn plain_angle_bracket_is_inserted() {
        let mut app = app_with("angle", "");

        app.on_key(plain(KeyCode::Char('>')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), ">");
    }

    #[test]
    fn switching_files_warns_then_discards() {
        let dir = std::env::temp_dir().join("ocode_switch_test");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("a.txt"), "aaa").unwrap();

        fs::write(dir.join("b.txt"), "bbb").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(plain(KeyCode::Enter)); // welcome → open the file browser

        app.on_key(plain(KeyCode::Enter)); // open a.txt (selected first)

        app.on_key(plain(KeyCode::Char('X'))); // make it dirty

        assert!(app.buffer.as_ref().unwrap().modified);

        app.on_key(ctrl(KeyCode::Char('b'))); // focus the tree

        app.on_key(plain(KeyCode::Down)); // select b.txt

        app.on_key(plain(KeyCode::Enter)); // first Enter: warn, do not switch

        assert!(app.buffer.as_ref().unwrap().rope.to_string().contains("aaa"));

        assert!(app.status.contains("Unsaved"));

        app.on_key(plain(KeyCode::Enter)); // second Enter: discard & open b

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "bbb");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn space_opens_file_in_tree() {
        let dir = std::env::temp_dir().join("ocode_space_test");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("a.txt"), "hello").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        assert!(app.buffer.is_none());

        app.on_key(plain(KeyCode::Enter)); // welcome → open the file browser

        app.on_key(plain(KeyCode::Char(' '))); // Space opens the selected file

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "hello");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_a_file_from_tree_hides_it() {
        let dir = std::env::temp_dir().join("ocode_hidetree_test");

        let _ = fs::remove_dir_all(&dir);

        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("a.txt"), "hi").unwrap();

        let mut app = App::new(dir.clone(), false).unwrap();

        app.picker = None;

        app.on_key(plain(KeyCode::Enter)); // welcome → open the file browser

        assert!(app.tree_visible, "Enter opens the tree from the welcome screen");

        app.on_key(plain(KeyCode::Enter)); // open a.txt from the tree

        assert!(!app.tree_visible, "tree closes after opening a file");

        assert!(app.buffer.is_some());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_conflict_needs_a_second_ctrl_s() {
        let path = std::env::temp_dir().join("ocode_app_conflict.txt");

        fs::write(&path, "v1\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.on_key(plain(KeyCode::Char('X'))); // dirty: "Xv1\n"

        fs::write(&path, "v2\n").unwrap(); // external change

        app.buffer.as_mut().unwrap().disk_changed = true; // (detection covered by buffer tests)

        app.on_key(ctrl(KeyCode::Char('s'))); // refused, arms overwrite

        assert!(app.overwrite_confirm);

        assert_eq!(fs::read_to_string(&path).unwrap(), "v2\n"); // not written yet

        app.on_key(ctrl(KeyCode::Char('s'))); // overwrite

        assert!(!app.buffer.as_ref().unwrap().disk_changed);

        assert_eq!(fs::read_to_string(&path).unwrap(), "Xv1\n");

        let _ = fs::remove_file(path);
    }

    #[test]
    fn ctrl_r_reloads_from_disk() {
        let path = std::env::temp_dir().join("ocode_app_reload.txt");

        fs::write(&path, "v1\n").unwrap();

        let mut app = App::new(path.clone(), false).unwrap();

        app.picker = None;

        app.on_key(plain(KeyCode::Char('X')));

        fs::write(&path, "v2\n").unwrap();

        app.buffer.as_mut().unwrap().disk_changed = true;

        app.on_key(ctrl(KeyCode::Char('r'))); // reload from disk

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "v2\n");

        assert!(!app.buffer.as_ref().unwrap().disk_changed);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn ctrl_z_undoes_and_ctrl_y_redoes() {
        let mut app = app_with("undokey", "");

        app.on_key(plain(KeyCode::Char('h')));

        app.on_key(plain(KeyCode::Char('i')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "hi");

        app.on_key(ctrl(KeyCode::Char('z')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "");

        app.on_key(ctrl(KeyCode::Char('y')));

        assert_eq!(app.buffer.as_ref().unwrap().rope.to_string(), "hi");
    }

    fn lean_app(name: &str, text: &str) -> App {
        let path = std::env::temp_dir().join(format!("ocode_app_{name}.lean"));

        fs::write(&path, text).unwrap();

        let mut app = App::new(path, false).unwrap();

        app.picker = None;

        app
    }

    fn type_keys(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.on_key(plain(KeyCode::Char(ch)));
        }
    }

    fn text_of(app: &App) -> String {
        app.buffer.as_ref().unwrap().rope.to_string()
    }

    /// Lean's unicode input, through the same key path as real typing.
    #[test]
    fn lean_abbreviations_are_replaced_as_they_are_typed() {
        let mut app = lean_app("abbrev_keys", "");

        type_keys(&mut app, "theorem t : \\forall n, n = n \\and \\top");

        assert_eq!(text_of(&app), "theorem t : ∀ n, n = n ∧ ⊤");
    }

    /// Anything that is not part of typing an abbreviation settles it before it
    /// runs, except Esc, which keeps it as typed, and undo, which drops it.
    #[test]
    fn other_keys_settle_an_abbreviation_first() {
        let mut app = lean_app("abbrev_enter", "");

        type_keys(&mut app, "\\to");

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(text_of(&app), "→\n", "Enter replaced it, then broke the line");

        let mut app = lean_app("abbrev_tab", "");

        type_keys(&mut app, "\\al");

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(text_of(&app), "∀", "Tab replaced it instead of indenting");

        let mut app = lean_app("abbrev_click", "");

        type_keys(&mut app, "\\to");

        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));

        assert_eq!(text_of(&app), "→", "a click replaced it");

        let mut app = lean_app("abbrev_esc", "");

        type_keys(&mut app, "\\t");

        app.on_key(plain(KeyCode::Esc));

        type_keys(&mut app, " ");

        assert_eq!(text_of(&app), "\\t ", "Esc kept it as typed");

        assert!(!app.esc_confirm, "and did not arm the quit");

        let mut app = lean_app("abbrev_undo", "");

        type_keys(&mut app, "x \\to");

        app.on_key(ctrl(KeyCode::Char('z')));

        assert_eq!(text_of(&app), "x \\", "undo took back the typing, not a replacement");

        assert!(app.buffer.as_ref().unwrap().abbrev.is_none());
    }

    #[test]
    fn other_languages_take_a_backslash_literally() {
        let mut app = app_with("abbrev_plain", "");

        type_keys(&mut app, "\\forall \\a ");

        assert_eq!(text_of(&app), "\\forall \\a ");
    }

    /// The whole path a user sees: the loop's `service_lean`, then a render.
    /// Run with Lean installed: `cargo test --bin ocode -- --ignored lean_server`
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_errors_reach_the_gutter_and_status_bar() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = lean_app("server_ui", "example : 1 = 2 := by rfl\n");

        let deadline = Instant::now() + Duration::from_secs(120);

        while app.lean.as_ref().is_none_or(|s| s.diagnostics().is_empty() || s.checking()) {
            assert!(Instant::now() < deadline, "no diagnostics arrived; status: {}", app.status);

            app.service_lean();

            std::thread::sleep(Duration::from_millis(50));
        }

        // Put the caret on the failing tactic.
        for _ in 0.."example : 1 = 2 := by ".len() {
            app.on_key(plain(KeyCode::Right));
        }

        let mut terminal = Terminal::new(TestBackend::new(110, 4)).unwrap();

        terminal.draw(|frame| crate::ui::render(frame, &mut app)).unwrap();

        let screen = terminal.backend().buffer().clone();

        let row = |y: u16| (0..110).map(|x| screen.cell((x, y)).unwrap().symbol().to_string()).collect::<String>();

        assert!(row(0).starts_with("  1● example"), "the gutter marks the line: {:?}", row(0));

        assert!(row(3).contains("error: Tactic `rfl` failed"), "the status bar says why: {:?}", row(3));

        app.stop_lean();

        assert!(app.lean.is_none());
    }

    #[test]
    fn ctrl_g_shows_and_hides_the_goals_panel() {
        let mut app = lean_app("infoview_toggle", "");

        assert!(app.infoview, "shown by default");

        app.on_key(ctrl(KeyCode::Char('g')));

        assert!(!app.infoview);

        app.on_key(ctrl(KeyCode::Char('g')));

        assert!(app.infoview);
    }

    /// Run the loop until Lean has answered about the caret where it is now.
    fn settle_goals(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(120);

        loop {
            app.service_lean();

            if app.lean.as_ref().is_some_and(|s| !s.busy() && s.at_caret().is_some()) {
                return;
            }

            assert!(Instant::now() < deadline, "no answer from Lean; status: {}", app.status);

            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        terminal.draw(|frame| crate::ui::render(frame, app)).unwrap();

        let buf = terminal.backend().buffer().clone();

        (0..height)
            .map(|y| (0..width).map(|x| buf.cell((x, y)).unwrap().symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A long context pushes the `⊢` target below the panel's edge; the edge
    /// says so, and the wheel brings it up.
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_long_goals_scroll_into_view() {
        let hypotheses: String = (1..=30).map(|i| format!("(h{i} : {i} = {i}) ")).collect();

        let mut app = lean_app("server_scroll", &format!("example {hypotheses}: True := by\n  trivial\n"));

        app.buffer.as_mut().unwrap().move_to_pos(1, 2);

        settle_goals(&mut app);

        let top = screen(&mut app, 140, 20);

        assert!(top.contains("h1 : 1 = 1") && !top.contains("⊢ True"), "{top}");

        assert!(top.contains("more"), "the edge says there is more: {top}");

        let (x, y, _, _) = app.infoview_area.expect("the panel is drawn");

        for _ in 0..20 {
            app.on_mouse(mouse(MouseEventKind::ScrollDown, x + 2, y + 2));
        }

        let bottom = screen(&mut app, 140, 20);

        assert!(bottom.contains("⊢ True") && bottom.contains("↑"), "{bottom}");

        app.stop_lean();
    }

    /// The goals panel against the real server: the goal inside a proof, no
    /// goals at its end, the expected type of a term, an error in full, and
    /// what a name under the caret is.
    /// Run with Lean installed: `cargo test --bin ocode -- --ignored lean_server`
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_goals_fill_the_panel() {
        let source = concat!(
            "theorem and_swap (p q : Prop) (h : p ∧ q) : q ∧ p := by\n",
            "  obtain ⟨hp, hq⟩ := h\n",
            "  exact ⟨hq, hp⟩\n",
            "def double (n : Nat) : Nat := n + n\n",
            "example : 2 + 2 = 5 := by decide\n",
        );

        let mut app = lean_app("server_goals", source);

        let screen_at = |app: &mut App, line: usize, col: usize| -> String {
            app.buffer.as_mut().unwrap().move_to_pos(line, col);

            settle_goals(app);

            screen(app, 140, 20)
        };

        let inside = screen_at(&mut app, 2, 2);

        assert!(inside.contains("Goal") && inside.contains("hp : p") && inside.contains("⊢ q ∧ p"), "{inside}");

        let done = screen_at(&mut app, 2, 16);

        assert!(done.contains("No goals"), "{done}");

        let term = screen_at(&mut app, 3, 30);

        assert!(term.contains("Expected type") && term.contains("⊢ Nat"), "{term}");

        let failing = screen_at(&mut app, 4, 27);

        assert!(failing.contains("Messages") && failing.contains("error"), "{failing}");

        assert!(failing.contains("proved that the proposition"), "the message in full: {failing}");

        // On a name, its signature and documentation.
        let name = screen_at(&mut app, 3, 16);

        assert!(name.contains("Under the caret") && name.contains("Nat : Type"), "{name}");

        app.stop_lean();
    }

    /// When typing opens, keeps or closes the completion list, before any
    /// server is involved.
    #[test]
    fn typing_a_name_opens_the_completion_list_and_other_chars_close_it() {
        let mut app = lean_app("complete_open", "");

        type_keys(&mut app, "N");

        assert!(app.completion.is_none(), "one letter asks nothing: `h` and `n` are everywhere in a proof");

        type_keys(&mut app, "a");

        assert!(app.completion.as_ref().is_some_and(|p| p.start == 0 && !p.explicit), "the second letter asks");

        type_keys(&mut app, "t");

        assert_eq!(app.completion.as_ref().map(|p| p.start), Some(0), "the same word keeps its list");

        type_keys(&mut app, " ");

        assert!(app.completion.is_none(), "a space ends the word");

        type_keys(&mut app, "xs.");

        assert!(app.completion.as_ref().is_some_and(|p| p.start == 7 && p.explicit), "a dot after a name asks at once");

        type_keys(&mut app, " 42");

        assert!(app.completion.is_none(), "a number is not a name");

        type_keys(&mut app, " \\al");

        assert!(app.completion.is_none(), "nor is an abbreviation");

        // Away from Lean files nothing is offered.
        let mut plain = app_with("complete_plain", "");

        type_keys(&mut plain, "Nat");

        assert!(plain.completion.is_none());
    }

    /// Completion against the real server: the list narrows to the word, the
    /// selected name's type is fetched, and Tab puts the name in place.
    /// Run with Lean installed: `cargo test --bin ocode -- --ignored lean_server`
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_completes_a_name_as_it_is_typed() {
        let mut app = lean_app("server_complete", "def f (xs : List Nat) := \n");

        app.buffer.as_mut().unwrap().move_to_pos(0, 25);

        settle_goals(&mut app);

        for ch in "xs.ma".chars() {
            app.on_key(plain(KeyCode::Char(ch)));

            app.service_lean();
        }

        let deadline = Instant::now() + Duration::from_secs(120);

        loop {
            app.service_lean();

            let ready = app.completion.as_ref().is_some_and(|p| p.shown)
                && app.lean.as_ref().is_some_and(|s| !s.busy());

            if ready {
                break;
            }

            assert!(Instant::now() < deadline, "no completion list; status: {}", app.status);

            std::thread::sleep(Duration::from_millis(50));
        }

        let shown = screen(&mut app, 100, 16);

        assert!(shown.contains(" map "), "map is offered for `ma`: {shown}");

        // Walk to `map` and take it.
        let labels: Vec<String> = {
            let (_, items) = app.lean.as_ref().unwrap().completions().unwrap();

            app.completion.as_ref().unwrap().matches.iter().map(|&i| items[i].label.clone()).collect()
        };

        let map_at = labels.iter().position(|l| l == "map").expect("map fits `ma`");

        for _ in 0..map_at {
            app.on_key(plain(KeyCode::Down));
        }

        settle_goals(&mut app);

        let detail = {
            let (_, items) = app.lean.as_ref().unwrap().completions().unwrap();

            let index = app.completion.as_ref().map(|p| p.matches[p.selected]).unwrap();

            items[index].detail.clone().expect("the selected name's type was fetched")
        };

        assert!(detail.contains('→'), "map's type is a function: {detail}");

        // The source has no arrow in it, so one on screen is the type's.
        let with_type = screen(&mut app, 100, 16);

        let shown_part: String = detail.chars().take(20).collect();

        assert!(with_type.contains(&shown_part), "the type shows at the foot: {with_type}");

        app.on_key(plain(KeyCode::Tab));

        assert_eq!(text_of(&app), "def f (xs : List Nat) := xs.map\n");

        assert!(app.completion.is_none());

        app.stop_lean();
    }

    /// Several suggestions are offered as a list: arrows choose, Enter applies
    /// the chosen one, and any other key leaves the list behind.
    #[test]
    fn a_list_of_suggestions_applies_the_chosen_one() {
        let mut app = lean_app("choice", "  apply?\n");

        let offer = |title: &str| lean::Action { title: title.to_string(), edits: vec![(2..8, title.to_string())] };

        app.choice = Some(Choice { actions: vec![offer("exact h"), offer("exact h.symm")], selected: 0 });

        app.on_key(plain(KeyCode::Up));

        assert_eq!(app.choice.as_ref().map(|c| c.selected), Some(1), "wraps to the last");

        app.on_key(plain(KeyCode::Enter));

        assert_eq!(text_of(&app), "  exact h.symm\n");

        assert!(app.choice.is_none());

        app.choice = Some(Choice { actions: vec![offer("exact h")], selected: 0 });

        app.on_key(plain(KeyCode::Esc));

        assert!(app.choice.is_none() && !app.esc_confirm, "Esc closes it without arming the quit");
    }

    /// `exact?` and Ctrl+T against the real server: the proof Lean found
    /// replaces the question.
    /// Run with Lean installed: `cargo test --bin ocode -- --ignored lean_server`
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_applies_what_exact_found() {
        let source = concat!(
            "theorem t (a b : Nat) : a + b = b + a := Nat.add_comm a b\n",
            "example (a b : Nat) : a + b = b + a := by\n",
            "  exact?\n",
        );

        let mut app = lean_app("server_try_this", source);

        app.buffer.as_mut().unwrap().move_to_pos(2, 4);

        let deadline = Instant::now() + Duration::from_secs(180);

        while !app.lean.as_ref().is_some_and(|s| s.diagnostics().iter().any(|d| d.suggests()) && !s.checking()) {
            assert!(Instant::now() < deadline, "no suggestion from exact?; status: {}", app.status);

            app.service_lean();

            std::thread::sleep(Duration::from_millis(50));
        }

        app.on_key(ctrl(KeyCode::Char('t')));

        while text_of(&app).contains("exact?") {
            assert!(Instant::now() < deadline, "nothing applied; status: {}", app.status);

            app.service_lean();

            std::thread::sleep(Duration::from_millis(50));
        }

        let line = text_of(&app).lines().nth(2).unwrap().to_string();

        assert!(line.starts_with("  exact ") && line.len() > "  exact ".len(), "{line}");

        assert!(app.status.starts_with("Applied: Try this"), "{}", app.status);

        app.stop_lean();
    }

    /// A library file is for reading: nothing that would change it gets
    /// through, while moving and copying still work.
    #[test]
    fn a_read_only_file_refuses_every_edit() {
        let mut app = lean_app("read_only", "theorem t : True := trivial\n");

        app.buffer.as_mut().unwrap().read_only = true;

        type_keys(&mut app, "x\\al");

        for key in [
            plain(KeyCode::Enter),
            plain(KeyCode::Backspace),
            plain(KeyCode::Delete),
            plain(KeyCode::Tab),
            ctrl(KeyCode::Char('v')),
            ctrl(KeyCode::Char('x')),
            ctrl(KeyCode::Char('k')),
            ctrl(KeyCode::Char('z')),
            ctrl(KeyCode::Char('t')),
            ctrl(KeyCode::Char('/')),
        ] {
            app.on_key(key);
        }

        assert_eq!(text_of(&app), "theorem t : True := trivial\n");

        assert!(app.status.starts_with("Read-only"), "{}", app.status);

        app.on_key(plain(KeyCode::Right));

        assert_eq!(app.buffer.as_ref().unwrap().cursor_col, 1, "the caret still moves");
    }

    /// Following a definition and coming back, in the same file and across
    /// files; edits in hand are never put away to make a jump.
    #[test]
    fn definitions_are_followed_and_ctrl_o_comes_back() {
        let mut app = lean_app("jump_here", "def a := 1\ndef b := a\n");

        let here = app.buffer.as_ref().unwrap().path.clone();

        app.buffer.as_mut().unwrap().move_to_pos(1, 9);

        app.follow_definition(Some(lean::Place { path: here.clone(), line: 0, utf16_col: 4 }));

        assert_eq!(app.buffer.as_ref().unwrap().char_idx(), 4, "on `a` in the same file");

        app.on_key(ctrl(KeyCode::Char('o')));

        assert_eq!(app.buffer.as_ref().unwrap().char_idx(), 20, "back where it was");

        // Another file.
        let there = std::env::temp_dir().join("ocode_app_jump_there.lean");

        fs::write(&there, "-- elsewhere\ndef c := 2\n").unwrap();

        app.follow_definition(Some(lean::Place { path: there.clone(), line: 1, utf16_col: 4 }));

        assert_eq!(app.buffer.as_ref().unwrap().path, there);

        assert_eq!(app.buffer.as_ref().unwrap().char_idx(), 17);

        app.on_key(ctrl(KeyCode::Char('o')));

        assert_eq!(app.buffer.as_ref().unwrap().path, here);

        assert_eq!(app.buffer.as_ref().unwrap().char_idx(), 20);

        // With unsaved edits, the jump is refused rather than discarding them.
        type_keys(&mut app, " ");

        app.follow_definition(Some(lean::Place { path: there.clone(), line: 1, utf16_col: 4 }));

        assert_eq!(app.buffer.as_ref().unwrap().path, here);

        assert!(app.status.starts_with("Save first"), "{}", app.status);

        let _ = fs::remove_file(there);
    }

    /// Ctrl+D against the real server: `Nat.succ` leads into Lean's own source,
    /// opened read-only with the caret on the name, and Ctrl+O comes back.
    /// Run with Lean installed: `cargo test --bin ocode -- --ignored lean_server`
    #[test]
    #[ignore = "needs a Lean toolchain"]
    fn lean_server_follows_a_definition_into_lean_itself() {
        let mut app = lean_app("server_definition", "example (n : Nat) : Nat := Nat.succ n\n");

        let home = app.buffer.as_ref().unwrap().path.clone();

        app.buffer.as_mut().unwrap().move_to_pos(0, 31);

        settle_goals(&mut app);

        app.on_key(ctrl(KeyCode::Char('d')));

        let deadline = Instant::now() + Duration::from_secs(120);

        while app.buffer.as_ref().unwrap().path == home {
            assert!(Instant::now() < deadline, "no jump; status: {}", app.status);

            app.service_lean();

            std::thread::sleep(Duration::from_millis(50));
        }

        let buf = app.buffer.as_ref().unwrap();

        assert!(buf.path.ends_with("Init/Prelude.lean"), "{}", buf.path.display());

        assert!(buf.read_only, "Lean's own source opens read-only");

        let rest: String = buf.rope.slice(buf.char_idx()..).chars().take(4).collect();

        assert_eq!(rest, "succ", "the caret is on the name");

        // It is not handed to Lean, and nothing Lean said about the project
        // file is drawn over it.
        for _ in 0..20 {
            app.service_lean();

            std::thread::sleep(Duration::from_millis(50));
        }

        assert!(app.lean_here().is_none());

        assert_eq!(app.lean.as_ref().and_then(|s| s.path()), Some(home.as_path()), "the server keeps the project file");

        app.on_key(ctrl(KeyCode::Char('o')));

        let buf = app.buffer.as_ref().unwrap();

        assert_eq!(buf.path, home);

        assert_eq!(buf.char_idx(), 31);

        assert!(!buf.read_only);

        assert!(app.lean_here().is_some(), "back to the file Lean checks");

        app.stop_lean();
    }

    /// Mathlib's source lives inside the project, under `.lake`. Opened from the
    /// command line or the tree, it is still read-only, and no server is
    /// started for it.
    #[test]
    fn lean_files_under_lake_open_read_only_by_any_route() {
        let dir = std::env::temp_dir().join("ocode_app_lake_route");

        let _ = fs::remove_dir_all(&dir);

        let lib = dir.join(".lake/packages/mathlib/Mathlib");

        fs::create_dir_all(&lib).unwrap();

        let file = lib.join("Basic.lean");

        fs::write(&file, "theorem t : True := trivial\n").unwrap();

        let mut direct = App::new(file.clone(), false).unwrap();

        direct.picker = None;

        assert!(direct.buffer.as_ref().unwrap().read_only, "from the command line");

        let mut tree = lean_app("lake_route_home", "");

        tree.open_file(file.clone(), false);

        assert!(tree.buffer.as_ref().unwrap().read_only, "from the tree");

        // A read-only file never brings a server up.
        direct.service_lean();

        assert!(direct.lean.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    fn press(app: &mut App, column: u16, row: u16) {
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
    }

    fn selected(app: &App) -> String {
        let buf = app.buffer.as_ref().unwrap();

        buf.selection().map(|(a, b)| buf.rope.slice(a..b).to_string()).unwrap_or_default()
    }

    /// Two quick presses on a name select it whole, three take the line, and
    /// presses apart in place or time stay single clicks.
    #[test]
    fn double_and_triple_clicks_select_a_name_and_a_line() {
        let mut app = app_with("multi_click", "let my_var = foo(bar_baz);\nnext line\n");

        // Lay the screen out, so cells map to text. A plain-text file's gutter
        // is three digits and a space: text column 0 is at x = 4.
        screen(&mut app, 80, 6);

        let x = |col: u16| 4 + col;

        press(&mut app, x(6), 0);

        assert_eq!(selected(&app), "", "one press only places the caret");

        press(&mut app, x(6), 0);

        assert_eq!(selected(&app), "my_var", "two take the name");

        press(&mut app, x(6), 0);

        assert_eq!(selected(&app), "let my_var = foo(bar_baz);\n", "three take the line");

        press(&mut app, x(6), 0);

        assert_eq!(selected(&app), "", "a fourth starts over");

        // Two presses on different cells are two single clicks.
        press(&mut app, x(18), 0);

        press(&mut app, x(20), 0);

        assert_eq!(selected(&app), "");

        // A second press too long after the first is a single click.
        press(&mut app, x(18), 0);

        if let Some((at, cell, n)) = app.last_click {
            app.last_click = Some((at - MULTI_CLICK - Duration::from_millis(1), cell, n));
        }

        press(&mut app, x(18), 0);

        assert_eq!(selected(&app), "");

        // The selection is a real one: typing replaces it.
        press(&mut app, x(18), 0);

        assert_eq!(selected(&app), "bar_baz");

        type_keys(&mut app, "qux");

        assert_eq!(text_of(&app), "let my_var = foo(qux);\nnext line\n");
    }

    /// Shift+click extends the selection and never counts as a double click.
    #[test]
    fn shift_clicks_do_not_count_as_a_double_click() {
        let mut app = app_with("multi_click_shift", "alpha beta gamma\n");

        screen(&mut app, 80, 4);

        press(&mut app, 4, 0);

        app.on_mouse(shift_click(4 + 8, 0));

        app.on_mouse(shift_click(4 + 8, 0));

        assert_eq!(selected(&app), "alpha be", "still a plain extension");
    }

    /// A small deterministic generator, so a failing run can be replayed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;

            self.0 ^= self.0 >> 7;

            self.0 ^= self.0 << 17;

            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Random keystrokes and clicks through the real input path, checking after
    /// every one that the caret and the selection still lie inside the text,
    /// and drawing now and then. The clipboard keys are left out so the test
    /// cannot touch the real clipboard.
    #[test]
    fn random_editing_never_leaves_the_caret_outside_the_text() {
        let starts = [
            ("fuzz_a.lean", "theorem t : ∀ n : Nat, n = n := by\n  intro n\n  rfl"),
            ("fuzz_b.lean", "def 𝔸 := 1\n\n-- note\n"),
            ("fuzz_c.txt", "alpha beta\r\ngamma\r\n"),
            ("fuzz_d.txt", ""),
        ];

        let chars = ['a', 'b', 'x', ' ', '.', '\\', '(', ')', '∀', '𝔸', ':', '-', '\''];

        let seeds: u64 = std::env::var("OCODE_FUZZ_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(20);

        for seed in 1..=seeds {
            let (name, text) = starts[seed as usize % starts.len()];

            let mut app = if name.ends_with(".lean") { lean_app(name, text) } else { app_with(name, text) };

            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

            let mut log: Vec<String> = Vec::new();

            screen(&mut app, 60, 8);

            for step in 0..250 {
                let nav = if cfg!(target_os = "macos") { KeyModifiers::ALT } else { KeyModifiers::CONTROL };

                let key = |code: KeyCode, m: KeyModifiers| KeyEvent::new(code, m);

                let action = rng.below(30);

                let (x, y) = (rng.below(60) as u16, rng.below(7) as u16);

                let event: Result<KeyEvent, MouseEvent> = match action {
                    0..=7 => Ok(plain(KeyCode::Char(chars[rng.below(chars.len())]))),

                    8 => Ok(plain(KeyCode::Enter)),

                    9 => Ok(plain(KeyCode::Backspace)),

                    10 => Ok(plain(KeyCode::Delete)),

                    11 => Ok(key(KeyCode::Backspace, nav)),

                    12 => Ok(key(KeyCode::Delete, nav)),

                    13 => Ok(shift([KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down][rng.below(4)])),

                    14 => Ok(plain([KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down][rng.below(4)])),

                    15 => Ok(key([KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down][rng.below(4)], nav)),

                    16 => Ok(plain([KeyCode::Home, KeyCode::End][rng.below(2)])),

                    17 => Ok(ctrl(KeyCode::Char('a'))),

                    18 => Ok(ctrl(KeyCode::Char('k'))),

                    19 => Ok(ctrl(KeyCode::Char('/'))),

                    20 => Ok(plain(KeyCode::Tab)),

                    21 => Ok(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),

                    22 => Ok(ctrl(KeyCode::Char('z'))),

                    23 => Ok(ctrl(KeyCode::Char('y'))),

                    24 => Ok(plain(KeyCode::Esc)),

                    25 => Err(mouse(MouseEventKind::Down(MouseButton::Left), x, y)),

                    26 => Err(mouse(MouseEventKind::Drag(MouseButton::Left), x, y)),

                    27 => Err(shift_click(x, y)),

                    28 => Ok(shift(KeyCode::End)),

                    _ => Ok(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
                };

                log.push(format!("{event:?}"));

                match event {
                    Ok(k) => app.on_key(k),

                    Err(m) => app.on_mouse(m),
                }

                // Esc on an idle screen asks to quit; carry on regardless.
                app.should_quit = false;

                let Some(buf) = app.buffer.as_ref() else {
                    break;
                };

                let len = buf.rope.len_chars();

                let ok = buf.char_idx() <= len
                    && buf.cursor_line <= buf.last_line()
                    && buf.cursor_col <= buf.line_len(buf.cursor_line)
                    && buf.raw_anchor().is_none_or(|a| a <= len);

                assert!(
                    ok,
                    "seed {seed}, step {step}: caret {}:{} (char {}) anchor {:?} in {len} chars {:?} after:\n{}",
                    buf.cursor_line,
                    buf.cursor_col,
                    buf.char_idx(),
                    buf.raw_anchor(),
                    buf.rope.to_string(),
                    log.join("\n")
                );

                if step % 25 == 0 {
                    screen(&mut app, 60, 8);
                }
            }
        }
    }
}
