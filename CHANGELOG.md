# Changelog

What changed in each release, newest first. Versions follow
[Semantic Versioning](https://semver.org).

## 1.3.0 (2026-12-25)

### Added

- **Markdown is shown formatted.** A `.md` file opens as a page: headings,
  wrapped paragraphs, lists, tables, quotes, GitHub's alerts, footnotes and the
  HTML that READMEs are written with. Code blocks are coloured as the language
  they name. `Ctrl+P` goes to the source and back, keeping the place. Selecting,
  copying and finding work on the page, and links can be followed with the mouse
  or with `Tab` and `Enter`; `Ctrl+O` comes back.
- **Pictures inside the page**, in Ghostty and Kitty.
- **Formulas** in Markdown are written with Unicode: `$\alpha^2 \leq x_i$` reads
  as α² ≤ xᵢ.
- **Lunarpunk**, a theme of ocode's own.
- **File icons** in the tree, in terminals known to have the symbols (Ghostty,
  WezTerm).
- **Indent guides** that carry on through blank lines.
- **Prebuilt binaries** for macOS, Linux and Windows with every release.
- Settings: `markdown`, `icons` and `pictures` in `~/.config/ocode/config`.

### Changed

- The whole interface takes its colours from the theme. The blue, green, amber
  and red it used to add of its own are gone.
- A new welcome screen, rounder boxes, a file tree whose selected row spans the
  pane, and a status bar that sets the folder back and the file's name in front.
- The style picker shows each theme's colours beside its name.
- While finding, the current match stands out in the theme's accent colour.
- Building needs Rust 1.88. The dependencies already did; the manifest and the
  README said 1.85.

### Fixed

- The file tree was empty when ocode was started with a bare file name, as in
  `ocode README.md`.
- On Windows, the chosen style is remembered, and the mouse is asked for the way
  its console wants.
- Dependencies with published security advisories were updated.

## 1.2.0 (2026-10-15)

- Double-click selects a whole name, triple-click the line.
- Fixed a crash when deleting after a selection, and CRLF line breaks being cut
  in half.

## 1.1.0 (2026-10-14)

- **Lean 4**: goals of the proof at the caret, errors as you type, completion,
  go to definition, `Try this` suggestions and Lean's Unicode input, all from
  Lean's own server.
- Images and binaries say what their metadata holds, and any binary can be read
  whole in hex.
- Fenced code in Markdown is highlighted, and every language gained the colours
  its grammar leaves out.

## 1.0.8 (2026-07-25)

- The project is called `ocode`; it was `opencode` before.
- Mouse: click to place the caret, drag to select, wheel to scroll,
  `Shift`+click to extend the selection.
- `Ctrl+/` comments a line or a selection.
- Find starts from the selection and highlights every match.
- The interface follows the theme, and the status bar no longer paints a
  background.

## 1.0.7 (2026-06-03)

- Many more languages: schemas, mobile, hardware description, assembly,
  WebAssembly and more chains.

## 1.0.3 to 1.0.6 (2026-05-26)

- Grammars for TypeScript and for web3 and zero-knowledge languages.
- ocode opens on the welcome screen, and the file tree follows the folder as
  files come and go.

## 1.0.2 (2026-05-25)

- Images are shown in the terminal, and binaries in hex.

## 1.0.1 (2026-05-24)

- Select all, delete the word ahead, and `Esc` that steps back one layer at a
  time.
- Changes made to the file by other programs are picked up.

## 1.0.0 (2026-05-24)

- First release.
