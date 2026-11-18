//! Everything the signal handler can reach: the handler itself, the stack
//! walk, register access, the unwind table lookup, the slots and the
//! per-thread buffers. Nothing here may wait, allocate, make a system call or
//! panic once the handler runs it; `scripts/check_handler_calls.py` verifies
//! on a release binary that the handler calls nothing outside this module.
//! Parts used only in normal context (building a buffer, draining it) live
//! next to their signal-side counterparts, as in [`ring`].
//!
//! The lints below hold for all of it: no indexing that can panic, no
//! unchecked arithmetic, no `unwrap`, `expect` or `panic`.

#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used
)]

pub(crate) mod arch;
pub(crate) mod handler;
pub(crate) mod ring;
pub(crate) mod slot;
pub(crate) mod table;
pub(crate) mod walk;

/// The signal the timers raise.
pub(crate) const SIGNAL: libc::c_int = libc::SIGPROF;
