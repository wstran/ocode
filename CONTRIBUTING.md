# Contributing

Bug reports, fixes, themes, grammars and ideas are all welcome. For anything
larger than a fix, open an issue first, so that nobody writes something twice or
writes something that does not fit: `ocode` is meant to stay small, fast and
quiet.

## Building

You need Rust 1.88 or newer and nothing else: every dependency is pure Rust.

```sh
git clone https://github.com/wstran/ocode
cd ocode
cargo run --release -- README.md
```

Two checks have to pass. CI runs both on macOS, Linux and Windows, the lints
with the oldest Rust that `Cargo.toml` promises and the tests with the newest:

```sh
cargo clippy --bin ocode --tests -- -D warnings
cargo test --bin ocode
```

## Code

- **Do not run `cargo fmt`.** The code is formatted by hand, with a blank line
  between statements, and rustfmt would rewrite all of it. Match what is around
  your change.
- Say why, not what. Names and small functions tell what the code does; a
  comment is for the reason that cannot be read from it.
- A fix comes with a test that fails without it.
- `ocode` opens files nobody has checked. Whatever reads them must stop in good
  time and never panic, however broken the input is.
- It sits at about 0% CPU when nothing happens. Nothing may wake it without a
  reason.
- A new dependency needs a good reason, and must be pure Rust.

## Commits

One change per commit, with a plain subject in the imperative: "Fix a crash when
deleting after a selection". Say in the body what was wrong or missing, if the
subject does not.

## Adding a theme or a grammar

Themes are `.tmTheme` files in `assets/themes`, listed in `BUNDLED` in
`src/highlight.rs`. Grammars are `.sublime-syntax` files in `assets/syntaxes`,
listed in `BUNDLED_SYNTAXES` there. Both need:

- a licence that allows redistribution, and an entry in the `NOTICE` file beside
  them that says where they come from;
- for a grammar, a line of the language in the test that checks each one is
  picked by its file extension and colours something.

You can also use either without touching the source: see
[Config](README.md#config).

## Pictures

The pictures in the README are the program itself, typed into and photographed.
After a change to how it looks, take them again. It needs Docker and installs
nothing:

```sh
docker build -t ocode-pictures -f tools/pictures/Dockerfile .
docker run --rm -v "$PWD/docs:/out" ocode-pictures
```

## Releasing

For maintainers:

1. Describe the release in `CHANGELOG.md`.
2. Set the version in `Cargo.toml`, run `cargo check` so that `Cargo.lock`
   follows, and commit both as `Release vX.Y.Z`.
3. Tag that commit `vX.Y.Z` and push it with the tag. The release workflow builds
   every binary, checks that the tag and the version agree, and publishes them
   with the notes from the changelog.
4. Update the version and the checksums in
   [homebrew-tap](https://github.com/wstran/homebrew-tap); they are listed in the
   release's `SHA256SUMS`.
