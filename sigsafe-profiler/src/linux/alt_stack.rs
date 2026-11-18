//! The alternate signal stack every sampled thread needs, so that the handler
//! can run even when the thread's own stack is nearly used up.

/// Room the handler needs on the alternate stack, on top of the kernel's
/// signal frame.
const HANDLER_STACK_BYTES: usize = 2048;
/// Size of an alternate stack this crate allocates.
const OWN_ALT_STACK_BYTES: usize = 64 * 1024;

/// The room the kernel's signal frame takes at most on this machine.
fn signal_frame_bytes() -> usize {
    // AT_MINSIGSTKSZ: 51 on all Linux architectures; the libc crate does not
    // define it for every target.
    const AT_MINSIGSTKSZ: libc::c_ulong = 51;
    // SAFETY: getauxval has no preconditions and returns 0 if unknown.
    let reported = unsafe { libc::getauxval(AT_MINSIGSTKSZ) } as usize;
    if reported == 0 {
        // Older kernels: enough for the largest x86_64 and aarch64 frames
        // of their time.
        8192
    } else {
        reported
    }
}

/// An alternate stack this crate allocated for the calling thread. Dropping
/// it, on that thread, uninstalls and frees it.
pub(crate) struct OwnAltStack {
    address: *mut libc::c_void,
    bytes: usize,
}

impl Drop for OwnAltStack {
    fn drop(&mut self) {
        // Other code (the standard library's thread exit) may have replaced or
        // disabled the stack already; then nothing uses this mapping. If it is
        // still the current one, disable it first. If a signal handler is
        // running on it (a thread exiting from a handler), or disabling fails,
        // it must stay mapped.
        // SAFETY: querying and disabling the calling thread's stack, and
        // unmapping a mapping no longer in use.
        unsafe {
            let mut current: libc::stack_t = std::mem::zeroed();
            if libc::sigaltstack(std::ptr::null(), &mut current) != 0 {
                return;
            }
            if current.ss_sp == self.address && current.ss_flags & libc::SS_DISABLE == 0 {
                if current.ss_flags & libc::SS_ONSTACK != 0 {
                    return;
                }
                let disable = libc::stack_t {
                    ss_sp: std::ptr::null_mut(),
                    ss_flags: libc::SS_DISABLE,
                    ss_size: 0,
                };
                if libc::sigaltstack(&disable, std::ptr::null_mut()) != 0 {
                    return;
                }
            }
            libc::munmap(self.address, self.bytes);
        }
    }
}

/// Makes sure the calling thread can run the handler on an alternate signal
/// stack. (`SA_ONSTACK` uses the alternate stack only on a thread that has
/// one; otherwise the handler runs on the thread's own stack, and a thread
/// that has just run out of it cannot take the signal.) One that is large
/// enough stays. A missing or smaller one is replaced
/// with one allocated here: any alternate stack serves other signal handlers
/// as well, and the standard library's is often exactly the kernel's minimum,
/// which leaves no room for a handler. Returns whether the thread can be
/// sampled, and the stack allocated if any.
pub(crate) fn ensure_alt_stack() -> (bool, Option<OwnAltStack>) {
    // SAFETY: an all-zero stack_t is valid.
    let mut current: libc::stack_t = unsafe { std::mem::zeroed() };
    // SAFETY: querying with a null new stack only writes `current`.
    if unsafe { libc::sigaltstack(std::ptr::null(), &mut current) } != 0 {
        return (false, None);
    }
    let needed = signal_frame_bytes() + HANDLER_STACK_BYTES;
    if current.ss_flags & libc::SS_DISABLE == 0 && current.ss_size >= needed {
        return (true, None);
    }
    if current.ss_flags & libc::SS_ONSTACK != 0 {
        // Registering from inside a signal handler: the stack cannot change.
        return (false, None);
    }
    let bytes = OWN_ALT_STACK_BYTES.max(needed);
    // SAFETY: an anonymous private mapping.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if address == libc::MAP_FAILED {
        return (false, None);
    }
    let stack = libc::stack_t {
        ss_sp: address,
        ss_flags: 0,
        ss_size: bytes,
    };
    // SAFETY: `stack` describes the mapping above.
    if unsafe { libc::sigaltstack(&stack, std::ptr::null_mut()) } != 0 {
        // SAFETY: the mapping above, not in use.
        unsafe { libc::munmap(address, bytes) };
        return (false, None);
    }
    (true, Some(OwnAltStack { address, bytes }))
}
