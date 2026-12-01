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

mod arch;
pub use self::arch::DWARF_FP;
pub use self::arch::DWARF_RA;
pub use self::arch::DWARF_SP;
pub use self::arch::RA_MAY_BE_IN_LR;

mod handler;
pub use self::handler::activate;
pub use self::handler::counters;
pub use self::handler::deactivate;
pub use self::handler::install;
pub use self::handler::wait_idle;

mod ring;
pub use self::ring::Entry;
pub use self::ring::Ring;

mod slot;
pub use self::slot::encode;
pub use self::slot::MAX_THREADS;
pub use self::slot::SLOTS;

mod table;
pub use self::table::Module;
pub use self::table::Rule;
pub use self::table::Table;
pub use self::table::CFA_FROM_FP;
pub use self::table::FP_UNCHANGED;
pub use self::table::RA_IN_LR;
pub use self::table::STOP;

mod walk;

/// The signal the timers raise.
pub const SIGNAL: libc::c_int = libc::SIGPROF;
