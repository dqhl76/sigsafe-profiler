# sigsafe-profiler

An in-process sampling CPU profiler for Rust that is safe to use on a running
server: profiling must never hang or crash the process. See the
[crate README](sigsafe-profiler/README.md) for how it works and the safety
argument.

| Directory | Contents |
|-|-|
| [`sigsafe-profiler`](sigsafe-profiler) | The library |
| [`tests-integration`](tests-integration) | Tests that use the public API |
| [`examples`](examples) | Fault injection and measurement programs |
| [`scripts`](scripts) | `check_handler_calls.py`, which checks what the signal handler calls in a release binary |

## Development

These are the commands CI runs. Clippy and rustdoc also run for each Linux
target the host is not (`--target x86_64-unknown-linux-gnu`,
`--target aarch64-unknown-linux-gnu`), since each compiles its own half of
`signal/arch.rs`.

```sh
cargo +nightly clippy --workspace --all-targets --all-features -- -D warnings
cargo +nightly fmt --all -- --check
taplo format --check
typos
RUSTDOCFLAGS="-D warnings" cargo doc --package sigsafe-profiler --all-features --no-deps
```

Linting needs a nightly toolchain with clippy and rustfmt, the Linux targets
for nightly and stable, and [`taplo`](https://taplo.tamasfe.dev) and
[`typos`](https://github.com/crate-ci/typos).

## Tests

Tests and examples run on Linux; elsewhere only `tests-integration/tests/unsupported.rs`
runs.

```sh
cargo test --workspace --release   # release only: the handler's stack use depends on optimization
cargo run --release --package examples --example hostile_stacks   # fault injection; asserts
python3 scripts/check_handler_calls.py   # what the signal handler calls, from the disassembly
cargo run --release --package examples --example sampling_accuracy -- 99 16 4
cargo run --release --package examples --example syscall_visibility
REGISTER_FRAMES=1 cargo run --release --package examples --example unwind_while_sampling -- 20 8
cargo run --release --package examples --example attribution
cargo run --release --package examples --example alt_stack_usage
cargo run --release --package examples --example table_cost
```

`alt_stack_usage` measures how much of the alternate signal stack a sample uses
beyond the kernel's signal frame, against the 2048 bytes registration reserves for
the handler. On x86_64 (i7-10510U) the handler used 208 bytes in a release build,
216 at `opt-level = 3` with debug assertions, and 1804 at `opt-level = 0`: build
the crate optimized, also in debug builds of the program that embeds it.

`attribution` checks that CPU time is booked to the function that spent it, for
bursty work. `hostile_stacks` injects faults: a garbage frame pointer with unwind
rules that no longer match, a stack pointer moved to the heap, generated code
without rules, and recursion past `MAX_FRAMES`. `tests-integration/tests/lifecycle.rs`
checks that the handler does not allocate, threads coming and going during a run,
start/stop cycles, sampling at the very end of a stack, and the alternate-stack
requirements.

## License

Licensed under the Apache License, Version 2.0. See `LICENSE`.
