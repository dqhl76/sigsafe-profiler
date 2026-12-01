//! How much of the alternate signal stack a sample really uses, to compare with
//! the room registration reserves for the handler (`HANDLER_STACK_BYTES`, 2048
//! bytes, on top of the kernel's `AT_MINSIGSTKSZ`).
//!
//! Paints the main thread's alternate stack with a pattern, samples a busy loop
//! (recursion, memcpy, read system calls) at 999 Hz for four seconds, and finds
//! the lowest byte that changed. A run with a trivial `SA_ONSTACK` handler for
//! SIGUSR1 gives the kernel's signal frame alone; the difference is what the
//! profiler's handler uses.
//!
//! usage: alt_stack_usage

#[cfg(target_os = "linux")]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "a measurement program; its unsafe calls are plain libc calls"
)]
mod linux_only {
    use std::io::Read;
    use std::time::Duration;
    use std::time::Instant;

    const PATTERN: u8 = 0xa5;
    /// `AT_MINSIGSTKSZ`; the libc crate does not define it for every target.
    const AT_MINSIGSTKSZ: libc::c_ulong = 51;
    /// `HANDLER_STACK_BYTES` in `sigsafe-profiler/src/linux/alt_stack.rs`.
    const HANDLER_BUDGET: usize = 2048;

    fn alt_stack() -> (*mut u8, usize) {
        let mut st: libc::stack_t = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::sigaltstack(std::ptr::null(), &mut st) }, 0);
        assert_eq!(st.ss_flags & libc::SS_DISABLE, 0, "no alternate stack");
        (st.ss_sp as *mut u8, st.ss_size)
    }

    fn paint() {
        let (base, size) = alt_stack();
        unsafe { std::ptr::write_bytes(base, PATTERN, size) };
    }

    /// Bytes used, counted from the top of the alternate stack.
    fn used() -> usize {
        let (base, size) = alt_stack();
        let lowest = (0..size)
            .find(|i| unsafe { *base.add(*i) } != PATTERN)
            .unwrap_or(size);
        size - lowest
    }

    #[inline(never)]
    fn recurse(depth: u32, until: Instant, buf: &mut [u8], zero: &mut std::fs::File) -> u64 {
        if depth > 0 {
            return recurse(depth - 1, until, buf, zero) + std::hint::black_box(1);
        }
        let src = vec![7u8; 1 << 20];
        let mut dst = vec![0u8; 1 << 20];
        let mut n = 0;
        while Instant::now() < until {
            dst.copy_from_slice(std::hint::black_box(&src));
            zero.read_exact(buf).unwrap();
            n += 1;
        }
        n
    }

    extern "C" fn trivial(_: libc::c_int) {}

    pub fn main() {
        let at_minsigstksz = unsafe { libc::getauxval(AT_MINSIGSTKSZ) } as usize;
        sigsafe_profiler::register_current_thread();
        let (_, size) = alt_stack();

        // The kernel's frame alone.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = trivial as *const () as usize;
            action.sa_flags = libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()),
                0
            );
        }
        paint();
        for _ in 0..100 {
            unsafe { libc::raise(libc::SIGUSR1) };
        }
        let frame_only = used();

        // A profiling run.
        paint();
        let profiler = sigsafe_profiler::Profiler::start(sigsafe_profiler::Config {
            frequency: 999,
            tag: None,
        })
        .unwrap();
        let mut zero = std::fs::File::open("/dev/zero").unwrap();
        let mut buf = vec![0u8; 64 << 10];
        let mut iterations = 0;
        for depth in [0, 10, 100, 200] {
            let until = Instant::now() + Duration::from_secs(1);
            iterations += recurse(depth, until, &mut buf, &mut zero);
        }
        let report = profiler.stop();
        let profiled = used();

        println!(
            "alt stack {size} B, AT_MINSIGSTKSZ {at_minsigstksz} B, reserved AT_MINSIGSTKSZ+{HANDLER_BUDGET} = {} B",
            at_minsigstksz + HANDLER_BUDGET
        );
        println!("kernel frame + trivial handler: {frame_only} B");
        println!("kernel frame + profiler handler: {profiled} B");
        println!(
            "profiler handler alone: ~{} B (reserved {HANDLER_BUDGET} B)",
            profiled.saturating_sub(frame_only)
        );
        println!(
            "samples {} truncated {} iterations {iterations}",
            report.stats.samples, report.stats.truncated
        );
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    linux_only::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
