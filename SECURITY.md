# Security

`ocode` opens files that nobody has checked: source, Markdown, pictures and
binaries from anywhere. It is meant to be safe to point at any of them, so these
are bugs worth reporting in private:

- a file that makes `ocode` run a program, or write or send anything, without
  being told to;
- a file that gets escape codes of its own through to the terminal;
- a file that crashes it, or keeps it busy or eating memory without end.

Please report them through GitHub's
[private vulnerability reporting](https://github.com/wstran/ocode/security/advisories/new)
and not in a public issue. Say which version (`ocode --version`), system and
terminal you use, and attach a file that shows the problem if you can.

Fixes go into the next release. Only the latest release is supported.

The binaries on the
[releases page](https://github.com/wstran/ocode/releases) are built by GitHub
Actions from the tagged source. You can check that a download is one of them:

```sh
gh attestation verify ocode-aarch64-apple-darwin.tar.gz --repo wstran/ocode
```
