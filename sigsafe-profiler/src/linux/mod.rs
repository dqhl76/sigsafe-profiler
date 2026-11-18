//! Linux implementation.
//!
//! How a sample travels:
//!
//! ```text
//! per-thread CPU timer --SIGPROF--> signal::handler, on the sampled thread
//!   (timer::arm)                    and its alternate stack (alt_stack)
//!                                      | signal::walk, rules from signal::table
//!                                      |   (built by eh_frame at start)
//!                                      v
//!                                   signal::ring of that thread
//!                                      | drained every DRAIN_INTERVAL
//!                                      v
//!                                   collector thread --> Aggregate --> Report
//! ```
//!
//! Terms used in this module:
//! - *Normal context*: ordinary code, which may allocate and take locks. The
//!   signal handler is the opposite: it can interrupt any instruction of its
//!   thread, one inside `malloc` or inside the loader holding its lock
//!   included, so it must not wait for anything that code may hold.
//! - *Module*: the executable or a shared library, mapped at its own address.
//! - *CFA* (canonical frame address): the stack pointer of the caller just
//!   before its call instruction. On x86_64 `call` pushes the return address,
//!   so on entry to a function the CFA is `sp + 8`; on aarch64 `bl` puts it in
//!   the link register instead, and the CFA is `sp`. A frame's saved registers
//!   lie at fixed offsets below its CFA, and the CFA is the caller's stack
//!   pointer, so finding the CFA is what moves the walk one frame up.
//! - *Rule*: for a range of code addresses, how to compute the CFA and where
//!   the return address and the caller's frame pointer are
//!   ([`signal::table`]; [`signal::walk`] has a worked example).
//! - *Alternate signal stack*: memory a thread sets with `sigaltstack(2)`; the
//!   kernel runs a handler installed with `SA_ONSTACK` there instead of on
//!   the thread's own stack.
//! - *Slot* and *generation*: how a timer's signal finds its thread's state
//!   without thread-local storage ([`signal::slot`]).
//!
//!
//! Files: [`session`] starts and stops a run; [`registry`] registers threads,
//! [`timer`] gives them a buffer and a timer for a run, and [`alt_stack`]
//! their alternate signal stack; [`eh_frame`] builds the unwind table;
//! [`signal`] holds everything the handler can reach; [`collector`] drains
//! the buffers.

mod alt_stack;
mod collector;
mod eh_frame;
mod registry;
mod session;
mod signal;
mod timer;

pub(crate) const SUPPORTED: bool = true;

pub(crate) use registry::register_current_thread;
pub(crate) use session::measure_table;
pub(crate) use session::Session;
