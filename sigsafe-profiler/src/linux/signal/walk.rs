//! The stack walk that runs inside the signal handler.
//!
//! The stack grows towards lower addresses, so callers' frames lie above the
//! interrupted one. A frame on x86_64, with the frame pointer saved:
//!
//! ```text
//!  higher addresses
//!  | caller's frame        |
//!  +-----------------------+ <- CFA: the caller's sp before its `call`
//!  | return address        |    CFA - 8, pushed by `call`
//!  | caller's rbp          |    CFA - 16, pushed by `push rbp`
//!  | locals, spills, ...   |
//!  +-----------------------+ <- sp at the interruption
//!  lower addresses
//! ```
//!
//! Where the CFA is depends on how far the function has got. Illustrative
//! rules for a function `f` that keeps a frame pointer (the instruction at an
//! address has not run yet when the rule applies):
//!
//! ```text
//!  pc       next instruction   rule
//!  f+0      push rbp           CFA = sp + 8,  ra at CFA - 8, fp unchanged
//!  f+1      mov rbp, rsp       CFA = sp + 16, ra at CFA - 8, fp at CFA - 16
//!  f+4...   (body)             CFA = fp + 16, ra at CFA - 8, fp at CFA - 16
//! ```
//!
//! One step applies the rule for the current pc and yields the caller's
//! registers: its sp is the CFA, its pc is the return address, its frame
//! pointer is the saved one (or the current one, if this function never
//! changed it). The caller's pc selects the next rule, and so on up the stack.
//! `readelf --debug-dump=frames-interp` prints such rules for a binary.
//!
//! A frame is recorded as its return address minus one. The return address
//! is the instruction after the call; after a call that never returns at the
//! very end of a function, it already belongs to the next function. One byte
//! back is inside the call instruction, so both the rule lookup and the
//! symbolization see the caller.
//!
//! Safety argument:
//! - Memory is read only from the interrupted thread's own stack, between the
//!   stack pointer at the interruption and the top of the stack, 8 bytes at a
//!   time and aligned. That range is mapped for as long as the thread runs
//!   (the thread is stopped in the handler), so a read cannot fault. The walk
//!   does not start at all when the stack pointer is outside the thread's
//!   stack (alternate signal stack, coroutine stack, or a stack that
//!   `stacker::maybe_grow`, behind `#[recursive]`, switched to when the
//!   thread's own stack ran low): such a sample has the interrupted pc only.
//! - Every step moves the stack pointer strictly towards the top of the stack
//!   (the innermost frame may keep it), and the output has a fixed size, so
//!   the walk ends.
//! - Rules come from the immutable [`Table`]; nothing is allocated, locked or
//!   called. Arithmetic is checked and indexing is bounds-checked without
//!   panicking (enforced by the lints below).
//! - A wrong rule or a corrupt stack yields wrong or missing frames, never an
//!   invalid read: bounds are checked on the addresses actually read.

use super::arch::Regs;
use super::arch::{self};
use super::table::Table;

/// The interrupted thread's stack, `lo..hi`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stack {
    pub lo: u64,
    pub hi: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Walk {
    pub frames: usize,
    pub truncated: bool,
    pub foreign_stack: bool,
}

/// Writes the frames of the interrupted thread into `out`, innermost first:
/// the interrupted instruction, then each return address minus one.
pub(crate) fn walk(table: Option<&Table>, regs: Regs, stack: Stack, out: &mut [u64]) -> Walk {
    let mut walk = Walk::default();
    if !push(out, &mut walk, regs.pc) {
        return walk;
    }
    if regs.sp < stack.lo || regs.sp >= stack.hi {
        walk.foreign_stack = true;
        return walk;
    }
    let Some(table) = table else {
        return walk;
    };
    // Live frames lie between the interrupted stack pointer and the top of
    // the stack; nothing below `floor` belongs to any of them.
    let floor = regs.sp;
    let (mut sp, mut fp, mut lookup) = (regs.sp, regs.fp, regs.pc);
    let mut innermost = true;
    while let Some(rule) = table.lookup(lookup) {
        let base = if rule.cfa_from_fp() { fp } else { sp };
        let Some(cfa) = base.checked_add_signed(i64::from(rule.cfa_offset)) else {
            break;
        };
        // The CFA is the caller's stack pointer: above this frame's, and on
        // the stack. Only the innermost frame may have none of its own.
        if cfa > stack.hi || cfa < sp || (cfa == sp && !innermost) {
            break;
        }
        // `regs.lr` is the link register at the interruption: a return
        // address of the interrupted frame only. For any caller it says
        // nothing.
        let ra = if rule.ra_in_lr() {
            if !innermost {
                break;
            }
            regs.lr
        } else {
            match read(cfa, rule.ra_offset, floor, stack.hi) {
                Some(ra) => ra,
                None => break,
            }
        };
        let caller_fp = if rule.fp_unchanged() {
            fp
        } else {
            match read(cfa, rule.fp_offset, floor, stack.hi) {
                Some(fp) => fp,
                None => break,
            }
        };
        let Some(call_site) = arch::strip_pointer_auth(ra).checked_sub(1) else {
            break;
        };
        if !push(out, &mut walk, call_site) {
            break;
        }
        (sp, fp, lookup) = (cfa, caller_fp, call_site);
        innermost = false;
    }
    walk
}

fn push(out: &mut [u64], walk: &mut Walk, address: u64) -> bool {
    match out.get_mut(walk.frames) {
        Some(slot) => {
            *slot = address;
            walk.frames = walk.frames.saturating_add(1);
            true
        }
        None => {
            walk.truncated = true;
            false
        }
    }
}

/// The 8 bytes at `cfa + offset`, if they lie in `floor..hi` and are aligned.
fn read(cfa: u64, offset: i16, floor: u64, hi: u64) -> Option<u64> {
    let address = cfa.checked_add_signed(i64::from(offset))?;
    let end = address.checked_add(8)?;
    if address < floor || end > hi || address % 8 != 0 {
        return None;
    }
    // SAFETY: `address..end` lies between the interrupted stack pointer and
    // the top of the interrupted thread's stack, which is mapped while the
    // thread runs this handler.
    Some(unsafe { (address as *const u64).read_volatile() })
}
