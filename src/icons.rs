//! A glyph and a colour for each kind of file in the tree. The glyphs are the
//! Nerd Fonts symbols, which some terminals carry whatever font is chosen.

use ratatui::style::Color;

use crate::highlight::{mix, UiPalette};

/// Terminals that bring the symbols themselves.
const BUILT_IN: [&str; 2] = ["ghostty", "WezTerm"];

/// Whether to draw icons: as the config says (`icons = on` or `off`), else only
/// where the terminal is known to have the glyphs. Anywhere else each would be
/// an empty box.
pub fn wanted() -> bool {
    match crate::config::setting("icons").as_deref() {
        Some("on") => true,

        Some("off") => false,

        _ => std::env::var("TERM_PROGRAM").is_ok_and(|t| BUILT_IN.contains(&t.as_str())),
    }
}

pub fn folder(open: bool, pal: UiPalette) -> (char, Color) {
    (if open { '\u{f07c}' } else { '\u{f07b}' }, pal.second)
}

pub fn file(name: &str, pal: UiPalette) -> (char, Color) {
    let name = name.to_lowercase();

    let quiet = mix(pal.fg, pal.dim, 0.7);

    let stem = name.split('.').next().unwrap_or_default();

    match name.as_str() {
        "dockerfile" | "containerfile" | "compose.yml" | "compose.yaml" | "docker-compose.yml" => return ('\u{f308}', pal.accent),

        "makefile" | "justfile" | "gnumakefile" => return ('\u{e673}', quiet),

        "cargo.toml" => return ('\u{e68b}', quiet),

        _ => {}
    }

    match stem {
        "license" | "licence" | "copying" | "notice" => return ('\u{e60a}', pal.warn),

        "readme" => return ('\u{f02d}', pal.accent),

        _ => {}
    }

    if name.starts_with(".git") {
        return ('\u{e702}', pal.err);
    }

    if name.starts_with(".env") {
        return ('\u{f084}', pal.warn);
    }

    match name.rsplit_once('.').map_or("", |(_, ext)| ext) {
        "rs" => ('\u{e68b}', pal.warn),

        "md" | "mdx" | "markdown" => ('\u{e609}', pal.accent),

        "toml" => ('\u{e6b2}', quiet),

        "json" | "jsonc" | "json5" => ('\u{e60b}', pal.warn),

        "yml" | "yaml" => ('\u{e6a8}', quiet),

        "ini" | "cfg" | "conf" | "config" | "properties" | "plist" => ('\u{e615}', quiet),

        "lock" => ('\u{f023}', quiet),

        "js" | "mjs" | "cjs" => ('\u{e60c}', pal.warn),

        "ts" | "mts" | "cts" => ('\u{e628}', pal.accent),

        "jsx" | "tsx" => ('\u{e625}', pal.accent),

        "py" | "pyi" | "ipynb" => ('\u{e606}', pal.accent),

        "go" => ('\u{e627}', pal.accent),

        "c" | "h" => ('\u{e649}', pal.accent),

        "cpp" | "cc" | "cxx" | "hpp" | "hh" => ('\u{e646}', pal.accent),

        "java" => ('\u{e66d}', pal.err),

        "kt" | "kts" => ('\u{e634}', pal.second),

        "swift" => ('\u{e699}', pal.err),

        "rb" => ('\u{e605}', pal.err),

        "php" => ('\u{e608}', pal.second),

        "lua" => ('\u{e620}', pal.accent),

        "hs" => ('\u{e61f}', pal.second),

        "dart" => ('\u{e64c}', pal.accent),

        "ex" | "exs" => ('\u{e62d}', pal.second),

        "zig" => ('\u{e6a9}', pal.warn),

        "nix" => ('\u{f1105}', pal.accent),

        "jl" => ('\u{e624}', pal.second),

        // No symbol of its own, so the one its files are full of.
        "lean" => ('∀', pal.second),

        "sol" | "vy" | "yul" | "huff" => ('\u{e656}', pal.second),

        "wasm" | "wat" => ('\u{e6a1}', pal.second),

        "html" | "htm" => ('\u{e60e}', pal.err),

        "css" => ('\u{e614}', pal.accent),

        "scss" | "sass" | "less" => ('\u{e603}', pal.second),

        "vue" => ('\u{e6a0}', pal.ok),

        "svelte" => ('\u{e697}', pal.err),

        "xml" => ('\u{e619}', pal.warn),

        "sh" | "bash" | "zsh" | "fish" | "ps1" => ('\u{f120}', pal.ok),

        "sql" | "db" | "sqlite" | "sqlite3" => ('\u{f1c0}', pal.warn),

        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "icns" => ('\u{e60d}', pal.second),

        "mp3" | "wav" | "flac" | "ogg" | "m4a" => ('\u{f001}', pal.second),

        "mp4" | "mov" | "mkv" | "webm" => ('\u{f008}', pal.second),

        "zip" | "gz" | "tar" | "xz" | "zst" | "7z" | "rar" | "dmg" => ('\u{e6aa}', pal.warn),

        "pdf" => ('\u{e67d}', pal.err),

        "ttf" | "otf" | "woff" | "woff2" => ('\u{e659}', quiet),

        "key" | "pem" | "pub" | "crt" => ('\u{f084}', pal.warn),

        "txt" | "log" | "csv" | "tsv" => ('\u{f15c}', quiet),

        _ => ('\u{f15b}', quiet),
    }
}
