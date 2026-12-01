# Repository Guidelines

## Workflows

There is no task runner: use the plain commands in the Development and Tests sections of `README.md`, which are what `.github/workflows/ci.yml` runs.

## Signal Handler Code

Everything the signal handler can reach lives under `sigsafe-profiler/src/linux/signal/`, under the lints in `signal/mod.rs`. Code there takes no lock, allocates nothing, makes no system call, uses no thread-local storage, and calls nothing outside that directory. `python3 scripts/check_handler_calls.py` checks the last point on release binaries; run it on Linux after changing anything the handler reaches.

## Rust Style

Rust conventions follow [fast/rust-style](https://github.com/fast/rust-style); this section and the next condense them.

- **Modules and imports**: Order module headers as `//!` docs, `use` imports (`group_imports = "StdExternalCrate"`, `imports_granularity = "Item"`), out-of-line `mod` declarations, and items. Use `<module>/mod.rs` for multi-file modules, and do not split cohesive files prematurely. Group `mod` declarations with blank lines between `pub mod`, private `mod` with immediate `pub use self::...;` re-exports, and implementation-only private `mod` (`#[cfg(test)]` last), sorted alphabetically within each group; re-export subsystem interfaces from `mod.rs` and attach `#[cfg]` gates at module boundaries when possible. Place shared `use` imports at the top of the enclosing module, while keeping a `use` local to a function, block, or `match` arm when scoping avoids trait method ambiguity, isolates heavy helper-only namespaces, or keeps imports inside a `#[cfg(...)]` or `#[test]` item without `#[cfg]`-gating header imports or adding artificial test modules. Never spell `crate::...`, `super::...`, or `self::...` inline in expressions or type signatures: import intra-crate items via `use crate::...`, avoid `use super::...` and private `use self::...`, and reserve `use super::*;` for `#[cfg(test)]` and colocated benchmark modules. Inline `std::...`, `core::...`, or `<external_crate>::...` paths are welcome whenever simpler (one-off calls, avoiding `#[cfg]`-gated imports, or disambiguating collisions such as `core::error::Error` or `jiff::Timestamp` vs. `proto::Timestamp`). Preserve original names with meaningful module or crate qualification (`io::Error`, `fs::read`, `process::Command`, `atomic::Ordering`), and avoid `use ... as ...` aliases except `use ...::Trait as _;`.
- **Visibility**: Use three visibility tiers: private by default, plain `pub` inside private ancestor module trees, and `pub(crate)` for internal fields, constructors, or helpers reachable through `pub mod` or `pub use` re-exported types. Avoid `pub(super)` and `pub(in ...)`, and never widen visibility solely for cross-module tests.
- **Types, traits, and lints**: Name items by concrete role, keep a type and its primary `impl` together (public API before private helpers), and reserve `len` and `is_empty` for collection or slice-like views. Use `new` (with `Default` when parameterless and `const fn` when trivial), `with_*` for alternative required inputs, and `*Builder` for multi-option construction. Do not prefix struct, union, or enum-variant fields with `_` to silence warnings (which obscures construction sites and bypasses stale-lint checks); keep descriptive names and add `#[expect(dead_code, reason = "...")]` on unread ownership or guard fields, while keeping `_param` for unused parameters and `let _guard = ...;` for local RAII guards. Omit `PartialEq` and `Eq` when field equality would expose internal layout or history, avoid unnecessary generic bounds on custom `Debug` impls, reserve `#[must_use = "..."]` for lazy iterators or futures, guards, non-`Result` outcome or report types whose dismissal silently loses failures or resources, and `&self` methods easily mistaken for mutators (omitting routine `#[must_use]` on getters and consuming builders), and use `#[expect(..., reason = "...")]` instead of `#[allow(...)]` except when reachability genuinely varies across feature or toolchain matrices (with an explanatory comment).
- **Control flow and errors**: Keep abstractions at signatures, cohesive types, and module boundaries; inside functions, prefer linear control flow with guard returns, explicit `match` or `if let`, and explicit `for` loops for multi-step or fallible logic over premature helpers or uncontracted defensive glue. Use `Result` (keeping failing mutations atomic when practical) for recoverable errors, empty values or `Option` for absent queries, fail-fast panics for broken invariants, and structured error context rather than string parsing.

## Documentation

- Document caller-observable contracts in `///` comments without leaking implementation details. Use noun phrases for types, third-person present-tense verbs for operations, and public API labels on intra-doc links (`` [`Codec`][crate::compress::Codec] ``).
- Include `# Errors`, `# Panics`, `# Safety`, and trailing `# Examples` (with visible imports) only when applicable, explaining simple return values in the summary or body.
- Reserve `//` comments for non-obvious invariants, `// SAFETY:` preconditions, or external quirks rather than restating code.

## Tests

The sampler only runs on Linux (x86_64, aarch64). Run tests in release (`cargo test --workspace --release`), since the handler's stack use depends on optimization.

- Exercise observable contracts through public APIs and keep `#[cfg(test)]` unit tests next to the implementation strictly for private invariants that black-box tests cannot reach.
- Every test must guard a realistic regression without mirroring literals, trivial control flow, static type guarantees, or non-contract `Debug` wording.
- Avoid test-only production hooks, and coordinate concurrent tests deterministically instead of sleeping.

## Pull Requests

Format pull request titles according to `.github/semantic.yml` and keep the description concise.
