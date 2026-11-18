# Repository Guidelines

## Workflows

Use `cargo x` as the source of truth for repository workflows. Read `cargo x --help` and the relevant subcommand's `--help` before running build, test, lint, or formatting commands.

## Signal Handler Code

Everything the signal handler can reach lives under `sigsafe-profiler/src/linux/signal/`, under the lints in `signal/mod.rs`. Code there takes no lock, allocates nothing, makes no system call, uses no thread-local storage, and calls nothing outside that directory. `cargo x check-calls` checks the last point on release binaries; run it on Linux after changing anything the handler reaches.

## Tests

The sampler only runs on Linux (x86_64, aarch64). Run tests in release (`cargo x test` does), since the handler's stack use depends on optimization.

## Pull Requests

Format pull request titles according to `.github/semantic.yml` and keep the description concise.
