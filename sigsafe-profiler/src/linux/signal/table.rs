//! Unwind rules per code address: the immutable table the signal handler looks
//! addresses up in ([`Table::lookup`]). [`super::super::eh_frame`] builds it,
//! in normal context, before profiling starts.
//!
//! Addresses are kept as 32-bit offsets from the start of the module's code,
//! to keep a rule small; a module with more than 4 GiB of code is skipped.
//!
//! A rule covers what the handler can apply with three registers (stack
//! pointer, frame pointer, return address): the CFA is the stack or frame
//! pointer plus an offset, and the return address and the caller's frame
//! pointer are each at an offset from the CFA (or, for the return address on
//! aarch64, still in the link register; for the frame pointer, unchanged).
//! Any other rule (DWARF expressions, a CFA based on another register, a
//! register saved in another register) is recorded as a stop, so the walk
//! ends there. So does any address that no module covers: JIT code, a
//! library loaded after the table was built, garbage.

/// The CFA is the frame pointer plus `cfa_offset` (otherwise the stack
/// pointer).
pub(crate) const CFA_FROM_FP: u8 = 1;
/// The return address is in the link register (aarch64, innermost frame
/// only).
pub(crate) const RA_IN_LR: u8 = 2;
/// The caller's frame pointer equals the current one.
pub(crate) const FP_UNCHANGED: u8 = 4;
/// No usable rule: the walk ends here.
pub(crate) const STOP: u8 = 8;

/// The unwind rule from `pc_offset` up to the next rule's offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    /// Offset from the module's `start`.
    pub pc_offset: u32,
    pub cfa_offset: i32,
    /// Offset of the saved return address from the CFA.
    pub ra_offset: i16,
    /// Offset of the saved frame pointer from the CFA.
    pub fp_offset: i16,
    pub flags: u8,
}

impl Rule {
    pub fn cfa_from_fp(&self) -> bool {
        self.flags & CFA_FROM_FP != 0
    }
    pub fn ra_in_lr(&self) -> bool {
        self.flags & RA_IN_LR != 0
    }
    pub fn fp_unchanged(&self) -> bool {
        self.flags & FP_UNCHANGED != 0
    }
    pub fn is_stop(&self) -> bool {
        self.flags & STOP != 0
    }
    pub fn same_unwind(&self, other: &Rule) -> bool {
        (self.cfa_offset, self.ra_offset, self.fp_offset, self.flags)
            == (
                other.cfa_offset,
                other.ra_offset,
                other.fp_offset,
                other.flags,
            )
    }
}

#[derive(Debug)]
pub(crate) struct Module {
    pub start: u64,
    pub end: u64,
    /// Sorted by `pc_offset`, no two equal offsets.
    pub rules: Box<[Rule]>,
}

/// Unwind rules of every module that was loaded when the table was built.
#[derive(Debug, Default)]
pub(crate) struct Table {
    /// Sorted by `start`, not overlapping.
    pub modules: Box<[Module]>,
}

impl Table {
    /// The rule for `address`, or `None` where the walk must end. Signal-safe:
    /// two binary searches over immutable slices, nothing else.
    pub fn lookup(&self, address: u64) -> Option<&Rule> {
        let after = self.modules.partition_point(|m| m.start <= address);
        let module = self.modules.get(after.checked_sub(1)?)?;
        if address >= module.end {
            return None;
        }
        let offset = u32::try_from(address.checked_sub(module.start)?).ok()?;
        let after = module.rules.partition_point(|r| r.pc_offset <= offset);
        let rule = module.rules.get(after.checked_sub(1)?)?;
        (!rule.is_stop()).then_some(rule)
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn rule_count(&self) -> usize {
        self.modules.iter().map(|m| m.rules.len()).sum()
    }

    pub fn size_bytes(&self) -> usize {
        self.rule_count()
            .saturating_mul(std::mem::size_of::<Rule>())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rule(pc_offset: u32, flags: u8) -> Rule {
        Rule {
            pc_offset,
            cfa_offset: 16,
            ra_offset: -8,
            fp_offset: -16,
            flags,
        }
    }

    #[test]
    fn test_lookup_bounds_and_stops() {
        let table = Table {
            modules: vec![
                Module {
                    start: 0x1000,
                    end: 0x2000,
                    rules: vec![rule(0, 0), rule(0x100, STOP), rule(0x200, CFA_FROM_FP)]
                        .into_boxed_slice(),
                },
                Module {
                    start: 0x5000,
                    end: 0x6000,
                    rules: vec![rule(0x10, 0)].into_boxed_slice(),
                },
            ]
            .into_boxed_slice(),
        };
        assert!(table.lookup(0).is_none());
        assert!(table.lookup(0x0fff).is_none());
        assert!(!table.lookup(0x1000).unwrap().cfa_from_fp());
        assert!(table.lookup(0x10ff).is_some());
        assert!(table.lookup(0x1100).is_none(), "stop rule");
        assert!(table.lookup(0x1200).unwrap().cfa_from_fp());
        assert!(table.lookup(0x2000).is_none(), "past module end");
        assert!(table.lookup(0x5000).is_none(), "before first rule");
        assert!(table.lookup(0x5010).is_some());
        assert!(table.lookup(u64::MAX).is_none());
    }
}
