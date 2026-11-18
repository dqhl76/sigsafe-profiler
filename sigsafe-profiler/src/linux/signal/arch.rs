//! Registers that the unwinder tracks, per architecture: the stack pointer,
//! the frame pointer, the return address, and (aarch64) the link register.
//!
//! Call frame information names registers by DWARF number, which differs per
//! architecture; the `DWARF_*` constants say which numbers matter here.
//! [`regs`] reads their values at the interruption from the `ucontext_t` the
//! kernel passes to the handler, where it saved the interrupted thread's
//! registers.

/// The registers of one frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Regs {
    pub pc: u64,
    pub sp: u64,
    pub fp: u64,
    /// The link register; meaningful only for the interrupted frame on
    /// aarch64, where a function that has not saved it yet keeps its return
    /// address there.
    pub lr: u64,
}

#[cfg(target_arch = "x86_64")]
mod imp {
    pub(crate) const DWARF_SP: gimli::Register = gimli::X86_64::RSP;
    pub(crate) const DWARF_FP: gimli::Register = gimli::X86_64::RBP;
    pub(crate) const DWARF_RA: gimli::Register = gimli::X86_64::RA;
    /// x86_64 pushes the return address on the stack; it is never in a
    /// register.
    pub(crate) const RA_MAY_BE_IN_LR: bool = false;

    /// # Safety
    /// `ucontext` is the third argument of an `SA_SIGINFO` signal handler.
    pub(crate) unsafe fn regs(ucontext: *const libc::c_void) -> Option<super::Regs> {
        if ucontext.is_null() {
            return None;
        }
        // SAFETY: the kernel passes a valid ucontext_t to the handler.
        let gregs = unsafe { &(*(ucontext as *const libc::ucontext_t)).uc_mcontext.gregs };
        let get = |i: libc::c_int| gregs.get(i as usize).map(|v| *v as u64);
        Some(super::Regs {
            pc: get(libc::REG_RIP)?,
            sp: get(libc::REG_RSP)?,
            fp: get(libc::REG_RBP)?,
            lr: 0,
        })
    }

    pub(crate) fn strip_pointer_auth(address: u64) -> u64 {
        address
    }
}

#[cfg(target_arch = "aarch64")]
mod imp {
    pub(crate) const DWARF_SP: gimli::Register = gimli::AArch64::SP;
    pub(crate) const DWARF_FP: gimli::Register = gimli::AArch64::X29;
    pub(crate) const DWARF_RA: gimli::Register = gimli::AArch64::X30;
    /// Until a function saves x30 (or in a leaf that never does), the return
    /// address is only in the link register.
    pub(crate) const RA_MAY_BE_IN_LR: bool = true;

    /// # Safety
    /// `ucontext` is the third argument of an `SA_SIGINFO` signal handler.
    pub(crate) unsafe fn regs(ucontext: *const libc::c_void) -> Option<super::Regs> {
        if ucontext.is_null() {
            return None;
        }
        // SAFETY: the kernel passes a valid ucontext_t to the handler.
        let mcontext = unsafe { &(*(ucontext as *const libc::ucontext_t)).uc_mcontext };
        Some(super::Regs {
            pc: mcontext.pc,
            sp: mcontext.sp,
            fp: *mcontext.regs.get(29)?,
            lr: *mcontext.regs.get(30)?,
        })
    }

    /// Clears the pointer-authentication signature (and the top-byte tag)
    /// above the 48-bit user address range. With pointer authentication, a
    /// function may sign its return address before saving it, which puts a
    /// signature into those unused high bits. A wrong result is harmless: an
    /// address outside every module ends the walk.
    pub(crate) fn strip_pointer_auth(address: u64) -> u64 {
        address & 0x0000_ffff_ffff_ffff
    }
}

pub(crate) use imp::*;
