//! Stress test: threads keep unwinding their own stacks with libgcc (as
//! panics, error backtraces and other profilers do) while each is sampled at
//! 999 Hz, so samples land inside libgcc and the loader. A profiler whose
//! handler calls into libgcc deadlocks here. Exits 2 on a hang.
//!
//! usage: unwind_while_sampling [seconds] [threads]
//!
//! With `REGISTER_FRAMES=1` the program first registers unwind tables with
//! libgcc as a JIT (e.g. wasmtime) does, which makes libgcc take its
//! registered-object lock on every lookup.

#[cfg(target_os = "linux")]
#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "a measurement program; its unsafe calls are plain libc calls"
)]
mod supported {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::Instant;

    #[inline(never)]
    fn deep(depth: u32, unwinds: &AtomicU64) {
        if depth > 0 {
            deep(depth - 1, unwinds);
            std::hint::black_box(depth);
        } else {
            let mut frames = 0;
            unsafe {
                backtrace::trace_unsynchronized(|_| {
                    frames += 1;
                    true
                })
            };
            std::hint::black_box(frames);
            // Keep the allocator busy too: a sampler that allocates while a thread
            // holding its lock is stopped would hang here.
            std::hint::black_box(vec![0u8; 256]);
            unwinds.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Registers the program's own `.eh_frame` with libgcc a second time, as a
    /// JIT registers the unwind tables of generated code.
    fn register_own_eh_frame() {
        extern "C" {
            fn __register_frame_info(begin: *const u8, ob: *mut u8);
        }
        unsafe extern "C" fn find_hdr(
            info: *mut libc::dl_phdr_info,
            _size: libc::size_t,
            data: *mut libc::c_void,
        ) -> libc::c_int {
            unsafe {
                let info = &*info;
                for i in 0..info.dlpi_phnum as usize {
                    let ph = &*info.dlpi_phdr.add(i);
                    if ph.p_type == libc::PT_GNU_EH_FRAME {
                        *(data as *mut usize) = info.dlpi_addr as usize + ph.p_vaddr as usize;
                        return 1;
                    }
                }
            }
            0
        }
        let mut hdr: usize = 0;
        unsafe { libc::dl_iterate_phdr(Some(find_hdr), &mut hdr as *mut usize as *mut _) };
        assert_ne!(hdr, 0, "no PT_GNU_EH_FRAME");
        let hdr = hdr as *const u8;
        // eh_frame_ptr encoded as DW_EH_PE_pcrel | DW_EH_PE_sdata4.
        assert_eq!(
            unsafe { *hdr.add(1) },
            0x1b,
            "unexpected eh_frame_ptr encoding"
        );
        let offset = unsafe { (hdr.add(4) as *const i32).read_unaligned() };
        let eh_frame = unsafe { hdr.add(4).offset(offset as isize) };
        let object = Box::leak(Box::new([0u8; 512]));
        unsafe { __register_frame_info(eh_frame, object.as_mut_ptr()) };
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let seconds: u64 = args.get(1).map_or(20, |s| s.parse().unwrap());
        let threads: usize = args.get(2).map_or(8, |s| s.parse().unwrap());
        let register = std::env::var("REGISTER_FRAMES").is_ok_and(|v| v == "1");
        if register {
            register_own_eh_frame();
        }

        let profiler = sigsafe_profiler::Profiler::start(sigsafe_profiler::Config {
            frequency: 999,
            tag: None,
        })
        .unwrap();
        let unwinds = Arc::new(AtomicU64::new(0));
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let unwinds = unwinds.clone();
                std::thread::spawn(move || {
                    sigsafe_profiler::register_current_thread();
                    while Instant::now() < deadline {
                        deep(30, &unwinds);
                    }
                })
            })
            .collect();

        let mut last = 0;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(2));
            let now = unwinds.load(Ordering::Relaxed);
            if now == last {
                println!(
                    "HANG: no unwind finished in 2 s (total {now}), register_frames={register}"
                );
                std::process::exit(2);
            }
            last = now;
        }
        handles.into_iter().for_each(|h| h.join().unwrap());
        let report = profiler.stop();
        // Samples that landed inside libgcc's unwinder or the loader.
        let mut in_unwinder = 0;
        for sample in &report.samples {
            let leaf = sigsafe_profiler::symbolize::name(sample.frames[0]);
            if leaf.contains("Unwind")
                || leaf.contains("dl_iterate_phdr")
                || leaf.contains("_dl_find_object")
                || leaf.contains("uw_")
                || leaf.contains("search_object")
                || leaf.contains("execute_cfa")
                || leaf.contains("btree")
            {
                in_unwinder += sample.count;
            }
        }
        println!(
        "ok: {} unwinds, register_frames={register}, {in_unwinder} samples inside libgcc/loader, {:?}",
        unwinds.load(Ordering::Relaxed),
        report.stats
    );
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    supported::main();
    #[cfg(not(target_os = "linux"))]
    eprintln!("this example needs Linux");
}
