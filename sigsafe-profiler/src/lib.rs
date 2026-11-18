//! In-process sampling CPU profiler that is safe to use on a running server: it
//! cannot hang or crash the threads it samples.
//!
//! On Linux (x86_64, aarch64) each registered thread is sampled by its own
//! CPU-time timer (`timer_create` on the thread's CPU clock, signal directed at
//! the thread). The signal handler unwinds the interrupted thread with rules
//! prepared before profiling starts, reads only the interrupted thread's own
//! stack within its bounds, and writes into a per-thread buffer. It takes no
//! lock, allocates nothing and calls nothing in libc, libgcc or the dynamic
//! loader.
//!
//! See `README.md` for the full safety argument. Elsewhere
//! [`Profiler::start`] returns [`Error::Unsupported`] and
//! [`register_current_thread`] does nothing.

use std::fmt;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use linux as platform;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod unsupported;
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
use unsupported as platform;

pub mod symbolize;

/// The deepest stack recorded; deeper stacks are cut at the outermost end.
pub const MAX_FRAMES: usize = 128;

/// What to sample.
///
/// `tag` decides per sample, from the value in the thread's tag cell (see
/// [`register_current_thread_with_tag_cell`]; 0 without one): it returns the tag
/// stored with the sample, or 0 to skip the sample. Without `tag`, every sample
/// is kept with tag 0.
///
/// `tag` runs where nothing may wait: in the signal handler, which may have
/// interrupted the thread while it holds any lock. It may only compute and read
/// atomics. It must not take locks, allocate or make system
/// calls. It is `extern "C"` so that no unwinding can cross into that code.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Samples per second of thread CPU time, per thread.
    pub frequency: u32,
    pub tag: Option<extern "C" fn(cell_value: u64) -> u64>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            frequency: 99,
            tag: None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// Not Linux on x86_64 or aarch64.
    Unsupported,
    /// Another profiler of this crate is running in the process.
    AlreadyRunning,
    /// A system call needed to start failed.
    Os(&'static str, std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => write!(f, "profiling is not supported on this platform"),
            Error::AlreadyRunning => write!(f, "another profiler is running"),
            Error::Os(what, e) => write!(f, "{what} failed: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// One distinct stack and how many times it was sampled.
#[derive(Clone, Debug)]
pub struct Sample {
    pub thread_name: String,
    pub tid: i32,
    pub tag: u64,
    /// Innermost first. Frame 0 is the interrupted instruction; the others are
    /// return addresses minus one, i.e. inside the call instruction, ready for
    /// symbolization.
    pub frames: Vec<usize>,
    pub count: u64,
}

/// Counters over one profiling run.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Samples recorded.
    pub samples: u64,
    /// Signals for which `Config::tag` returned 0.
    pub skipped: u64,
    /// Samples dropped because the thread's buffer was full.
    pub dropped: u64,
    /// Samples whose stack pointer was outside the thread's stack (for
    /// example on an alternate signal stack or a coroutine stack); only the
    /// interrupted instruction is recorded.
    pub foreign_stack: u64,
    /// Samples cut at `MAX_FRAMES`.
    pub truncated: u64,
    /// Threads whose timer or alternate signal stack could not be set up, and
    /// so are not sampled.
    pub timer_failures: u64,
    /// Unwind rules built for this run.
    pub unwind_rules: u64,
    /// Memory the unwind table holds until the run ends.
    pub unwind_table_bytes: u64,
    /// How long building the unwind table took, before sampling started.
    pub unwind_table_build: Duration,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub samples: Vec<Sample>,
    pub stats: Stats,
    pub frequency: u32,
    pub duration: Duration,
}

/// Registers the calling thread for sampling. Call it once at thread start;
/// it is idempotent and the registration ends when the thread exits. A thread
/// that registers while a profiler runs is sampled from then on.
///
/// Registering alone starts no sampling: a thread gets its timer, and is
/// sampled, only while a profiler runs.
/// Calling it on a thread registered with a tag cell removes the cell, so
/// [`Config::tag`] then receives 0 for that thread.
pub fn register_current_thread() {
    platform::register_current_thread(std::ptr::null());
}

/// Like [`register_current_thread`], and gives the thread a tag cell: an atomic
/// the thread keeps up to date with what it is working on, whose value goes to
/// [`Config::tag`]. The signal handler reads it through its address, without
/// thread-local access. On a thread registered before, it only replaces the
/// tag cell.
///
/// # Safety
/// `tag_cell` must stay valid until the thread exits (a thread-local of the
/// calling thread without a destructor qualifies).
pub unsafe fn register_current_thread_with_tag_cell(tag_cell: *const AtomicU64) {
    platform::register_current_thread(tag_cell);
}

/// Builds an unwind table like [`Profiler::start`] does, frees it, and
/// returns its size as (modules, rules, bytes). For measuring what a profiling
/// run will cost. `None` elsewhere, where no table is needed.
pub fn measure_unwind_table() -> Option<(usize, usize, usize)> {
    platform::measure_table()
}

/// Whether this platform is supported.
pub const fn is_supported() -> bool {
    platform::SUPPORTED
}

/// A running profiler. At most one runs per process; drop it or call
/// [`Profiler::stop`] to end the run.
pub struct Profiler {
    inner: Option<platform::Session>,
}

impl Profiler {
    pub fn start(config: Config) -> Result<Profiler, Error> {
        Ok(Profiler {
            inner: Some(platform::Session::start(config)?),
        })
    }

    /// What was collected so far; sampling continues.
    pub fn report(&self) -> Report {
        self.inner
            .as_ref()
            .map(platform::Session::report)
            .unwrap_or_else(empty_report)
    }

    /// Stops sampling and returns what was collected.
    pub fn stop(mut self) -> Report {
        self.inner
            .take()
            .map(platform::Session::stop)
            .unwrap_or_else(empty_report)
    }
}

fn empty_report() -> Report {
    Report {
        samples: Vec::new(),
        stats: Stats::default(),
        frequency: 0,
        duration: Duration::ZERO,
    }
}

impl Drop for Profiler {
    fn drop(&mut self) {
        if let Some(session) = self.inner.take() {
            drop(session.stop());
        }
    }
}
