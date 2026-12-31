# Contributing to Marslight

Bug reports are welcome, above all from hardware that is not in the
[latest test record](docs/qa/2026-12-29.md). Please use the issue form, because the
decoder, codec and host version decide most problems.

## Before you write code

Open an issue first for anything larger than a fix. Marslight aims at a small
set of features that work well, so a new option needs a reason that a better
default cannot cover.

[docs/building.md](docs/building.md) lists the tools.
[ARCHITECTURE.md](ARCHITECTURE.md) explains the threads and the rules that
every change has to keep.

## Checks

These have to pass on Windows and Linux. CI runs them on both.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --no-default-features --all-targets
```

If you touch code behind a feature, also
[check that feature alone](docs/building.md#features).
If you touch `vendor`, run `bash vendor/patches/refresh.sh` and explain the
change in [VENDOR_NOTICES.md](VENDOR_NOTICES.md). If you touch scripts or
documents, run the scripts and Python tests in
[docs/testing.md](docs/testing.md#automatic-checks).

A change that people notice gets an entry under **Unreleased** in the
[changelog](CHANGELOG.md), which becomes the text of the release. The version
itself is only raised [for a release](docs/releasing.md).

Say in the pull request what you tested on which hardware, and what you could
not test. The live fixtures in [docs/testing.md](docs/testing.md) work on one
machine with a Linux Sunshine and need no second PC.

## Style

- A bug fix comes with a test that fails without it. Its name states the
  behaviour, for example `a_damaged_identity_is_reported_without_its_key`.
- Prefer a pure function and a table of cases to a mock.
- Comments say why, not what. `unsafe` needs a `SAFETY` comment that names
  the guarantee.
- Text in the interface is short and tells people what they can do. It never
  shows an error number without words.
- A saved profile from an older version must keep working.
- Avoid new dependencies. If one is worth it, say why in the pull request and
  check its licence with `cargo deny check`.
- Commit messages start with an imperative summary.

## Licence

Contributions are accepted under the [GPL, version 3 or later](LICENSE), like
the rest of the project. Do not copy code from a source whose licence does not
allow that.
