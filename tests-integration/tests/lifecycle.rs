#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::cell::Cell;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::Mutex;
use std::time::Duration;

use sigsafe_profiler::register_current_thread;
use sigsafe_profiler::Config;
use sigsafe_profiler::Error;
use sigsafe_profiler::Profiler;

/// Counts allocations per thread, to catch one made by the signal handler.
struct CountingAlloc;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// One profiler per process: the tests run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn thread_cpu() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out-pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// Burns CPU without allocating.
#[inline(never)]
fn burn(cpu: Duration) {
    let start = thread_cpu();
    let mut x: u64 = 0;
    while thread_cpu() - start < cpu {
        for i in 0..10_000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
        }
        std::hint::black_box(x);
    }
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .unwrap()
}

fn config(frequency: u32) -> Config {
    Config {
        frequency,
        tag: None,
    }
}

#[test]
fn test_handler_does_not_allocate() {
    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    let burner = spawn_named("burner", || {
        register_current_thread();
        let before = ALLOCATIONS.with(|c| c.get());
        burn(Duration::from_millis(500));
        let after = ALLOCATIONS.with(|c| c.get());
        assert_eq!(after, before, "allocation on a thread that only burns CPU");
    });
    burner.join().unwrap();
    let report = profiler.stop();
    let samples: u64 = report
        .samples
        .iter()
        .filter(|s| s.thread_name == "burner")
        .map(|s| s.count)
        .sum();
    assert!(samples > 100, "only {samples} samples: {:?}", report.stats);
}

#[test]
fn test_unregistered_thread_is_not_sampled() {
    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    let silent = spawn_named("silent", || burn(Duration::from_millis(100)));
    let sampled = spawn_named("sampled", || {
        register_current_thread();
        burn(Duration::from_millis(100));
    });
    silent.join().unwrap();
    sampled.join().unwrap();
    let report = profiler.stop();
    assert!(report.samples.iter().all(|s| s.thread_name != "silent"));
    assert!(report.samples.iter().any(|s| s.thread_name == "sampled"));
}

thread_local! {
    static TAG_CELL: AtomicU64 = const { AtomicU64::new(0) };
}

extern "C" fn tag_from_cell(value: u64) -> u64 {
    value
}

fn register_with_tag_cell() {
    TAG_CELL.with(|cell| {
        // SAFETY: a thread-local without a destructor, valid until the thread exits.
        unsafe { sigsafe_profiler::register_current_thread_with_tag_cell(cell) };
    });
}

#[test]
fn test_tag_selects_and_labels_samples() {
    let _serial = serial();
    let profiler = Profiler::start(Config {
        frequency: 999,
        tag: Some(tag_from_cell),
    })
    .unwrap();
    let tagged = spawn_named("tagged", || {
        register_with_tag_cell();
        TAG_CELL.with(|cell| cell.store(42, Ordering::Relaxed));
        burn(Duration::from_millis(100));
    });
    let untagged = spawn_named("untagged", || {
        register_with_tag_cell();
        burn(Duration::from_millis(100));
    });
    tagged.join().unwrap();
    untagged.join().unwrap();
    let report = profiler.stop();
    assert!(report.stats.skipped > 0);
    assert!(report.samples.iter().all(|s| s.thread_name != "untagged"));
    let tagged: Vec<_> = report
        .samples
        .iter()
        .filter(|s| s.thread_name == "tagged")
        .collect();
    assert!(!tagged.is_empty());
    assert!(tagged.iter().all(|s| s.tag == 42));
}

#[test]
fn test_only_one_profiler_runs() {
    let _serial = serial();
    let profiler = Profiler::start(config(99)).unwrap();
    assert!(matches!(
        Profiler::start(config(99)),
        Err(Error::AlreadyRunning)
    ));
    drop(profiler);
    Profiler::start(config(99)).unwrap().stop();
}

#[test]
fn test_threads_come_and_go_while_sampling() {
    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    for _ in 0..40 {
        let batch: Vec<_> = (0..8)
            .map(|_| {
                spawn_named("short", || {
                    register_current_thread();
                    burn(Duration::from_millis(3));
                })
            })
            .collect();
        batch.into_iter().for_each(|h| h.join().unwrap());
    }
    let report = profiler.stop();
    let samples: u64 = report
        .samples
        .iter()
        .filter(|s| s.thread_name == "short")
        .map(|s| s.count)
        .sum();
    // Samples of exited threads are kept.
    assert!(samples > 100, "only {samples} samples: {:?}", report.stats);
}

/// Profilers start and stop while the workers keep burning CPU. In each run,
/// every worker burns 20 ms of CPU time after the run started (counted by the
/// `cycle` it sees) before the main thread stops it.
#[test]
fn test_start_stop_cycles_with_running_threads() {
    const WORKERS: usize = 4;
    let _serial = serial();
    let stop = Arc::new(AtomicBool::new(false));
    let cycle = Arc::new(AtomicU64::new(0));
    let burned = Arc::new(Barrier::new(WORKERS + 1));
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (stop, cycle, burned) = (stop.clone(), cycle.clone(), burned.clone());
            spawn_named("worker", move || {
                register_current_thread();
                let mut seen = 0;
                while !stop.load(Ordering::Acquire) {
                    let current = cycle.load(Ordering::Acquire);
                    if current == seen {
                        burn(Duration::from_millis(1));
                    } else {
                        seen = current;
                        burn(Duration::from_millis(20));
                        burned.wait();
                    }
                }
            })
        })
        .collect();
    let mut total = 0;
    for _ in 0..50 {
        let profiler = Profiler::start(config(999)).unwrap();
        cycle.fetch_add(1, Ordering::AcqRel);
        burned.wait();
        total += profiler.stop().stats.samples;
    }
    stop.store(true, Ordering::Release);
    workers.into_iter().for_each(|h| h.join().unwrap());
    assert!(total > 100, "only {total} samples");
}

#[test]
fn test_stacks_contain_the_callers() {
    #[inline(never)]
    fn outer_marker_function(cpu: Duration) {
        inner_marker_function(cpu);
        std::hint::black_box(());
    }
    #[inline(never)]
    fn inner_marker_function(cpu: Duration) {
        burn(cpu);
        std::hint::black_box(());
    }

    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    spawn_named("marked", || {
        register_current_thread();
        outer_marker_function(Duration::from_millis(300));
    })
    .join()
    .unwrap();
    let report = profiler.stop();
    let (mut samples, mut complete) = (0, 0);
    for sample in report.samples.iter().filter(|s| s.thread_name == "marked") {
        samples += sample.count;
        let names: Vec<String> = sample
            .frames
            .iter()
            .map(|a| sigsafe_profiler::symbolize::name(*a))
            .collect();
        let position = |needle: &str| names.iter().position(|n| n.contains(needle));
        if let (Some(burn), Some(inner), Some(outer)) = (
            position("burn"),
            position("inner_marker_function"),
            position("outer_marker_function"),
        ) {
            if burn < inner && inner < outer {
                complete += sample.count;
            }
        }
    }
    assert!(samples > 100, "only {samples} samples");
    assert!(
        complete * 100 >= samples * 90,
        "{complete} of {samples} samples have burn < inner < outer"
    );
}

/// A thread at the very end of its stack can still be sampled: the handler
/// runs on the alternate signal stack.
#[test]
fn test_sampling_near_the_end_of_the_stack() {
    extern "C" {
        fn pthread_getattr_np(thread: libc::pthread_t, attr: *mut libc::pthread_attr_t) -> i32;
        fn pthread_attr_getstack(
            attr: *const libc::pthread_attr_t,
            stackaddr: *mut *mut libc::c_void,
            stacksize: *mut libc::size_t,
        ) -> i32;
    }
    fn stack_lo() -> usize {
        // SAFETY: plain libc calls with valid out-pointers.
        unsafe {
            let mut attr: libc::pthread_attr_t = std::mem::zeroed();
            assert_eq!(pthread_getattr_np(libc::pthread_self(), &mut attr), 0);
            let mut addr = std::ptr::null_mut();
            let mut size = 0;
            assert_eq!(pthread_attr_getstack(&attr, &mut addr, &mut size), 0);
            libc::pthread_attr_destroy(&mut attr);
            addr as usize
        }
    }
    /// Recurses until less than a page of stack remains, then burns CPU.
    #[inline(never)]
    fn recurse_to_the_end(lo: usize, cpu: Duration) -> u64 {
        let mut pad = [0u8; 512];
        std::hint::black_box(&mut pad);
        let here = pad.as_ptr() as usize;
        let result = if here - lo < 4096 + 1024 {
            burn_no_stack(cpu);
            1
        } else {
            recurse_to_the_end(lo, cpu) + 1
        };
        std::hint::black_box(&mut pad);
        result
    }
    /// Burns CPU with no stack use of its own beyond its frame.
    #[inline(never)]
    fn burn_no_stack(cpu: Duration) {
        let start = thread_cpu();
        let mut x: u64 = 0;
        while thread_cpu() - start < cpu {
            for i in 0..100_000u64 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
            }
            std::hint::black_box(x);
        }
    }

    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    std::thread::Builder::new()
        .name("deep-stack".to_owned())
        .stack_size(256 * 1024)
        .spawn(|| {
            register_current_thread();
            let depth = recurse_to_the_end(stack_lo(), Duration::from_millis(300));
            assert!(depth > 100);
        })
        .unwrap()
        .join()
        .unwrap();
    let report = profiler.stop();
    let samples: u64 = report
        .samples
        .iter()
        .filter(|s| s.thread_name == "deep-stack")
        .map(|s| s.count)
        .sum();
    assert!(samples > 100, "only {samples} samples: {:?}", report.stats);
    assert!(report.stats.truncated > 0, "{:?}", report.stats);
}

/// A thread without an alternate stack, or with one too small for the handler,
/// gets a suitable one and is sampled.
#[test]
fn test_alternate_stack_requirements() {
    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    let without = spawn_named("no-altstack", || {
        // SAFETY: disables the calling thread's alternate stack.
        unsafe {
            let disable = libc::stack_t {
                ss_sp: std::ptr::null_mut(),
                ss_flags: libc::SS_DISABLE,
                ss_size: 0,
            };
            assert_eq!(libc::sigaltstack(&disable, std::ptr::null_mut()), 0);
        }
        register_current_thread();
        burn(Duration::from_millis(100));
    });
    let tiny = spawn_named("tiny-altstack", || {
        let mut memory = vec![0u8; 1024];
        // SAFETY: installs a (too small) alternate stack on this thread.
        unsafe {
            let stack = libc::stack_t {
                ss_sp: memory.as_mut_ptr() as *mut libc::c_void,
                ss_flags: 0,
                ss_size: memory.len(),
            };
            // The kernel may refuse a stack this small; then the thread simply
            // keeps the one it has, which also must end up sampled.
            libc::sigaltstack(&stack, std::ptr::null_mut());
        }
        register_current_thread();
        burn(Duration::from_millis(100));
        // SAFETY: restores no alternate stack before `memory` is freed.
        unsafe {
            let disable = libc::stack_t {
                ss_sp: std::ptr::null_mut(),
                ss_flags: libc::SS_DISABLE,
                ss_size: 0,
            };
            libc::sigaltstack(&disable, std::ptr::null_mut());
        }
    });
    without.join().unwrap();
    tiny.join().unwrap();
    let report = profiler.stop();
    assert!(report
        .samples
        .iter()
        .any(|s| s.thread_name == "no-altstack"));
    assert!(report
        .samples
        .iter()
        .any(|s| s.thread_name == "tiny-altstack"));
}

#[test]
fn test_report_while_sampling() {
    let _serial = serial();
    let profiler = Profiler::start(config(999)).unwrap();
    spawn_named("first", || {
        register_current_thread();
        burn(Duration::from_millis(100));
    })
    .join()
    .unwrap();
    let during = profiler.report();
    assert!(during.samples.iter().any(|s| s.thread_name == "first"));
    spawn_named("second", || {
        register_current_thread();
        burn(Duration::from_millis(100));
    })
    .join()
    .unwrap();
    let after = profiler.stop();
    assert!(after.samples.iter().any(|s| s.thread_name == "first"));
    assert!(after.samples.iter().any(|s| s.thread_name == "second"));
    assert!(after.stats.samples > during.stats.samples);
}
