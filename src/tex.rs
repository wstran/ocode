//! TeX formulas as plain text. Unicode has most of the symbols, small raised
//! and lowered letters, and accents; what it lacks stays as typed.

use crate::abbrev;

/// How far a formula is read into its own fractions and roots.
const MAX_DEPTH: usize = 8;

/// Commands that are the name of a function, and are written as that name.
const NAMES: [&str; 33] = [
    "Pr", "arccos", "arcsin", "arctan", "arg", "choose", "cos", "cosh", "cot", "coth", "csc", "deg", "det", "dim", "exp", "gcd",
    "hom", "inf", "ker", "lcm", "lim", "liminf", "limsup", "ln", "log", "max", "min", "sec", "sin", "sinh", "sup", "tan", "tanh",
];

/// Commands whose argument is words, not mathematics: their spaces count.
const WORDS: [&str; 6] = ["text", "textrm", "textbf", "textit", "texttt", "mbox"];

/// Commands that only change how their argument looks.
const STYLES: [&str; 13] = [
    "mathrm", "mathbf", "mathit", "mathsf", "mathtt", "mathcal", "mathscr", "boldsymbol", "bm", "underbrace", "overbrace",
    "underline", "boxed",
];

const FRACTIONS: [&str; 4] = ["frac", "dfrac", "tfrac", "cfrac"];

const CHOICES: [&str; 3] = ["binom", "dbinom", "tbinom"];

/// Surroundings that say how their columns are set before anything else.
const COLUMNS: [&str; 5] = ["array", "tabular", "alignat", "alignedat", "subarray"];

/// How far to look for the end of an `[option]`: the ones there are, are short.
const MAX_OPTION: usize = 24;

/// Symbols that stand between two things, and take a space on either side.
const BETWEEN: &str = "≤≥≠≡≢≈≅∼≃∈∉∋⊂⊆⊄⊃⊇→←↔⇒⇐⇔↦≪≫∝∣∤×·∪∩±∓⊕⊗∧∨∖∘";

/// `source` as it reads in plain text: `x_i^2 \leq \frac{a+b}{2}` is
/// `xᵢ² ≤ (a+b)/2`. Lines the formula is broken into stay lines.
pub fn plain(source: &str) -> String {
    let text = read(source, 0);

    let lines = text.lines().map(|line| line.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "));

    lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The small raised (`^`) or lowered (`_`) form of a character, if it has one.
pub fn small(ch: char, which: char) -> Option<char> {
    if !ch.is_alphanumeric() && !matches!(ch, '+' | '-' | '=' | '(' | ')') {
        return None;
    }

    let mut symbol = abbrev::table().symbol(&format!("{which}{ch}"))?.chars();

    symbol.next().filter(|_| symbol.next().is_none())
}

#[derive(Default)]
struct Writer {
    out: String,

    /// Whether what follows is set off by a space.
    gap: bool,
}

impl Writer {
    fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        if std::mem::take(&mut self.gap) && !text.starts_with([' ', ',', ')']) {
            self.out.push(' ');
        }

        self.out.push_str(text);
    }

    fn push_between(&mut self, symbol: &str) {
        if !self.out.is_empty() && !self.out.ends_with([' ', '(']) {
            self.out.push(' ');
        }

        self.gap = false;

        self.out.push_str(symbol);

        self.gap = true;
    }

    fn push_symbol(&mut self, symbol: &str) {
        if symbol.chars().all(|c| BETWEEN.contains(c)) { self.push_between(symbol) } else { self.push(symbol) }
    }

    fn push_name(&mut self, name: &str) {
        self.gap |= self.out.ends_with(|c: char| c.is_alphanumeric() || c == ')');

        self.push(name);
    }
}

fn read(source: &str, depth: usize) -> String {
    let chars: Vec<char> = source.chars().collect();

    let inner = |text: &str| if depth < MAX_DEPTH { read(text, depth + 1).trim().to_string() } else { text.to_string() };

    let mut w = Writer::default();

    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];

        i += 1;

        match c {
            '\\' => i = command(&mut w, &chars, i, &inner),

            '^' | '_' if i < chars.len() => {
                let (script, end) = argument(&chars, i);

                i = end;

                let script = inner(&script);

                let shifted: Option<String> = script.chars().map(|s| small(s, c)).collect();

                match shifted.filter(|s| !s.is_empty()) {
                    Some(shifted) => w.push(&shifted),

                    None if script == "′" || script == "∘" => w.push(if script == "∘" { "°" } else { "′" }),

                    None => w.push(&format!("{c}{}", grouped(script))),
                }
            }

            '{' | '}' => {}

            '&' => w.gap = true,

            '\n' => w.push(" "),

            '\'' => w.push("′"),

            _ => w.push(c.encode_utf8(&mut [0; 4])),
        }
    }

    w.out
}

/// Write the command whose name starts at `at`; returns where it ends.
fn command(w: &mut Writer, chars: &[char], at: usize, inner: &dyn Fn(&str) -> String) -> usize {
    let end = (at..chars.len()).find(|i| !chars[*i].is_ascii_alphabetic()).unwrap_or(chars.len());

    let name: String = chars[at..end].iter().collect();

    let one = |at: usize| {
        let (group, end) = argument(chars, at);

        (inner(&group), end)
    };

    match name.as_str() {
        "" => {
            match chars.get(end) {
                Some('\\') => {
                    w.out.push('\n');

                    // `\\[2pt]` asks for more space below the line.
                    return option(chars, end + 1).map_or(end + 1, |(_, end)| end);
                }

                Some(',' | ';' | ':' | ' ') => w.push(" "),

                Some('|') => w.push("‖"),

                Some('!') | None => {}

                Some(other) => w.push(other.encode_utf8(&mut [0; 4])),
            }

            return (end + 1).min(chars.len());
        }

        "cr" => w.out.push('\n'),

        // The size of a bracket has nothing to show, and `.` is none at all.
        "left" | "right" | "middle" if chars.get(end) == Some(&'.') => return end + 1,

        "left" | "right" | "middle" | "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" => {}

        "displaystyle" | "textstyle" | "limits" | "nolimits" | "hline" => {}

        "begin" => {
            let (name, end) = argument(chars, end);

            if !COLUMNS.contains(&name.trim_end_matches('*')) {
                return end;
            }

            let end = option(chars, end).map_or(end, |(_, end)| end);

            return if chars.get(past_spaces(chars, end)) == Some(&'{') { argument(chars, end).1 } else { end };
        }

        "end" => return argument(chars, end).1,

        "quad" | "qquad" => w.push("  "),

        name if WORDS.contains(&name) => {
            let (words, end) = argument(chars, end);

            w.push(&words);

            return end;
        }

        name if STYLES.contains(&name) => {
            let (group, end) = one(end);

            w.push(&group);

            return end;
        }

        "operatorname" => {
            let (group, end) = one(end + usize::from(chars.get(end) == Some(&'*')));

            w.push_name(&group);

            return end;
        }

        "mathbb" | "mathfrak" => {
            let (group, end) = one(end);

            let letters: String = group.chars().map(|c| if name == "mathbb" { double_struck(c) } else { fraktur(c) }).collect();

            w.push(&letters);

            return end;
        }

        name if FRACTIONS.contains(&name) => {
            let (above, end) = one(end);

            let (below, end) = one(end);

            w.push(&format!("{}/{}", grouped(above), grouped(below)));

            return end;
        }

        name if CHOICES.contains(&name) => {
            let (from, end) = one(end);

            let (take, end) = one(end);

            w.push(&format!("C({from}, {take})"));

            return end;
        }

        "sqrt" => {
            let (root, end) = option(chars, end).unwrap_or((String::new(), end));

            let (group, end) = one(end);

            let sign = match root.trim() {
                "" => "√".to_string(),

                "3" => "∛".to_string(),

                "4" => "∜".to_string(),

                other => other.chars().filter_map(|c| small(c, '^')).chain(['√']).collect(),
            };

            w.push(&format!("{sign}{}", grouped(group)));

            return end;
        }

        "pmod" => {
            let (modulus, end) = one(end);

            w.push_between(&format!("(mod {modulus})"));

            return end;
        }

        "bmod" | "mod" => w.push_between("mod"),

        "not" => {
            let (symbol, end) = one(end);

            if !symbol.is_empty() {
                w.push_between(&negated(&symbol));
            }

            return end;
        }

        _ => {
            if let Some(mark) = accent(&name) {
                let (group, end) = one(end);

                // Over more than one letter it would sit on the last alone.
                w.push(&if group.chars().count() == 1 { format!("{group}{mark}") } else { group });

                return end;
            }

            if NAMES.contains(&name.as_str()) {
                w.push_name(&name);
            } else {
                match symbol(&name) {
                    Some(symbol) => w.push_symbol(symbol),

                    None => w.push(&format!("\\{name}")),
                }
            }
        }
    }

    end
}

/// The symbol a command stands for: Lean's table has most of TeX's, and these
/// are the ones it lacks or gives another meaning.
fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "dots" | "dotsc" | "dotso" => "…",

        "dotsb" | "dotsm" => "⋯",

        "equiv" => "≡",

        "iff" => "⇔",

        "implies" => "⇒",

        "lvert" | "rvert" | "vert" => "|",

        "lVert" | "rVert" | "Vert" => "‖",

        "lbrace" => "{",

        "rbrace" => "}",

        "lt" => "<",

        "gt" => ">",

        "setminus" => "∖",

        "subset" => "⊂",

        "varepsilon" => "ε",

        "varphi" => "φ",

        "colon" => ":",

        _ => return abbrev::table().symbol(name),
    })
}

/// How many arguments a command takes.
fn takes(name: &str) -> usize {
    if FRACTIONS.contains(&name) || CHOICES.contains(&name) {
        return 2;
    }

    let one = matches!(name, "sqrt" | "not" | "pmod" | "operatorname" | "mathbb" | "mathfrak" | "begin" | "end");

    usize::from(one || WORDS.contains(&name) || STYLES.contains(&name) || accent(name).is_some())
}

/// What a command takes: the `{group}` at `at`, the one character there, or the
/// command there with all that it takes itself. And where it ends.
fn argument(chars: &[char], at: usize) -> (String, usize) {
    let start = past_spaces(chars, at);

    if chars.get(start) == Some(&'{') {
        let end = group_end(chars, start);

        let inside = &chars[start + 1..end];

        return (inside.strip_suffix(&['}']).unwrap_or(inside).iter().collect(), end);
    }

    let mut end = start;

    let mut wanted = 1;

    while wanted > 0 {
        end = past_spaces(chars, end);

        wanted -= 1;

        match chars.get(end) {
            None => break,

            Some('{') => end = group_end(chars, end),

            Some('\\') => {
                let named = (end + 1..chars.len()).find(|i| !chars[*i].is_ascii_alphabetic()).unwrap_or(chars.len());

                let name: String = chars[end + 1..named].iter().collect();

                wanted += takes(&name);

                end = if name.is_empty() { (named + 1).min(chars.len()) } else { named };

                if name == "sqrt" {
                    end = option(chars, end).map_or(end, |(_, end)| end);
                }
            }

            Some(_) => end += 1,
        }
    }

    (chars[start..end].iter().collect(), end)
}

fn past_spaces(chars: &[char], at: usize) -> usize {
    (at..chars.len()).find(|i| chars[*i] != ' ').unwrap_or(chars.len())
}

/// Where the `{group}` at `at` ends: behind its closing brace, or with the
/// formula if it has none.
fn group_end(chars: &[char], at: usize) -> usize {
    let mut depth = 0;

    let mut i = at;

    while i < chars.len() {
        match chars[i] {
            // `\{` is a brace to be shown.
            '\\' => i += 1,

            '{' => depth += 1,

            '}' => depth -= 1,

            _ => {}
        }

        i += 1;

        if depth == 0 {
            return i;
        }
    }

    chars.len()
}

/// The `[option]` at `at`, if there is one, and where it ends.
fn option(chars: &[char], at: usize) -> Option<(String, usize)> {
    let rest = chars.get(at..)?;

    let close = rest.iter().take(MAX_OPTION).position(|c| *c == ']').filter(|_| rest[0] == '[')?;

    Some((rest[1..close].iter().collect(), at + close + 1))
}

/// What has several parts keeps to itself in brackets.
fn grouped(text: String) -> String {
    if text.chars().all(|c| c.is_alphanumeric() || c == '∞') { text } else { format!("({text})") }
}

fn accent(name: &str) -> Option<char> {
    Some(match name {
        "hat" | "widehat" => '\u{302}',

        "tilde" | "widetilde" => '\u{303}',

        "bar" | "overline" => '\u{304}',

        "dot" => '\u{307}',

        "ddot" => '\u{308}',

        "vec" => '\u{20d7}',

        _ => return None,
    })
}

fn negated(symbol: &str) -> String {
    match symbol {
        "=" => "≠".to_string(),

        "≡" => "≢".to_string(),

        "∈" => "∉".to_string(),

        "⊂" => "⊄".to_string(),

        "∣" | "|" => "∤".to_string(),

        "≤" => "≰".to_string(),

        "≥" => "≱".to_string(),

        "<" => "≮".to_string(),

        ">" => "≯".to_string(),

        _ => format!("{symbol}\u{338}"),
    }
}

fn double_struck(c: char) -> char {
    let mut symbol = abbrev::table().symbol(&format!("bb{c}")).unwrap_or_default().chars();

    symbol.next().filter(|_| symbol.next().is_none()).unwrap_or(c)
}

fn fraktur(c: char) -> char {
    match c {
        'C' => 'ℭ',

        'H' => 'ℌ',

        'I' => 'ℑ',

        'R' => 'ℜ',

        'Z' => 'ℨ',

        'A'..='Z' => char::from_u32(0x1d504 + (c as u32 - 'A' as u32)).unwrap_or(c),

        'a'..='z' => char::from_u32(0x1d51e + (c as u32 - 'a' as u32)).unwrap_or(c),

        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_read_as_plain_text() {
        for (source, text) in [
            ("\\alpha^2 + x_{ij} \\leq \\mathbb{F}_p", "α² + xᵢⱼ ≤ 𝔽ₚ"),
            ("\\frac{a+b}{c} \\in \\mathbb{Q}", "(a+b)/c ∈ ℚ"),
            ("A(k)\\sim k\\log k", "A(k) ∼ k log k"),
            ("1\\leq k\\leq n", "1 ≤ k ≤ n"),
            ("a\\cdot b\\times c", "a · b × c"),
            ("\\lim_{n\\to\\infty} f(n)", "lim_(n → ∞) f(n)"),
            ("\\sum_{i=1}^n i^2", "∑ᵢ₌₁ⁿ i²"),
            ("\\binom{n}{k}", "C(n, k)"),
            ("a \\equiv b \\pmod{p}", "a ≡ b (mod p)"),
            ("a \\not\\equiv 0 \\pmod p", "a ≢ 0 (mod p)"),
            ("a\\not= b", "a ≠ b"),
            ("\\sqrt{2} + \\sqrt[3]{x+1}", "√2 + ∛(x+1)"),
            ("\\left\\lvert x \\right\\rvert < \\varepsilon", "| x | < ε"),
            ("\\hat{x} + \\vec v + \\overline{ab}", "x\u{302} + v\u{20d7} + ab"),
            ("\\mathfrak{m} \\subset \\mathfrak{A}", "𝔪 ⊂ 𝔄"),
            ("\\text{if } n > 1", "if n > 1"),
            ("\\operatorname{Re} s", "Re s"),
            ("90^\\circ", "90°"),
            ("f'(x)", "f′(x)"),
            ("\\{a, b\\}", "{a, b}"),
            ("\\begin{cases} 1 & x>0 \\\\ 0 & x=0 \\end{cases}", "1 x>0\n0 x=0"),
            ("\\begin{array}{cc} a & b \\\\ c & d \\end{array}", "a b\nc d"),
            ("\\begin{array}[t]{l|r} a & b \\\\[2pt] \\hline c & d \\end{array}", "a b\nc d"),
            ("\\sqrt\\frac{1}{2} + 2^\\frac{1}{2}", "√(1/2) + 2^(1/2)"),
            ("\\frac\\sqrt[3]{x}2", "(∛x)/2"),
            ("\\hat\\mathbf{x} + \\mathbb\\mathrm{R}", "x\u{302} + ℝ"),
            ("\\sqrt{\\left\\{ a \\right.} + b", "√({ a) + b"),
            ("\\unknown{x}", "\\unknownx"),
        ] {
            assert_eq!(plain(source), text, "{source}");
        }
    }

    #[test]
    fn a_broken_formula_is_read_to_its_end() {
        for source in ["\\", "^", "_{", "\\frac{", "\\frac", "\\sqrt[", "\\sqrt[3", "\\not", "\\not\\", "{{{", "\\left.", "x^", "\\text{"] {
            let _ = plain(source);
        }

        for part in ["\\frac{", "\\not", "\\hat", "\\frac", "\\sqrt[", "\\sqrt", "^{", "^\\sqrt", "{", "\\\\["] {
            let _ = plain(&part.repeat(50_000));
        }
    }
}
