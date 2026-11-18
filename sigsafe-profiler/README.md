# sigsafe-profiler

An in-process sampling CPU profiler for Rust that is safe to use on a running
server: profiling must never hang or crash the process.

| Platform | How a sample is taken |
|-|-|
| Linux on x86_64 and aarch64 | Per-thread CPU timer and a signal handler that is async-signal-safe by construction |
| Others | `Profiler::start` returns `Error::Unsupported` |

```rust
// Once at the start of every thread that should be sampled.
sigsafe_profiler::register_current_thread();

let profiler = sigsafe_profiler::Profiler::start(Default::default())?;
// ... the work to profile ...
let report = profiler.stop();
for sample in &report.samples {
    let names: Vec<_> = sample
        .frames
        .iter()
        .map(|a| sigsafe_profiler::symbolize::name(*a))
        .collect();
    println!("{} {}: {}", sample.thread_name, sample.count, names.join(" <- "));
}
```

## Why not unwind with libgcc in a signal handler

Profilers built on `backtrace`/libgcc call the unwinder from the handler. libgcc
takes locks while it looks up unwind tables: the loader's `dl_iterate_phdr` lock
(glibc before 2.35 or libgcc before 12), and its own `object_mutex` as soon as a
JIT has registered frames with `__register_frame`. A sample that interrupts a
thread holding one of them deadlocks. The usual workaround drops samples whose
program counter is in libc or libgcc, which hides all time in `memcpy` and in
system calls, and still depends on the runtime environment.

[`unwind_while_sampling`](../examples/src/unwind_while_sampling.rs) reproduces this: threads unwind themselves
with libgcc while being sampled at 999 Hz, optionally with registered frames.

## How it works on Linux

**Trigger.** Every registered thread gets its own timer: `timer_create` on the
thread's CPU clock, signal directed at the thread (`SIGEV_THREAD_ID`), first
expiry spread over one period. Unlike `setitimer(ITIMER_PROF)`, whose single
process-wide pending signal limits a profile to about `CONFIG_HZ` samples per
second and under-samples parallel work, this has no shared limit.
[`sampling_accuracy`](../examples/src/sampling_accuracy.rs) measures it.

**Unwind table.** `Profiler::start` builds it in normal context: it copies
`.eh_frame` of every loaded module inside a `dl_iterate_phdr` callback (so no
module unloads meanwhile, and the loader lock is held only for the copy), and
converts it with gimli into sorted per-address rules. A rule says where the CFA
is (stack or frame pointer plus an offset) and where the return address and the
caller's frame pointer are relative to it. Anything else (DWARF expressions, a
CFA in another register) becomes a stop. The table is immutable during the run
and freed at the end, so nothing stays in memory between runs. For 117 MB of
code (10 MB of `.eh_frame`) it takes about 80 ms and holds 952k rules in 15 MB.

**Handler.** Looks up the rule for the program counter by binary search, applies
it, repeats. Samples go into a per-thread single-producer single-consumer ring.

**Collector.** A thread drains the rings every 10 ms and aggregates. Symbolization
happens after the run, in normal context.

## Safety argument on Linux

What the handler does not do:

- **It takes no lock and does not wait.** Shared state is atomics; a full ring
  drops the sample.
- **It allocates nothing and makes no system call,** so `errno` stays untouched.
- **It calls nothing outside `src/linux/signal/`,** except atomics helpers and
  the user's `tag` callback. [`check_handler_calls.py`](../scripts/check_handler_calls.py) verifies this on a
  release binary, from the disassembly. So it cannot touch libc, libgcc or loader state,
  and whatever such code was interrupted doing does not matter.
- **It uses no thread-local storage,** which could allocate through
  `__tls_get_addr`. A timer's signal carries the thread's slot index in
  `sigev_value`, and the thread's tag cell is reached through its address in
  that slot.
- **It cannot panic.** Lints on all of `src/linux/signal/` deny
  indexing, unchecked arithmetic, `unwrap` and `panic`, and the check above fails
  if a reachable function calls a panic entry. The compiler still emits a
  landing pad for the `extern "C"` boundary; it is dead code since `tag` is
  `extern "C"` too.

Why it cannot fault:

- **Reads stay on the interrupted thread's own stack,** between the stack pointer
  at the interruption and the top of the stack (recorded at registration), 8
  bytes at a time, aligned. That range is mapped while the thread runs. The check
  is on the address actually read, so a wrong rule or a corrupt stack yields wrong
  or missing frames and never an invalid read. If the stack pointer is outside
  the thread's stack (coroutine or alternate stack, or a stack that `stacker`,
  behind `#[recursive]`, switched to), only the program counter is recorded.
- **The walk ends:** the stack pointer must rise with every frame, and the output
  has a fixed size.
- **Code without rules ends the walk:** JIT code, libraries loaded after the table
  was built, garbage addresses.
- **The handler runs on the alternate signal stack,** so a thread about to overflow
  its stack can still take the signal. Registration verifies that the alternate
  stack can hold the kernel's signal frame and the handler, and replaces a missing
  or smaller one with its own. If that fails, the thread is not sampled.

Lifecycle:

- A signal carries its slot's generation, which changes when the thread exits, so
  a stale signal is ignored.
- Stopping clears `ACTIVE`, deletes the timers and waits for `IN_FLIGHT` to reach
  zero before freeing the rings and the table. Handlers raise `IN_FLIGHT` before
  they read `ACTIVE`, both sequentially consistent, so none can be left using them.
- The handler stays installed after a run, so a signal still pending from a deleted
  timer returns at once instead of terminating the process.
- A failing `timer_create` leaves that thread unsampled and is counted; it never
  aborts.

## Tags

`Config::tag` decides per sample whether to keep it. It receives the value of the
thread's tag cell, an atomic the thread keeps up to date with what it is working
on (`register_current_thread_with_tag_cell`). The sampling code reads the cell
through its address, so it needs no thread-local access.

## Remaining limits on Linux

- **Signals interrupt system calls.** Delivered only to threads consuming CPU, with
  `SA_RESTART`; a system call that cannot restart (`epoll_wait`, `nanosleep`, ...)
  and is running on the CPU at that moment returns `EINTR`, as with any signal-based
  profiler.
- **Only registered threads are sampled.**
- **The `tag` callback runs where nothing may wait,** and must only compute and read
  atomics.
- **Stacks cut short.** Frames in code described by DWARF expressions (some PLT
  stubs, signal trampolines) end the walk; stacks deeper than `MAX_FRAMES` keep the
  innermost frames.
- **SIGPROF is process-wide state.** Another profiler using it must not run at the
  same time.

## Tests

The fault injection, lifecycle and measurement programs are described in the
[repository README](../README.md#tests).

## Design references

No code was copied from these projects.

- [async-profiler](https://github.com/async-profiler/async-profiler): DWARF walking
  over tables prepared ahead of time, bounded reads in the handler.
- [Go runtime](https://github.com/golang/go/issues/35057): per-thread CPU timers
  after the `setitimer` sampling limit was found.
- [OpenTelemetry eBPF profiler](https://github.com/open-telemetry/opentelemetry-ebpf-profiler):
  `.eh_frame` converted to compact per-address rules.

## License

Licensed under the Apache License, Version 2.0. See `LICENSE`.
