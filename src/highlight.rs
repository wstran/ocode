use std::cell::OnceCell;
use std::io::Cursor;
use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ropey::Rope;
use syntect::highlighting::{
    Color as SynColor, FontStyle, HighlightIterator, HighlightState, Highlighter, Style as SynStyle,
    Theme, ThemeSet,
};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxDefinition, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

const DEFAULT_THEME: &str = "base16-ocean.dark";

/// Limits on colouring a code block inside a document, which happens in one go
/// while the reader waits.
const MAX_BLOCK_LINES: usize = 2000;
const MAX_LINE_LEN: usize = 4096;

/// Popular community color schemes bundled into the binary (sources and
/// licenses listed in assets/themes/NOTICE). Only their foreground colors are
/// used; the terminal's own background is always preserved.
const BUNDLED: &[(&str, &str)] = &[
    ("Lunarpunk", include_str!("../assets/themes/Lunarpunk.tmTheme")),
    ("Dracula", include_str!("../assets/themes/Dracula.tmTheme")),
    ("One Dark", include_str!("../assets/themes/OneDark.tmTheme")),
    ("One Half Dark", include_str!("../assets/themes/OneHalfDark.tmTheme")),
    ("One Half Light", include_str!("../assets/themes/OneHalfLight.tmTheme")),
    ("Coldark Dark", include_str!("../assets/themes/Coldark-Dark.tmTheme")),
    ("Coldark Cold", include_str!("../assets/themes/Coldark-Cold.tmTheme")),
    ("Sublime Snazzy", include_str!("../assets/themes/Sublime-Snazzy.tmTheme")),
    ("Two Dark", include_str!("../assets/themes/TwoDark.tmTheme")),
];

/// Extra language grammars bundled on top of syntect's 75 defaults. TOML is the
/// upstream MIT grammar; the rest are minimal grammars authored for ocode
/// (the default Sublime set predates these modern languages).
const BUNDLED_SYNTAXES: &[&str] = &[
    include_str!("../assets/syntaxes/TOML.sublime-syntax"),
    include_str!("../assets/syntaxes/DotENV.sublime-syntax"),
    include_str!("../assets/syntaxes/INI.sublime-syntax"),
    include_str!("../assets/syntaxes/Dockerfile.sublime-syntax"),
    include_str!("../assets/syntaxes/TypeScript.sublime-syntax"),
    include_str!("../assets/syntaxes/TypeScriptReact.sublime-syntax"),
    include_str!("../assets/syntaxes/Solidity.sublime-syntax"),
    include_str!("../assets/syntaxes/Move.sublime-syntax"),
    include_str!("../assets/syntaxes/Noir.sublime-syntax"),
    include_str!("../assets/syntaxes/Circom.sublime-syntax"),
    include_str!("../assets/syntaxes/Cairo.sublime-syntax"),
    include_str!("../assets/syntaxes/Vyper.sublime-syntax"),
    include_str!("../assets/syntaxes/Sway.sublime-syntax"),
    include_str!("../assets/syntaxes/Cadence.sublime-syntax"),
    include_str!("../assets/syntaxes/Leo.sublime-syntax"),
    include_str!("../assets/syntaxes/Yul.sublime-syntax"),
    include_str!("../assets/syntaxes/Huff.sublime-syntax"),
    include_str!("../assets/syntaxes/ZoKrates.sublime-syntax"),
    include_str!("../assets/syntaxes/Lean.sublime-syntax"),
    include_str!("../assets/syntaxes/Proto.sublime-syntax"),
    include_str!("../assets/syntaxes/GraphQL.sublime-syntax"),
    include_str!("../assets/syntaxes/HCL.sublime-syntax"),
    include_str!("../assets/syntaxes/Nix.sublime-syntax"),
    include_str!("../assets/syntaxes/Swift.sublime-syntax"),
    include_str!("../assets/syntaxes/Kotlin.sublime-syntax"),
    include_str!("../assets/syntaxes/Dart.sublime-syntax"),
    include_str!("../assets/syntaxes/Julia.sublime-syntax"),
    include_str!("../assets/syntaxes/Verilog.sublime-syntax"),
    include_str!("../assets/syntaxes/VHDL.sublime-syntax"),
    include_str!("../assets/syntaxes/Assembly.sublime-syntax"),
    include_str!("../assets/syntaxes/WebAssembly.sublime-syntax"),
    include_str!("../assets/syntaxes/Zig.sublime-syntax"),
    include_str!("../assets/syntaxes/Elixir.sublime-syntax"),
    include_str!("../assets/syntaxes/FSharp.sublime-syntax"),
    include_str!("../assets/syntaxes/PowerShell.sublime-syntax"),
    include_str!("../assets/syntaxes/Bicep.sublime-syntax"),
    include_str!("../assets/syntaxes/Tact.sublime-syntax"),
    include_str!("../assets/syntaxes/FunC.sublime-syntax"),
    include_str!("../assets/syntaxes/Clarity.sublime-syntax"),
    include_str!("../assets/syntaxes/Aiken.sublime-syntax"),
    include_str!("../assets/syntaxes/LIGO.sublime-syntax"),
    include_str!("../assets/syntaxes/Pact.sublime-syntax"),
    include_str!("../assets/syntaxes/Teal.sublime-syntax"),
    include_str!("../assets/syntaxes/Scilla.sublime-syntax"),
];

/// Variant extensions of a language syntect knows under a different one — mapped
/// to that base so e.g. `.mjs/.cjs/.jsx` light up as JavaScript and the
/// JSON-with-comments family falls back to JSON.
fn alias_extension(ext: &str) -> Option<&'static str> {
    match ext {
        // `.jsx` deliberately absent: it resolves to the JSX grammar by
        // extension. Sending it to the plain JavaScript grammar made a closing
        // tag after `return` open a regex that never closed, which flattened the
        // colours of every line below it.
        "mjs" | "cjs" => Some("js"),

        "jsonc" | "json5" => Some("json"),

        // Web frameworks reuse the HTML grammar — they're HTML supersets.
        "vue" | "svelte" | "astro" => Some("html"),

        // CSS preprocessors highlight as CSS for the structural parts.
        "scss" | "sass" | "less" => Some("css"),

        // MDX is Markdown with embedded JSX — Markdown covers the bulk.
        "mdx" => Some("md"),

        _ => None,
    }
}

/// Owns the immutable syntect resources (syntax definitions + the bundled
/// themes) shared by every buffer. The active theme is selectable at startup.
/// Highlighting itself is driven through a per-buffer [`HlCache`].
pub struct SyntaxHighlighter {
    syntax_set: SyntaxSet,

    themes: Vec<(String, Theme)>,

    /// The chrome colours of each theme, worked out the first time it is shown.
    palettes: Vec<OnceCell<UiPalette>>,

    current: usize,
}

impl SyntaxHighlighter {
    pub fn new() -> Self {
        let mut builder = SyntaxSet::load_defaults_newlines().into_builder();

        for src in BUNDLED_SYNTAXES {
            if let Ok(def) = SyntaxDefinition::load_from_str(src, true, None) {
                builder.add(def);
            }
        }

        for dir in crate::config::syntaxes_dirs() {
            let _ = builder.add_from_folder(&dir, true);
        }

        let syntax_set = builder.build();

        let mut themes: Vec<(String, Theme)> = ThemeSet::load_defaults().themes.into_iter().collect();

        for (name, data) in BUNDLED {
            if let Ok(theme) = ThemeSet::load_from_reader(&mut Cursor::new(data.as_bytes())) {
                themes.push((name.to_string(), theme));
            }
        }

        for dir in crate::config::themes_dirs() {
            load_user_themes(&dir, &mut themes);
        }

        themes.sort_by_key(|t| t.0.to_lowercase());

        let current = themes
            .iter()
            .position(|(name, _)| name == DEFAULT_THEME)
            .unwrap_or(0);

        let palettes = themes.iter().map(|_| OnceCell::new()).collect();

        Self {
            syntax_set,
            themes,
            palettes,
            current,
        }
    }

    pub fn theme_index(&self, name: &str) -> Option<usize> {
        self.themes.iter().position(|(n, _)| n == name)
    }

    /// Whether a theme was designed for a dark background, inferred from its
    /// declared background luminance. Used only as a label in the picker — the
    /// background itself is never applied.
    pub fn theme_is_dark(&self, idx: usize) -> bool {
        self.themes
            .get(idx)
            .and_then(|(_, t)| t.settings.background)
            .map(|c| u32::from(c.r) + u32::from(c.g) + u32::from(c.b) < 384)
            .unwrap_or(true)
    }

    pub fn theme_names(&self) -> Vec<&str> {
        self.themes.iter().map(|(name, _)| name.as_str()).collect()
    }

    pub fn theme_count(&self) -> usize {
        self.themes.len()
    }

    pub fn current_theme(&self) -> usize {
        self.current
    }

    pub fn set_theme(&mut self, idx: usize) {
        if idx < self.themes.len() {
            self.current = idx;
        }
    }

    /// Chrome colors derived from the active theme (see [`UiPalette`]).
    pub fn ui_palette(&self) -> UiPalette {
        self.ui_palette_for(self.current)
    }

    /// Chrome colors derived from theme `idx`, so the picker can preview a
    /// theme's selection tint before it is applied.
    pub fn ui_palette_for(&self, idx: usize) -> UiPalette {
        let idx = idx.min(self.themes.len() - 1);

        *self.palettes[idx].get_or_init(|| UiPalette::of(&self.themes[idx].1))
    }

    /// One-shot highlight of a small snippet with an arbitrary theme, used to
    /// preview styles in the picker. Not cached — only for short text.
    pub fn highlight_block(&self, code: &str, ext: &str, theme_idx: usize) -> Vec<Vec<(Style, String)>> {
        let syntax = self
            .syntax_set
            .find_syntax_by_extension(ext)
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        let theme = &self.themes[theme_idx.min(self.themes.len() - 1)].1;

        let highlighter = Highlighter::new(theme);

        let mut parse = ParseState::new(syntax);

        let mut hl = HighlightState::new(&highlighter, ScopeStack::new());

        let mut out = Vec::new();

        for line in LinesWithEndings::from(code) {
            let spans = match parse.parse_line(line, &self.syntax_set) {
                Ok(ops) => HighlightIterator::new(&mut hl, &ops, line, &highlighter)
                    .filter_map(|(syn, text)| convert_span(syn, text))
                    .collect(),

                Err(_) => Vec::new(),
            };

            out.push(spans);
        }

        out
    }

    /// A code block in the language its fence names, coloured the way a file of
    /// that language is. Empty when no grammar goes by the name, and cut short
    /// past [`MAX_BLOCK_LINES`]: the rest is shown plain.
    pub fn highlight_tagged(&self, code: &str, tag: &str) -> Vec<Vec<(Style, String)>> {
        let Some(syntax) = self.syntax_for_tag(tag) else {
            return Vec::new();
        };

        let highlighter = Highlighter::new(&self.themes[self.current].1);

        let roles = Roles::for_theme(&highlighter);

        let roles = is_code(syntax).then_some(&roles);

        let mut parse = ParseState::new(syntax);

        let mut hl = HighlightState::new(&highlighter, ScopeStack::new());

        LinesWithEndings::from(code)
            .take(MAX_BLOCK_LINES)
            .map(|line| {
                if line.len() > MAX_LINE_LEN {
                    return Vec::new();
                }

                highlight_line(&mut parse, &mut hl, line, &self.syntax_set, &highlighter, roles)
            })
            .collect()
    }

    /// Resolve the syntax name for a path via its extension / file name so the
    /// cache can later look the syntax back up by name.
    pub fn syntax_name_for_path(&self, path: &Path) -> String {
        // Variant extensions resolve to a base language — checked first so
        // `.sass` opens as CSS (syntect's defaults wrongly claim it for Ruby
        // Haml), and the JS/JSON/HTML family aliases keep their intent.
        let by_alias = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(alias_extension)
            .and_then(|base| self.syntax_set.find_syntax_by_extension(base));

        let by_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|e| self.syntax_set.find_syntax_by_extension(e));

        let name = path.file_name().and_then(|n| n.to_str());

        let by_name = name.and_then(|n| self.syntax_set.find_syntax_by_extension(n));

        // Dotfiles like `.env` have no extension; match the name without its dot.
        let by_dotfile = name
            .and_then(|n| n.strip_prefix('.'))
            .and_then(|n| self.syntax_set.find_syntax_by_extension(n));

        by_alias
            .or(by_ext)
            .or(by_name)
            .or(by_dotfile)
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
            .name
            .clone()
    }

    /// Highlight lazily up to and including `target_line`, resuming from the
    /// last cached parser checkpoint. Only the newly requested region is parsed.
    pub fn ensure(&self, cache: &mut HlCache, rope: &Rope, target_line: usize) {
        let syntax = self
            .syntax_set
            .find_syntax_by_name(&cache.syntax_name)
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        let highlighter = Highlighter::new(&self.themes[self.current].1);

        let roles = Roles::for_theme(&highlighter);

        // TextMate splits grammars into `source.*` for code and `text.*` for
        // prose. Guessing roles from the shape of a word is right for the first
        // and wrong for the second, where it would colour ordinary capitalised
        // words and anything followed by a bracket.
        let outer_is_code = is_code(syntax);

        // Only Markdown carries fenced blocks worth switching grammars for.
        let fenced = cache.syntax_name.starts_with("Markdown");

        if cache.states.is_empty() {
            cache.states.push(LineState {
                outer: (
                    ParseState::new(syntax),
                    HighlightState::new(&highlighter, ScopeStack::new()),
                ),
                inner: None,
            });
        }

        let total = rope.len_lines();

        while cache.lines.len() <= target_line && cache.lines.len() < total {
            let i = cache.lines.len();

            let mut state = cache.states[i].clone();

            let raw = rope.line(i).to_string();

            // A fence line belongs to the document, not to the code inside it,
            // so it is always parsed by the outer grammar.
            let closing = state.inner.is_some() && is_fence(&raw).is_some();

            let spans = if let (Some(inner), false) = (state.inner.as_mut(), closing) {
                let (parse, hl) = inner;

                // Inside a fence the grammar is the code language, so the pass
                // applies there even though the document itself is prose.
                highlight_line(parse, hl, &raw, &self.syntax_set, &highlighter, Some(&roles))
            } else {
                let (parse, hl) = &mut state.outer;

                let roles = outer_is_code.then_some(&roles);

                highlight_line(parse, hl, &raw, &self.syntax_set, &highlighter, roles)
            };

            if closing {
                state.inner = None;
            } else if fenced && state.inner.is_none() {
                // Opening a fence with a language tag switches grammars for the
                // lines that follow, until the matching close.
                if let Some(lang) = is_fence(&raw).flatten() {
                    if let Some(embedded) = self.syntax_for_tag(&lang) {
                        state.inner = Some((
                            ParseState::new(embedded),
                            HighlightState::new(&highlighter, ScopeStack::new()),
                        ));
                    }
                }
            }

            cache.lines.push(spans);

            cache.states.push(state);
        }
    }

    /// Resolve an info string like `rust`, `ts` or `sol` to a grammar. Falls
    /// back through the same aliases the file-extension lookup uses, so a fence
    /// tagged `jsx` lands on the JSX grammar just as a `.jsx` file does.
    fn syntax_for_tag(&self, tag: &str) -> Option<&SyntaxReference> {
        let tag = tag.trim().to_lowercase();

        if tag.is_empty() {
            return None;
        }

        // Tags people write that are not the grammar's own name or extension.
        let tag = match tag.as_str() {
            "sh" | "shell" | "console" | "bash" => "bash",

            "yml" => "yaml",

            "rs" => "rs",

            "py" => "py",

            "golang" => "go",

            "c++" | "cpp" | "cxx" => "cpp",

            "objective-c" => "m",

            "dockerfile" => "Dockerfile",

            "make" | "makefile" => "make",

            "lean4" => "lean",

            other => other,
        };

        alias_extension(tag)
            .and_then(|base| self.syntax_set.find_syntax_by_extension(base))
            .or_else(|| self.syntax_set.find_syntax_by_extension(tag))
            .or_else(|| self.syntax_set.find_syntax_by_token(tag))
    }
}

/// Parse one line, falling back to unstyled text when the grammar errors.
fn highlight_line(
    parse: &mut ParseState,
    hl: &mut HighlightState,
    raw: &str,
    syntax_set: &SyntaxSet,
    highlighter: &Highlighter,
    roles: Option<&Roles>,
) -> Vec<(Style, String)> {
    match parse.parse_line(raw, syntax_set) {
        Ok(ops) => {
            let spans = HighlightIterator::new(hl, &ops, raw, highlighter)
                .filter_map(|(syn, text)| convert_span(syn, text))
                .collect();

            match roles {
                Some(roles) => enrich(spans, roles),

                None => spans,
            }
        }

        Err(_) => {
            let trimmed = raw.trim_end_matches(['\n', '\r']);

            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![(Style::default(), trimmed.to_string())]
            }
        }
    }
}

/// Whether a grammar describes code rather than prose.
fn is_code(syntax: &SyntaxReference) -> bool {
    syntax.scope.build_string().starts_with("source.")
}

/// Whether a line is a code fence, and the info string when it opens one.
/// `Some(None)` is a bare fence, `Some(Some(tag))` names a language.
fn is_fence(raw: &str) -> Option<Option<String>> {
    let line = raw.trim_end_matches(['\n', '\r']);

    // Up to three spaces of indent is still a fence, per CommonMark.
    let body = line.strip_prefix("   ").or_else(|| line.strip_prefix("  ")).or_else(|| line.strip_prefix(" ")).unwrap_or(line);

    let rest = body.strip_prefix("```").or_else(|| body.strip_prefix("~~~"))?;

    // The info string stops at the first space: ```rust,no_run is still Rust.
    let tag: String = rest
        .trim_start_matches(['`', '~'])
        .trim()
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ',' && *c != '{')
        .collect();

    Some((!tag.is_empty()).then_some(tag))
}

/// Per-buffer highlight cache. `states[i]` is the parser/highlighter state
/// *before* line `i`; `lines[i]` holds the styled spans of line `i`.
/// Parser and highlighter position before a line. `inner` is set while the
/// line sits inside a fenced code block, and holds that language's own state.
#[derive(Clone)]
pub struct LineState {
    outer: (ParseState, HighlightState),

    inner: Option<(ParseState, HighlightState)>,
}

pub struct HlCache {
    syntax_name: String,

    states: Vec<LineState>,

    lines: Vec<Vec<(Style, String)>>,
}

impl HlCache {
    pub fn new(syntax_name: String) -> Self {
        Self {
            syntax_name,
            states: Vec::new(),
            lines: Vec::new(),
        }
    }

    /// The syntect syntax name this buffer is highlighted as; used to pick the
    /// comment token.
    pub fn syntax_name(&self) -> &str {
        &self.syntax_name
    }

    /// Spans for a line, or `None` if it has not been highlighted yet (the
    /// caller is expected to call [`SyntaxHighlighter::ensure`] first).
    pub fn line(&self, idx: usize) -> Option<&[(Style, String)]> {
        self.lines.get(idx).map(|v| v.as_slice())
    }

    /// Drop every cached line from `from` onward so it gets recomputed. The
    /// parser checkpoint at `from` is preserved as the resume point.
    pub fn invalidate(&mut self, from: usize) {
        self.lines.truncate(from);

        self.states.truncate(from + 1);
    }
}


/// Colours the grammars leave on the table.
///
/// Even a good grammar tags only what it models, and they disagree about what
/// that is: syntect's Rust never marks a type name, its C++ never marks a
/// constant. Rather than fork seventy-five grammars, anything a grammar left at
/// the plain foreground is examined once more here, by shape alone, and given
/// one of three roles. A token the grammar did colour is never touched, so this
/// can only add information, never contradict the grammar.
#[derive(Clone, Copy)]
struct Roles {
    plain: Color,

    function: Style,

    constant: Style,

    class: Style,
}

impl Roles {
    fn for_theme(highlighter: &Highlighter) -> Self {
        let style_of = |name: &str| {
            let scope = Scope::new(name).unwrap_or_else(|_| Scope::new("source").unwrap());

            convert_style(highlighter.style_for_stack(&[scope]))
        };

        let plain = style_of("source").fg.unwrap_or(Color::Reset);

        Self {
            plain,
            function: style_of("entity.name.function"),
            constant: style_of("constant.other"),
            class: style_of("entity.name.class"),
        }
    }

    /// The role a bare identifier plays, judged by its shape and what follows.
    fn role(&self, word: &str, next: Option<char>) -> Option<Style> {
        let mut chars = word.chars();

        let first = chars.next()?;

        if !first.is_alphabetic() && first != '_' {
            return None;
        }

        if next == Some('(') {
            return Some(self.function);
        }

        let letters: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).collect();

        if letters.len() >= 3 && letters.iter().all(|c| c.is_uppercase()) {
            return Some(self.constant);
        }

        first.is_uppercase().then_some(self.class)
    }
}

/// Split the plain runs of a highlighted line into the roles above. Spans the
/// grammar already coloured pass through untouched.
fn enrich(spans: Vec<(Style, String)>, roles: &Roles) -> Vec<(Style, String)> {
    // Nothing to add when the theme gives these roles the plain colour anyway.
    if roles.function.fg == Some(roles.plain)
        && roles.constant.fg == Some(roles.plain)
        && roles.class.fg == Some(roles.plain)
    {
        return spans;
    }

    // The bracket that makes a name a call often lands in the next span, so
    // each span needs the first character that follows it. One reverse pass.
    let mut next_char: Vec<Option<char>> = vec![None; spans.len()];

    let mut after: Option<char> = None;

    for i in (0..spans.len()).rev() {
        next_char[i] = after;

        if let Some(c) = spans[i].1.chars().find(|c| !c.is_whitespace()) {
            after = Some(c);
        }
    }

    let mut out: Vec<(Style, String)> = Vec::with_capacity(spans.len());

    for (idx, (style, text)) in spans.into_iter().enumerate() {
        if style.fg != Some(roles.plain) {
            out.push((style, text));

            continue;
        }

        let chars: Vec<char> = text.chars().collect();

        let mut run = String::new();

        let mut i = 0;

        while i < chars.len() {
            let c = chars[i];

            if c.is_alphanumeric() || c == '_' {
                let start = i;

                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }

                let word: String = chars[start..i].iter().collect();

                // A call is written `name(` or `name (`; when the word ends the
                // span, the bracket is whatever starts the next one.
                let next = chars[i..]
                    .iter()
                    .find(|c| !c.is_whitespace())
                    .copied()
                    .or(next_char[idx]);

                match roles.role(&word, next) {
                    Some(role) => {
                        if !run.is_empty() {
                            out.push((style, std::mem::take(&mut run)));
                        }

                        out.push((role, word));
                    }

                    None => run.push_str(&word),
                }

                continue;
            }

            run.push(c);

            i += 1;
        }

        if !run.is_empty() {
            out.push((style, run));
        }
    }

    out
}

fn convert_span(syn: SynStyle, text: &str) -> Option<(Style, String)> {
    let trimmed = text.trim_end_matches(['\n', '\r']);

    if trimmed.is_empty() {
        return None;
    }

    Some((convert_style(syn), trimmed.to_string()))
}

fn convert_style(syn: SynStyle) -> Style {

    let fg = Color::Rgb(
        syn.foreground.r,
        syn.foreground.g,
        syn.foreground.b,
    );

    let mut style = Style::default().fg(fg);

    if syn.font_style.contains(FontStyle::BOLD) {
        style = style.add_modifier(Modifier::BOLD);
    }

    if syn.font_style.contains(FontStyle::ITALIC) {
        style = style.add_modifier(Modifier::ITALIC);
    }

    if syn.font_style.contains(FontStyle::UNDERLINE) {
        style = style.add_modifier(Modifier::UNDERLINED);
    }

    style
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_palette_is_solid_and_readable() {
        let h = SyntaxHighlighter::new();

        for i in 0..h.theme_count() {
            let p = h.ui_palette_for(i);

            let name = h.theme_names()[i];

            for c in [p.fg, p.dim, p.faint, p.accent, p.second, p.ok, p.warn, p.err, p.code, p.selection, p.search_match] {
                assert!(matches!(c, Color::Rgb(..)), "chrome color must be solid rgb, got {c:?}");
            }

            assert_ne!(p.fg, p.dim, "dim must read as distinct from fg ({name})");

            let bg = h.themes[i].1.settings.background.expect("every bundled theme says its background");

            let rgb = |c: Color| match c {
                Color::Rgb(r, g, b) => SynColor { r, g, b, a: 255 },

                _ => unreachable!("checked above"),
            };

            for (part, c) in [("accent", p.accent), ("second", p.second), ("ok", p.ok), ("warn", p.warn), ("err", p.err), ("code", p.code)] {
                let ratio = contrast(rgb(c), bg);

                assert!(ratio >= READABLE, "{name}: {part} {c:?} is only {ratio:.1} against the background");

                assert_ne!(c, p.fg, "{name}: {part} must stand out from the text");
            }

            assert_ne!(p.accent, p.second, "{name}: a gradient needs two ends");

            assert!(contrast(rgb(p.fg), rgb(p.search_match)) >= READABLE, "{name}: a match can be read");

            // On dark themes the primary chrome foreground must clear the
            // readability floor so status/gutter text is never near-invisible.
            if h.theme_is_dark(i) {
                if let Color::Rgb(r, g, b) = p.fg {
                    let lum = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0;

                    assert!(lum >= 0.59, "dark-theme fg too dim: {:?} (lum {lum:.2})", p.fg);
                }
            }
        }
    }






    /// The built-in grammars have gaps and disagree about them: syntect's Rust
    /// never marks a type name and its C++ never marks a constant. The
    /// enrichment pass fills those in by shape, for every language at once.
    #[test]
    fn plain_tokens_gain_a_role_in_any_language() {
        use ropey::Rope;

        let h = SyntaxHighlighter::new();

        let hl = Highlighter::new(&h.themes[h.current].1);

        let roles = Roles::for_theme(&hl);

        for (lang, code, wanted) in [
            ("Rust", "let sum = Value::new();\n", vec!["Value", "new"]),
            ("C++", "Value sum = Value();\nsum.add(MAX_N);\n", vec!["MAX_N"]),
            ("Solidity", "contract Vault {\n    uint256 MAX_N = 1;\n}\n", vec!["Vault", "MAX_N"]),
        ] {
            let rope = Rope::from_str(code);

            let mut cache = HlCache::new(lang.to_string());

            h.ensure(&mut cache, &rope, 5);

            for token in wanted {
                let found = (0..rope.len_lines())
                    .filter_map(|l| cache.line(l))
                    .flat_map(|spans| spans.iter())
                    .find(|(_, t)| t.trim() == token);

                let (style, _) = found.unwrap_or_else(|| panic!("{lang}: {token} is not a span of its own"));

                assert_ne!(
                    style.fg,
                    Some(roles.plain),
                    "{lang}: {token} is still painted as ordinary text"
                );
            }
        }
    }

    /// The pass must only fill gaps. A token the grammar already coloured keeps
    /// its colour, and prose in a file with no grammar is left alone.
    #[test]
    fn enrichment_never_overrides_the_grammar() {
        use ropey::Rope;

        let h = SyntaxHighlighter::new();

        let hl = Highlighter::new(&h.themes[h.current].1);

        let roles = Roles::for_theme(&hl);

        // `fn` is a keyword and `"text"` a string: both already have a colour.
        let rope = Rope::from_str("fn f() { let s = \"Value MAX_N\"; }\n");

        let mut cache = HlCache::new("Rust".to_string());

        h.ensure(&mut cache, &rope, 3);

        let spans = cache.line(0).expect("highlighted");

        let inside_string = spans
            .iter()
            .find(|(_, t)| t.contains("Value MAX_N"))
            .expect("the string body stays one span");

        assert_ne!(inside_string.0.fg, roles.class.fg, "words inside a string keep the string colour");

        assert_ne!(inside_string.0.fg, roles.constant.fg, "and are not read as constants");

        // Plain text has no grammar, so nothing should be recoloured.
        let rope = Rope::from_str("Meeting notes: TODO ask Alice about Widget(x)\n");

        let mut cache = HlCache::new("Plain Text".to_string());

        h.ensure(&mut cache, &rope, 2);

        let colours: std::collections::BTreeSet<_> = cache
            .line(0)
            .expect("highlighted")
            .iter()
            .map(|(s, _)| format!("{:?}", s.fg))
            .collect();

        assert_eq!(colours.len(), 1, "prose is left as prose: {colours:?}");
    }

    /// A fenced block in Markdown is code, and should read as the language it
    /// says it is. syntect's Markdown grammar leaves it plain, so ocode drives
    /// the switch itself.
    #[test]
    fn markdown_highlights_fenced_code_by_language() {
        use ropey::Rope;

        let h = SyntaxHighlighter::new();

        let md = "# Title\n\n```rust\nfn main() { let x: u32 = 42; }\n```\n\nplain text\n";

        let rope = Rope::from_str(md);

        let mut cache = HlCache::new("Markdown".to_string());

        h.ensure(&mut cache, &rope, 10);

        let colours = |line: usize| -> usize {
            cache
                .line(line)
                .map(|spans| {
                    spans
                        .iter()
                        .filter(|(_, t)| !t.trim().is_empty())
                        .map(|(s, _)| format!("{:?}", s.fg))
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                })
                .unwrap_or(0)
        };

        assert!(colours(3) > 2, "the Rust line inside the fence is highlighted, not plain");

        assert_eq!(colours(6), 1, "prose after the fence is back to one colour");
    }

    /// Closing a fence has to end the switch, or the rest of the document keeps
    /// being parsed as the embedded language.
    #[test]
    fn markdown_leaves_the_fence_behind() {
        use ropey::Rope;

        let h = SyntaxHighlighter::new();

        // `fn` and `let` are Rust keywords; in prose they must not be coloured.
        let md = "```rust\nlet x = 1;\n```\n\nfn and let are ordinary words here.\n";

        let rope = Rope::from_str(md);

        let mut cache = HlCache::new("Markdown".to_string());

        h.ensure(&mut cache, &rope, 8);

        let prose = cache.line(4).expect("the prose line is highlighted");

        let colours: std::collections::BTreeSet<_> =
            prose.iter().filter(|(_, t)| !t.trim().is_empty()).map(|(s, _)| format!("{:?}", s.fg)).collect();

        assert_eq!(colours.len(), 1, "prose after a closed fence is one colour: {colours:?}");
    }

    /// Scopes are only worth adding if the themes actually paint them. Dracula
    /// and Sublime Snazzy define no `entity.name.type`, so a type tagged with
    /// it came out the same colour as ordinary text and the scope bought
    /// nothing. Asserts the roles are distinguishable rather than counting
    /// colours: minimal themes legitimately give two roles one colour.
    #[test]
    fn every_theme_tells_types_and_calls_from_plain_text() {
        use ropey::Rope;

        let mut h = SyntaxHighlighter::new();

        let code = "contract Vault {\n    function deposit(uint256 amount) external {}\n}\n";

        let rope = Rope::from_str(code);

        for idx in 0..h.theme_count() {
            let name = h.theme_names()[idx].to_string();

            h.set_theme(idx);

            let mut cache = HlCache::new("Solidity".to_string());

            h.ensure(&mut cache, &rope, 5);

            let colour_of = |needle: &str| -> Option<String> {
                (0..3).find_map(|l| {
                    cache.line(l)?.iter().find(|(_, t)| t.trim() == needle).map(|(s, _)| format!("{:?}", s.fg))
                })
            };

            let plain = colour_of("{").expect("punctuation is rendered");

            for (token, role) in [("Vault", "a type name"), ("deposit", "a call")] {
                let got = colour_of(token).unwrap_or_else(|| panic!("{name}: {token} is not rendered"));

                assert_ne!(got, plain, "{name} paints {role} the same as plain text");
            }

            // Not asserted: that a type differs from a keyword. Solarized and
            // the base16 family are sixteen-colour palettes and deliberately
            // share a slot between some roles. The property worth holding is
            // that these tokens are not invisible, which is the bug that
            // picking a scope no theme defines actually caused.
        }
    }

    #[test]
    fn resolves_bundled_languages() {
        let h = SyntaxHighlighter::new();

        assert_eq!(h.syntax_name_for_path(Path::new("Cargo.toml")), "TOML");

        assert_eq!(h.syntax_name_for_path(Path::new(".env")), "DotENV");

        assert_eq!(h.syntax_name_for_path(Path::new("prod.env")), "DotENV");

        assert_eq!(h.syntax_name_for_path(Path::new("app.ini")), "INI");

        assert_eq!(h.syntax_name_for_path(Path::new("Dockerfile")), "Dockerfile");

        assert_eq!(h.syntax_name_for_path(Path::new("data.json")), "JSON");

        assert_eq!(h.syntax_name_for_path(Path::new("conf.yaml")), "YAML");
    }

    #[test]
    fn resolves_modern_languages_and_variants() {
        let h = SyntaxHighlighter::new();

        for (file, want) in [
            ("app.ts", "TypeScript"),
            ("mod.mts", "TypeScript"),
            ("mod.cts", "TypeScript"),
            // JSX-capable files get the grammar that understands elements.
            ("App.tsx", "TypeScript (JSX)"),
            ("App.jsx", "TypeScript (JSX)"),
            ("Token.sol", "Solidity"),
            ("coin.move", "Move"),
            ("main.nr", "Noir"),
            ("circuit.circom", "Circom"),
            ("lib.cairo", "Cairo"),
            ("token.vy", "Vyper"),
            ("main.sw", "Sway"),
            ("nft.cdc", "Cadence"),
            ("main.leo", "Leo"),
            ("opt.yul", "Yul"),
            ("Main.huff", "Huff"),
            ("circuit.zok", "ZoKrates"),
            ("Proof.lean", "Lean"),
            ("api.proto", "Protocol Buffers"),
            ("schema.graphql", "GraphQL"),
            ("query.gql", "GraphQL"),
            ("main.tf", "HCL"),
            ("vars.tfvars", "HCL"),
            ("config.hcl", "HCL"),
            ("flake.nix", "Nix"),
            // JSONC / JSON5 alias onto the built-in JSON grammar.
            ("settings.jsonc", "JSON"),
            ("tsconfig.json5", "JSON"),
            ("App.swift", "Swift"),
            ("main.kt", "Kotlin"),
            ("build.gradle.kts", "Kotlin"),
            ("main.dart", "Dart"),
            ("script.jl", "Julia"),
            ("top.v", "Verilog"),
            ("top.sv", "Verilog"),
            ("core.vhd", "VHDL"),
            ("boot.asm", "Assembly"),
            ("entry.S", "Assembly"),
            ("module.wat", "WebAssembly"),
            ("main.zig", "Zig"),
            ("mod.ex", "Elixir"),
            ("mod.exs", "Elixir"),
            ("Lib.fs", "F#"),
            ("script.ps1", "PowerShell"),
            ("storage.bicep", "Bicep"),
            ("jetton.tact", "Tact"),
            ("wallet.fc", "FunC"),
            ("counter.clar", "Clarity"),
            ("validator.ak", "Aiken"),
            ("contract.ligo", "LIGO"),
            ("module.pact", "Pact"),
            ("approval.teal", "TEAL"),
            ("token.scilla", "Scilla"),
            // Aliases for web superset / preprocessor / Markdown variants.
            ("App.vue", "HTML"),
            ("Counter.svelte", "HTML"),
            ("index.astro", "HTML"),
            ("style.scss", "CSS"),
            ("style.sass", "CSS"),
            ("style.less", "CSS"),
            ("post.mdx", "Markdown"),
            // JS variants alias onto the built-in JavaScript grammar. `.jsx` is
            // not among them: it can hold JSX, so it needs the JSX grammar.
            ("server.mjs", "JavaScript"),
            ("config.cjs", "JavaScript"),
        ] {
            assert_eq!(h.syntax_name_for_path(Path::new(file)), want, "for {file}");
        }
    }

    /// JSX used to poison the parser for the rest of the file: a closing tag
    /// after `return` opened a regex that never closed, and an apostrophe in
    /// JSX text opened a string that never closed. Either way every line below
    /// collapsed to one colour.
    #[test]
    fn jsx_does_not_bleed_into_the_rest_of_the_file() {
        let h = SyntaxHighlighter::new();

        let cases = [
            "function f() {\n  return <div>hi</div>;\n}\nconst tail = 42;\n",
            "const el = <p>don't stop</p>;\nconst tail = 42;\n",
            "function App() {\n  return (\n    <div className=\"a\">\n      <Item name='x' />\n      {n > 0 && <b>{n}</b>}\n    </div>\n  );\n}\nconst tail = 42;\n",
        ];

        for src in cases {
            let lines = h.highlight_block(src, "tsx", h.current);

            let last = lines
                .iter()
                .rev()
                .find(|spans| spans.iter().any(|(_, t)| t.contains("tail")))
                .expect("the trailing line is highlighted");

            // The trailing line is ordinary code, so it must still be broken
            // into several differently-styled spans rather than one flat run.
            let styles: std::collections::BTreeSet<_> =
                last.iter().map(|(style, _)| format!("{:?}", style.fg)).collect();

            assert!(
                styles.len() > 1,
                "line after JSX collapsed to {} colour(s) in:\n{src}",
                styles.len()
            );
        }
    }

    /// Generics are shaped exactly like a JSX element, so the JSX grammar must
    /// not swallow `Array<string>` and treat everything after it as markup.
    #[test]
    fn generics_are_not_parsed_as_jsx() {
        let h = SyntaxHighlighter::new();

        for ext in ["ts", "tsx"] {
            let src = "const a: Array<string> = [];\nconst tail = 42;\n";

            let lines = h.highlight_block(src, ext, h.current);

            let last = lines
                .iter()
                .rev()
                .find(|spans| spans.iter().any(|(_, t)| t.contains("tail")))
                .expect("the trailing line is highlighted");

            let styles: std::collections::BTreeSet<_> =
                last.iter().map(|(style, _)| format!("{:?}", style.fg)).collect();

            assert!(styles.len() > 1, "generics broke highlighting in .{ext}");
        }
    }

    #[test]
    fn modern_grammars_highlight_without_error() {
        let h = SyntaxHighlighter::new();

        // Each minimal grammar must load and produce >1 styled span (i.e. it
        // actually tokenised, not fell back to one plain-text run).
        for (code, ext) in [
            ("const x: number = 1; // hi\n", "ts"),
            ("contract C { uint256 public x; }\n", "sol"),
            ("module m::a { fun f() { let x = 1; } }\n", "move"),
            ("fn main() { let x: Field = 1; }\n", "nr"),
            ("template T() { signal input a; a <== 1; }\n", "circom"),
            ("fn main() -> felt252 { let x = 1; return x; }\n", "cairo"),
            ("@external\ndef foo() -> uint256: return 1\n", "vy"),
            ("contract C { fn main() -> u64 { return 1; } }\n", "sw"),
            ("pub contract C { pub fun main(): Int { return 1 } }\n", "cdc"),
            ("program p.aleo { transition main() -> u32 { return 1u32; } }\n", "leo"),
            ("object \"C\" { code { let x := mload(0x40) } }\n", "yul"),
            ("#define macro MAIN() = takes(0) returns(0) { 0x00 mload }\n", "huff"),
            ("def main(field a) -> field { return a; }\n", "zok"),
            ("theorem t : 1 = 1 := by rfl -- proof\n", "lean"),
            ("syntax = \"proto3\";\nmessage M { string name = 1; }\n", "proto"),
            ("type Query { hello: String } # graphql\n", "graphql"),
            ("resource \"r\" \"x\" { count = 1 # tf\n}\n", "tf"),
            ("let pkgs = import <nixpkgs> {}; in pkgs.hello\n", "nix"),
            ("import Foundation\nlet x: Int = 1 // c\nfunc f() -> String { return \"hi\" }\n", "swift"),
            ("fun main(): Unit { val x: Int = 1; println(\"hi\") } // k\n", "kt"),
            ("void main() { final x = 1; print('hi'); } // d\n", "dart"),
            ("function f(x::Int)::Int\n  x + 1\nend # j\n", "jl"),
            ("module m(input clk, output reg q); always @(posedge clk) q <= 1; endmodule\n", "v"),
            ("entity e is port (a : in bit); end e; -- v\n", "vhd"),
            ("section .text\nglobal _start\n_start: mov eax, 1 ; asm\n", "asm"),
            ("(module (func (export \"f\") (result i32) i32.const 42)) ;; w\n", "wat"),
            ("const std = @import(\"std\");\npub fn main() void { _ = std; } // z\n", "zig"),
            ("defmodule M do\n  def hello, do: :world\nend # e\n", "ex"),
            ("let add x y = x + y // f\n", "fs"),
            ("function Get-Hello { param([string]$name); return \"hi $name\" }\n", "ps1"),
            ("param name string\nresource s 'Microsoft.Storage/storageAccounts@2021-09-01' = { name: name }\n", "bicep"),
            ("contract C { get fun greet(): String { return \"hi\"; } } // t\n", "tact"),
            (";; func\n() main() impure { return 0; }\n", "fc"),
            (";; clarity\n(define-public (greet) (ok \"hi\"))\n", "clar"),
            ("// aiken\npub fn add(x: Int, y: Int) -> Int { x + y }\n", "ak"),
            ("// ligo\nlet add = (x: int, y: int): int => x + y;\n", "ligo"),
            (";; pact\n(defun greet () \"hello\")\n", "pact"),
            ("#pragma version 6\nint 1\nreturn // teal\n", "teal"),
            ("(* scilla *)\ncontract C() transition Hello() accept end\n", "scilla"),
        ] {
            let spans = h.highlight_block(code, ext, h.current);

            let count: usize = spans.iter().map(|l| l.len()).sum();

            assert!(count > 1, "grammar for .{ext} did not tokenise ({count} spans)");
        }
    }

    /// The scopes under the first `needle` on `line` of a Lean snippet, so a
    /// test can say what a token is rather than what colour one theme gives it.
    fn lean_scope_at(h: &SyntaxHighlighter, code: &str, line: usize, needle: &str) -> String {
        let syntax = h.syntax_set.find_syntax_by_name("Lean").expect("the Lean grammar is bundled");

        let mut parse = ParseState::new(syntax);

        let mut stack = ScopeStack::new();

        for (idx, text) in LinesWithEndings::from(code).enumerate() {
            let ops = parse.parse_line(text, &h.syntax_set).expect("Lean parses");

            let at = if idx == line {
                text.find(needle).unwrap_or_else(|| panic!("{needle:?} is not on line {line}"))
            } else {
                usize::MAX
            };

            for (pos, op) in ops {
                if pos > at {
                    break;
                }

                stack.apply(&op).unwrap();
            }

            if idx == line {
                return stack.as_slice().iter().map(|s| s.build_string()).collect::<Vec<_>>().join(" ");
            }
        }

        panic!("line {line} is past the end of the snippet");
    }

    /// `'"'` is a char literal. Read as the start of a string, it ran to the
    /// next quote in the file and swapped string and code colouring for
    /// everything after it.
    #[test]
    fn lean_char_literal_can_hold_a_quote() {
        let h = SyntaxHighlighter::new();

        let code = "def q : Char := '\"'\ndef after := 42\ndef f (h' : Nat) := 'x'\n";

        assert!(lean_scope_at(&h, code, 0, "'\"'").contains("string.quoted.single"));

        assert!(lean_scope_at(&h, code, 1, "def").contains("keyword"), "the next line is code again");

        assert!(lean_scope_at(&h, code, 1, "42").contains("constant.numeric"));

        // A prime ends a name, it does not open a char literal.
        assert!(!lean_scope_at(&h, code, 2, "Nat").contains("string"));

        assert!(lean_scope_at(&h, code, 2, "'x'").contains("string.quoted.single"));
    }

    #[test]
    fn lean_block_comments_nest() {
        let h = SyntaxHighlighter::new();

        let code = "/- outer /- inner -/ still comment -/\ndef x := 1\n/-- doc /- inner -/ still doc -/\n";

        assert!(lean_scope_at(&h, code, 0, "still").contains("comment.block"));

        assert!(lean_scope_at(&h, code, 1, "def").contains("keyword"));

        assert!(lean_scope_at(&h, code, 2, "still").contains("comment.block.documentation"));
    }

    /// Tactic names are ordinary identifiers to Lean, so they are coloured
    /// only where a tactic starts, never as the binder names they often share.
    #[test]
    fn lean_tactics_are_coloured_where_a_tactic_starts() {
        let h = SyntaxHighlighter::new();

        let code = concat!(
            "example : P := by\n",
            "  obtain ⟨left, right⟩ := h\n",
            "  · exact right\n",
            "  constructor <;> simp\n",
            "theorem t : 1 = 1 := by rfl\n",
            "  all_goals try simp_all\n",
        );

        let tactic = |line: usize, needle: &str| lean_scope_at(&h, code, line, needle).contains("tactic");

        assert!(tactic(1, "obtain") && tactic(2, "exact") && tactic(3, "constructor") && tactic(3, "simp"));

        assert!(tactic(4, "rfl") && tactic(5, "try") && tactic(5, "simp_all"));

        assert!(!tactic(1, "left") && !tactic(1, "right") && !tactic(2, "right"), "binder names stay plain");

        assert!(lean_scope_at(&h, code, 4, "by").contains("keyword"));
    }

    /// A field named like a tactic sits at the start of a line too, as `left`
    /// and `right` do in `And`. So do `try` and `repeat` in do-notation.
    #[test]
    fn lean_fields_and_do_keywords_are_not_tactics() {
        let h = SyntaxHighlighter::new();

        let code = concat!(
            "structure And' (a b : Prop) : Prop where\n",
            "  left : a\n",
            "instance : Trans r r r where\n",
            "  trans := fun h₁ h₂ => h₁\n",
            "def f : IO Unit := do\n",
            "  try\n",
            "  repeat\n",
            "  repeat' simp\n",
        );

        let at = |line: usize, needle: &str| lean_scope_at(&h, code, line, needle);

        assert!(!at(1, "left").contains("tactic") && !at(3, "trans").contains("tactic"), "fields stay plain");

        assert!(at(5, "try").contains("keyword") && at(6, "repeat").contains("keyword"));

        assert!(at(7, "repeat'").contains("tactic") && at(7, "simp").contains("tactic"));
    }

    /// A subscript or a prime continues a Lean name, so `forall₂_congr` is one
    /// identifier rather than the keyword `forall`, and `exact₂'` is no tactic.
    #[test]
    fn lean_names_run_through_subscripts_and_primes() {
        let h = SyntaxHighlighter::new();

        let code = "  refine forall₂_congr fun b _ ↦ ?_\n  exact₂' (n : ℤ) : P n\n  in₀ a\n";

        let at = |line: usize, needle: &str| lean_scope_at(&h, code, line, needle);

        assert!(at(0, "refine").contains("tactic") && !at(0, "forall").contains("keyword"));

        assert!(at(0, "fun").contains("keyword"));

        assert!(!at(1, "exact").contains("tactic") && !at(2, "in").contains("keyword"));
    }

    #[test]
    fn lean_literals_are_read_whole() {
        let h = SyntaxHighlighter::new();

        let code = concat!(
            "def n := 0b1010 + 0o17 + 0xFF + 1.5e3 + 1_000\n",
            "def r := r#\"has \"quotes\" inside\"# ++ x\n",
            "def g := s!\"hi {name} and {\"}\"} done\"\n",
        );

        for needle in ["0b1010", "0o17", "0xFF", "e3", "_000"] {
            assert!(lean_scope_at(&h, code, 0, needle).contains("constant.numeric"), "{needle}");
        }

        assert!(lean_scope_at(&h, code, 1, "inside").contains("string"));

        assert!(!lean_scope_at(&h, code, 1, "++").contains("string"), "the raw string closes at \"#");

        assert!(!lean_scope_at(&h, code, 2, "name").contains("string"), "interpolated code is code");

        assert!(lean_scope_at(&h, code, 2, "done").contains("string"), "a nested string's brace does not close it");
    }

    #[test]
    fn lean_declarations_and_commands() {
        let h = SyntaxHighlighter::new();

        let code = concat!(
            "@[simp] private theorem add_zero' (n : ℕ) : n + 0 = n := sorry\n",
            "#eval Nat.rec\n",
            "noncomputable def f := 1\n",
            "axiom ax : ∀ n : ℕ, n = n\n",
        );

        let at = |line: usize, needle: &str| lean_scope_at(&h, code, line, needle);

        assert!(at(0, "@[simp]").contains("attribute-name"));

        assert!(at(0, "private").contains("storage.modifier") && at(2, "noncomputable").contains("storage.modifier"));

        for (line, needle) in [(0, "theorem"), (3, "axiom"), (3, "∀")] {
            assert!(at(line, needle).contains("keyword"), "{needle}");
        }

        assert!(at(0, "add_zero'").contains("entity.name.function"), "the declared name");

        assert!(at(0, "ℕ").contains("entity.name.type"), "ℕ is a type");

        assert!(at(0, "sorry").contains("constant.language"));

        assert!(at(1, "#eval").contains("keyword"));

        assert!(!at(1, "rec").contains("keyword"), "a name after a dot is not a keyword");
    }

    /// Mathlib writes doc comments inside attributes, and those comments hold
    /// brackets of their own. Ending the attribute at the first `]` swallowed
    /// the comment opener and left the comment's text parsed as code.
    #[test]
    fn lean_attributes_can_hold_doc_comments() {
        let h = SyntaxHighlighter::new();

        let code = concat!(
            "@[to_additive /-- `[x].sum = x` holds by\n",
            "`rfl`. -/]\n",
            "theorem prod_singleton : 1 = 1 := rfl\n",
            "attribute [simp, norm_cast] foo\n",
        );

        let at = |line: usize, needle: &str| lean_scope_at(&h, code, line, needle);

        assert!(at(0, "@[").contains("attribute-name") && at(0, "to_additive").contains("attribute-name"));

        assert!(at(0, "holds").contains("comment.block.documentation"));

        assert!(at(1, "rfl").contains("comment"), "the comment runs onto the next line");

        assert!(at(2, "theorem").contains("keyword"), "and the attribute closes after it");

        assert!(at(3, "norm_cast").contains("attribute-name") && !at(3, "foo").contains("attribute-name"));
    }

    /// The Lean grammar leans on scopes the others do not use: tactics are
    /// `support.function`, modifiers `storage.modifier`. Each must be painted
    /// by every bundled theme, or that token reads as ordinary text there.
    #[test]
    fn every_theme_paints_lean_tokens() {
        use ropey::Rope;

        let mut h = SyntaxHighlighter::new();

        let rope = Rope::from_str("private theorem foo (n : ℕ) : n = n := by\n  simp\n#eval foo\n");

        for idx in 0..h.theme_count() {
            let name = h.theme_names()[idx].to_string();

            h.set_theme(idx);

            let mut cache = HlCache::new("Lean".to_string());

            h.ensure(&mut cache, &rope, 4);

            let spans: Vec<(Style, String)> = (0..3).filter_map(|l| cache.line(l)).flatten().cloned().collect();

            let colour_of = |pred: &dyn Fn(&str) -> bool| {
                spans.iter().find(|(_, t)| pred(t)).map(|(s, _)| s.fg).expect("the token is rendered")
            };

            let plain = colour_of(&|t| t.contains(":="));

            for token in ["private", "foo", "ℕ", "simp", "#eval"] {
                assert_ne!(colour_of(&|t| t.trim() == token), plain, "{name} paints {token} as plain text");
            }
        }
    }

    #[test]
    fn lean_fences_resolve_by_either_tag() {
        let h = SyntaxHighlighter::new();

        for tag in ["lean", "lean4", "Lean4"] {
            assert_eq!(h.syntax_for_tag(tag).map(|s| s.name.as_str()), Some("Lean"), "```{tag}");
        }
    }
}

fn load_user_themes(dir: &Path, themes: &mut Vec<(String, Theme)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) != Some("tmTheme") {
            continue;
        }

        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };

        if let Ok(theme) = ThemeSet::load_from_reader(&mut Cursor::new(bytes)) {
            let name = theme.name.clone().unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("custom")
                    .to_string()
            });

            themes.push((name, theme));
        }
    }
}

/// Colors for the app's own chrome, taken from the active theme so the whole
/// screen tracks the code. Only foregrounds and solid tints are derived; the
/// terminal background is never painted.
#[derive(Clone, Copy)]
pub struct UiPalette {
    pub fg: Color,

    pub dim: Color,

    /// Hairlines: borders and rules.
    pub faint: Color,

    /// Indent guides, which run through the code and must not compete with it.
    pub guide: Color,

    /// What is active: the mode, the pane with the keyboard, a link.
    pub accent: Color,

    /// The accent's partner: folders, headings, the far end of a gradient.
    pub second: Color,

    pub ok: Color,

    pub warn: Color,

    pub err: Color,

    /// A piece of code inside prose.
    pub code: Color,

    pub selection: Color,

    /// Background for search matches other than the current one, which stands
    /// out from them in the accent colour.
    pub search_match: Color,

    /// Text on the accent colour.
    pub ink: Color,
}

/// Used where a theme has no colour of its own for the part.
const ACCENT: SynColor = SynColor { r: 97, g: 175, b: 239, a: 255 };
const OK: SynColor = SynColor { r: 152, g: 195, b: 121, a: 255 };
const WARN: SynColor = SynColor { r: 209, g: 154, b: 102, a: 255 };
const ERR: SynColor = SynColor { r: 224, g: 108, b: 117, a: 255 };

const WHITE: SynColor = SynColor { r: 255, g: 255, b: 255, a: 255 };
const BLACK: SynColor = SynColor { r: 0, g: 0, b: 0, a: 255 };

/// Contrast every chrome colour keeps against the theme's background: what
/// WCAG asks of interface parts.
const READABLE: f32 = 3.0;

impl UiPalette {
    fn of(theme: &Theme) -> Self {
        let settings = &theme.settings;

        let raw_fg = settings
            .foreground
            .unwrap_or(SynColor { r: 171, g: 178, b: 191, a: 255 });

        let bg = settings
            .background
            .unwrap_or(SynColor { r: 40, g: 44, b: 52, a: 255 });

        // Some tmThemes set a muted global foreground and rely on per-scope
        // colors for bright text; lift it to a readable floor on dark themes so
        // chrome text never sinks into the background. Light themes keep their
        // intentionally dark foreground.
        let fg = ensure_readable(raw_fg, bg);

        let selection = match settings.selection {
            Some(sel) => flatten(sel, bg),
            None => SynColor { r: 54, g: 78, b: 120, a: 255 },
        };

        let painter = Highlighter::new(theme);

        // A scope the theme says nothing about comes back as plain text.
        let plain = painter.get_default().foreground;

        let token = |scope: &&str| Scope::new(scope).ok().map(|s| painter.style_for_stack(&[s]).foreground).filter(|c| *c != plain);

        let vivid = |c: &SynColor, least: f32| hue_and_chroma(*c).1 >= least && contrast(*c, bg) >= READABLE;

        let lively = |c: &SynColor| vivid(c, 0.12);

        let hue = |c: SynColor| hue_and_chroma(c).0;

        // A cool hue, so the accent is never taken for a warning or an error,
        // and a washed-out one only when the theme has nothing stronger.
        let cool = |least: f32| {
            settings
                .caret
                .into_iter()
                .chain(["entity.name.function", "storage.type", "keyword", "constant.language", "string"].iter().filter_map(token))
                .find(|c| vivid(c, least) && (140.0..=300.0).contains(&hue(*c)))
        };

        let accent = cool(0.3).or_else(|| cool(0.12)).unwrap_or(ACCENT);

        let apart = |c: &SynColor, from: SynColor| {
            let gap = (hue(*c) - hue(from)).abs();

            gap.min(360.0 - gap) >= 35.0
        };

        let second = ["keyword", "storage.type", "constant.language", "entity.name.class", "entity.name.function", "string"]
            .iter()
            .filter_map(token)
            .find(|c| lively(c) && apart(c, accent))
            .unwrap_or_else(|| blend(accent, fg, 0.5));

        let code = ["markup.raw.inline", "string", "constant.numeric", "entity.name.class"]
            .iter()
            .filter_map(token)
            .find(|c| lively(c) && apart(c, accent) && *c != second)
            .unwrap_or(second);

        // Green, amber and red mean the same in every theme, so a theme's own
        // shade is used only when its hue says the right thing.
        let meaning = |from: f32, to: f32, scopes: &[&str], fallback: SynColor| {
            scopes
                .iter()
                .filter_map(token)
                .find(|c| lively(c) && (hue(*c) - from).rem_euclid(360.0) <= to - from)
                .unwrap_or(fallback)
        };

        let ok = meaning(75.0, 180.0, &["markup.inserted", "string"], OK);

        let warn = meaning(22.0, 65.0, &["markup.changed", "constant.numeric", "constant.language", "entity.name.class"], WARN);

        let err = meaning(330.0, 378.0, &["markup.deleted", "invalid", "entity.name.tag", "keyword"], ERR);

        let shown = |c: SynColor| syn_to_color(legible(c, bg));

        Self {
            fg: syn_to_color(fg),
            dim: syn_to_color(blend(fg, bg, 0.5)),
            faint: syn_to_color(blend(fg, bg, 0.82)),
            guide: syn_to_color(blend(fg, bg, 0.88)),
            accent: shown(accent),
            second: shown(second),
            ok: shown(ok),
            warn: shown(warn),
            err: shown(err),
            code: shown(code),
            selection: syn_to_color(selection),
            search_match: syn_to_color(blend(bg, legible(accent, bg), 0.28)),
            ink: syn_to_color(bg),
        }
    }
}

/// `a` mixed toward `b` by `t`; colours that are not RGB are left alone.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) = (a, b) else {
        return a;
    };

    let from = SynColor { r: ar, g: ag, b: ab, a: 255 };

    let to = SynColor { r: br, g: bg, b: bb, a: 255 };

    syn_to_color(blend(from, to, t.clamp(0.0, 1.0)))
}

/// Hue in degrees, and chroma in `0.0..=1.0`.
fn hue_and_chroma(c: SynColor) -> (f32, f32) {
    let (r, g, b) = (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0);

    let max = r.max(g).max(b);

    let chroma = max - r.min(g).min(b);

    if chroma == 0.0 {
        return (0.0, 0.0);
    }

    let sector = if max == r {
        ((g - b) / chroma).rem_euclid(6.0)
    } else if max == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };

    (sector * 60.0, chroma)
}

/// WCAG contrast ratio, from 1.0 (the same) to 21.0 (black on white).
fn contrast(a: SynColor, b: SynColor) -> f32 {
    let linear = |v: u8| {
        let v = v as f32 / 255.0;

        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };

    let light = |c: SynColor| 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);

    let (x, y) = (light(a), light(b));

    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c`, moved away from the background only as far as it takes to read it.
fn legible(c: SynColor, bg: SynColor) -> SynColor {
    let away = if luminance(bg) < 0.5 { WHITE } else { BLACK };

    (0..=10)
        .map(|step| blend(c, away, step as f32 / 10.0))
        .find(|c| contrast(*c, bg) >= READABLE)
        .unwrap_or(away)
}

/// Perceived luminance in `0.0..=1.0` (Rec. 601 weights).
fn luminance(c: SynColor) -> f32 {
    (0.299 * c.r as f32 + 0.587 * c.g as f32 + 0.114 * c.b as f32) / 255.0
}

/// On a dark theme, lift `fg` toward white until it clears a readability floor;
/// on a light theme, leave it (its dark foreground is correct on a light term).
fn ensure_readable(fg: SynColor, bg: SynColor) -> SynColor {
    const FLOOR: f32 = 0.6;

    let is_dark = u32::from(bg.r) + u32::from(bg.g) + u32::from(bg.b) < 384;

    let lum = luminance(fg);

    if !is_dark || lum >= FLOOR {
        return fg;
    }

    blend(fg, WHITE, (FLOOR - lum) / (1.0 - lum))
}

/// Mix `a` toward `b` by `t` (0.0 keeps `a`, 1.0 becomes `b`).
fn blend(a: SynColor, b: SynColor, t: f32) -> SynColor {
    let mix = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;

    SynColor {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: 255,
    }
}

/// Composite a translucent overlay over an opaque base into a solid color;
/// tmTheme selection colors often carry alpha meant to blend over the theme
/// background.
fn flatten(over: SynColor, base: SynColor) -> SynColor {
    let alpha = over.a as f32 / 255.0;

    let mix = |o: u8, b: u8| (o as f32 * alpha + b as f32 * (1.0 - alpha)).round() as u8;

    SynColor {
        r: mix(over.r, base.r),
        g: mix(over.g, base.g),
        b: mix(over.b, base.b),
        a: 255,
    }
}

fn syn_to_color(c: SynColor) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}
