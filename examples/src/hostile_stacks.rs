//! Fault injection: threads run code whose state disagrees with its unwind
//! information, while sampled at 999 Hz. The process must survive and the
//! samples must be cut short, never read outside the stack.
//!
//! usage: hostile_stacks [loop_iterations]
//!
//! - `garbage-fp`: saves registers with an untracked push and puts a garbage
//!   value in the frame pointer, so the unwind rule reads the wrong slots;
//! - `pivot`: moves the stack pointer to a heap buffer (outside the thread's
//!   stack), as coroutine or alternate stacks do;
//! - `jit`: spins in generated code that no module covers;
//! - `deep`: recursion deeper than `MAX_FRAMES`.

#![allow(clippy::undocumented_unsafe_blocks)]

#[cfg(target_os = "linux")]
mod supported {
    use std::sync::mpsc;

    const GARBAGE: u64 = 0xdead_beef_0bad_f00d;

    #[cfg(target_arch = "x86_64")]
    #[inline(never)]
    fn garbage_fp(iterations: u64) {
        // SAFETY: rbp is saved and restored; the loop only counts down.
        unsafe {
            std::arch::asm!(
                "push rbp",
                "mov rbp, {garbage}",
                "2:",
                "dec {n}",
                "jnz 2b",
                "pop rbp",
                garbage = in(reg) GARBAGE,
                n = inout(reg) iterations => _,
            )
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(never)]
    fn garbage_fp(iterations: u64) {
        // SAFETY: x29/x30 are saved and restored; the loop only counts down.
        unsafe {
            std::arch::asm!(
                "stp x29, x30, [sp, #-16]!",
                "mov x29, {garbage}",
                "mov x30, {garbage}",
                "2:",
                "subs {n}, {n}, #1",
                "b.ne 2b",
                "ldp x29, x30, [sp], #16",
                garbage = in(reg) GARBAGE,
                n = inout(reg) iterations => _,
            )
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(never)]
    fn pivot(iterations: u64, fake_stack_top: u64) {
        // SAFETY: the stack pointer is restored before returning; signals that
        // arrive meanwhile get their frame on the (large) fake stack.
        unsafe {
            std::arch::asm!(
                "mov {saved}, rsp",
                "mov rsp, {fake}",
                "2:",
                "dec {n}",
                "jnz 2b",
                "mov rsp, {saved}",
                saved = out(reg) _,
                fake = in(reg) fake_stack_top,
                n = inout(reg) iterations => _,
            )
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline(never)]
    fn pivot(iterations: u64, fake_stack_top: u64) {
        // SAFETY: as above.
        unsafe {
            std::arch::asm!(
                "mov {saved}, sp",
                "mov sp, {fake}",
                "2:",
                "subs {n}, {n}, #1",
                "b.ne 2b",
                "mov sp, {saved}",
                saved = out(reg) _,
                fake = in(reg) fake_stack_top,
                n = inout(reg) iterations => _,
            )
        }
    }

    /// `fn(n)` that counts n down to zero, as machine code.
    #[cfg(target_arch = "x86_64")]
    const JIT_LOOP: &[u8] = &[0x48, 0xff, 0xcf, 0x75, 0xfb, 0xc3]; // dec rdi; jnz -5; ret

    #[cfg(target_arch = "aarch64")]
    const JIT_LOOP: &[u8] = &[
        0x00, 0x04, 0x00, 0xf1, // subs x0, x0, #1
        0xe1, 0xff, 0xff, 0x54, // b.ne -4
        0xc0, 0x03, 0x5f, 0xd6, // ret
    ];

    #[inline(never)]
    fn jit(iterations: u64) {
        extern "C" {
            fn __clear_cache(begin: *mut libc::c_char, end: *mut libc::c_char);
        }
        // SAFETY: an anonymous private mapping, made executable after the copy.
        unsafe {
            let page = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(page, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(JIT_LOOP.as_ptr(), page as *mut u8, JIT_LOOP.len());
            assert_eq!(
                libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC),
                0
            );
            let start = page as *mut libc::c_char;
            __clear_cache(start, start.add(JIT_LOOP.len()));
            let f: extern "C" fn(u64) = std::mem::transmute(page);
            f(iterations);
            libc::munmap(page, 4096);
        }
    }

    #[inline(never)]
    fn deep(depth: u32, iterations: u64) {
        if depth == 0 {
            let mut x: u64 = 0;
            for i in 0..iterations {
                x = x.wrapping_mul(31).wrapping_add(i);
            }
            std::hint::black_box(x);
        } else {
            deep(depth - 1, iterations);
            std::hint::black_box(depth);
        }
    }

    pub fn main() {
        let iterations: u64 = std::env::args()
            .nth(1)
            .map_or(3_000_000_000, |s| s.parse().unwrap());
        let profiler = sigsafe_profiler::Profiler::start(sigsafe_profiler::Config {
            frequency: 999,
            tag: None,
        })
        .unwrap();

        let (tx, rx) = mpsc::channel::<&'static str>();
        let spawn = |name: &'static str, work: Box<dyn FnOnce() + Send>| {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || {
                    sigsafe_profiler::register_current_thread();
                    work();
                    tx.send(name).unwrap();
                })
                .unwrap();
        };
        spawn("garbage-fp", Box::new(move || garbage_fp(iterations)));
        spawn(
            "pivot",
            Box::new(move || {
                let mut fake = vec![0u64; 1 << 15]; // 256 KiB
                let top = (fake.as_mut_ptr() as u64 + (fake.len() as u64 - 16) * 8) & !15;
                pivot(iterations, top);
                std::hint::black_box(&mut fake);
            }),
        );
        spawn("jit", Box::new(move || jit(iterations)));
        spawn("deep", Box::new(move || deep(300, iterations / 2)));
        for _ in 0..4 {
            println!("finished: {}", rx.recv().unwrap());
        }
        let report = profiler.stop();
        println!("{:?}", report.stats);
        for name in ["garbage-fp", "pivot", "jit", "deep"] {
            let samples: Vec<_> = report
                .samples
                .iter()
                .filter(|s| s.thread_name == name)
                .collect();
            let count: u64 = samples.iter().map(|s| s.count).sum();
            let max_depth = samples.iter().map(|s| s.frames.len()).max().unwrap_or(0);
            println!("{name:<11} samples {count:6}  max depth {max_depth:3}");
        }
        assert!(
            report.stats.foreign_stack > 0,
            "pivot samples must be marked"
        );
        assert!(report.stats.truncated > 0, "deep samples must be truncated");
        println!("ok: survived");
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    supported::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
