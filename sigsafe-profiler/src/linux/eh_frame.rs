//! Building the unwind table ([`Table`]) from the `.eh_frame` of every loaded
//! module, before profiling starts.
//!
//! Building runs in normal context: it allocates, and it parses DWARF call
//! frame information with gimli. The result is immutable; the signal handler
//! only looks addresses up in it ([`Table::lookup`]).
//!
//! Where the information comes from: the program headers of a loaded module
//! (from `dl_iterate_phdr`) include `PT_GNU_EH_FRAME`, which locates
//! `.eh_frame_hdr`, which holds the address of `.eh_frame`. `.eh_frame` is a
//! list of CIEs (settings shared by many functions) and FDEs (one per
//! function, or per code range). An FDE holds call frame instructions that,
//! run from the function's first address, describe the frame at each later
//! address: "from here on the CFA is sp + 16, the return address is saved at
//! CFA - 8". gimli runs them and yields one row per address where something
//! changes; `readelf --debug-dump=frames-interp` prints the same rows. Each
//! row becomes one [`Rule`]. The walk module shows how rules are applied.

use gimli::BaseAddresses;
use gimli::CfaRule;
use gimli::CieOrFde;
use gimli::EhFrame;
use gimli::EhFrameHdr;
use gimli::NativeEndian;
use gimli::RegisterRule;
use gimli::UnwindContext;
use gimli::UnwindSection;

use crate::linux::signal;
use crate::linux::signal::Module;
use crate::linux::signal::Rule;
use crate::linux::signal::Table;
use crate::linux::signal::CFA_FROM_FP;
use crate::linux::signal::FP_UNCHANGED;
use crate::linux::signal::RA_IN_LR;
use crate::linux::signal::STOP;

impl Table {
    /// Builds the table for the modules loaded now.
    pub fn build() -> Table {
        let mut modules: Vec<Module> = loaded_modules().iter().filter_map(build_module).collect();
        modules.sort_by_key(|m| m.start);
        // Overlaps cannot happen between mapped images; drop any to keep the
        // lookup's invariant.
        let mut kept: Vec<Module> = Vec::with_capacity(modules.len());
        for module in modules {
            if kept.last().is_some_and(|last| module.start < last.end) {
                continue;
            }
            kept.push(module);
        }
        Table {
            modules: kept.into_boxed_slice(),
        }
    }
}

/// A loaded module's unwind information, copied out while the loader lock
/// was held.
struct Image {
    eh_frame_hdr_address: u64,
    eh_frame_address: u64,
    eh_frame: Vec<u8>,
    /// The module's executable segments, `start..end`.
    code_start: u64,
    code_end: u64,
}

/// Copies the `.eh_frame_hdr` and `.eh_frame` of every loaded module. The
/// copy happens inside the `dl_iterate_phdr` callback, so no module can be
/// unloaded while it is read, and only the copying (not the parsing) runs
/// under the loader lock.
fn loaded_modules() -> Vec<Image> {
    unsafe extern "C" fn collect(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: `data` is the `Vec<Image>` passed below, `info` is valid for
        // the duration of the callback.
        let (images, info) = unsafe { (&mut *(data as *mut Vec<Image>), &*info) };
        // SAFETY: as above.
        if let Some(image) = unsafe { copy_image(info) } {
            images.push(image);
        }
        0
    }
    let mut images: Vec<Image> = Vec::new();
    // SAFETY: the callback only touches `images` and the module's mapped
    // segments.
    unsafe { libc::dl_iterate_phdr(Some(collect), &mut images as *mut Vec<Image> as *mut _) };
    images
}

/// # Safety
/// Called from a `dl_iterate_phdr` callback with its `info`.
unsafe fn copy_image(info: &libc::dl_phdr_info) -> Option<Image> {
    if info.dlpi_phdr.is_null() {
        return None;
    }
    // SAFETY: the loader provides `dlpi_phnum` headers at `dlpi_phdr`.
    let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
    // Where the module is loaded relative to the addresses it was linked
    // for: `base + p_vaddr` is a segment's address in this process.
    let base = info.dlpi_addr;
    let hdr = headers.iter().find(|h| h.p_type == libc::PT_GNU_EH_FRAME)?;
    let code = || {
        headers
            .iter()
            .filter(|h| h.p_type == libc::PT_LOAD && h.p_flags & libc::PF_X != 0)
    };
    let code_start = base + code().map(|h| h.p_vaddr).min()?;
    let code_end = base + code().map(|h| h.p_vaddr + h.p_memsz).max()?;
    let loads: Vec<(u64, u64)> = headers
        .iter()
        .filter(|h| h.p_type == libc::PT_LOAD)
        .map(|h| (base + h.p_vaddr, base + h.p_vaddr + h.p_memsz))
        .collect();

    let eh_frame_hdr_address = base + hdr.p_vaddr;
    // SAFETY: the segment is mapped while the module is loaded.
    let eh_frame_hdr = unsafe {
        std::slice::from_raw_parts(eh_frame_hdr_address as *const u8, hdr.p_memsz as usize)
    }
    .to_vec();
    let bases = BaseAddresses::default().set_eh_frame_hdr(eh_frame_hdr_address);
    let parsed = EhFrameHdr::new(&eh_frame_hdr, NativeEndian)
        .parse(&bases, 8)
        .ok()?;
    let eh_frame_address = match parsed.eh_frame_ptr() {
        gimli::Pointer::Direct(address) => address,
        gimli::Pointer::Indirect(_) => return None,
    };
    // The section ends at its zero terminator or at the end of its segment.
    let (_, segment_end) = *loads
        .iter()
        .find(|(start, end)| (*start..*end).contains(&eh_frame_address))?;
    // SAFETY: the range lies inside a mapped PT_LOAD segment.
    let len = unsafe { eh_frame_len(eh_frame_address, segment_end) };
    // SAFETY: as above.
    let eh_frame =
        unsafe { std::slice::from_raw_parts(eh_frame_address as *const u8, len) }.to_vec();

    Some(Image {
        eh_frame_hdr_address,
        eh_frame_address,
        eh_frame,
        code_start,
        code_end,
    })
}

/// The length of the `.eh_frame` section at `start`, by walking the CIE/FDE
/// length fields up to the zero terminator, never past `limit`.
///
/// # Safety
/// `start..limit` is mapped and readable.
unsafe fn eh_frame_len(start: u64, limit: u64) -> usize {
    let mut at = start;
    while at + 4 <= limit {
        // SAFETY: `at + 4 <= limit`.
        let len = unsafe { (at as *const u32).read_unaligned() } as u64;
        if len == 0 {
            at += 4;
            break;
        }
        let next = if len == 0xffff_ffff {
            if at + 12 > limit {
                break;
            }
            // SAFETY: `at + 12 <= limit`.
            at + 12 + unsafe { ((at + 4) as *const u64).read_unaligned() }
        } else {
            at + 4 + len
        };
        if next > limit || next <= at {
            break;
        }
        at = next;
    }
    (at.min(limit) - start) as usize
}

fn build_module(image: &Image) -> Option<Module> {
    let span = image.code_end.checked_sub(image.code_start)?;
    if span > u64::from(u32::MAX) {
        return None;
    }
    let offset_of = |address: u64| -> Option<u32> {
        u32::try_from(address.checked_sub(image.code_start)?).ok()
    };
    let eh_frame = EhFrame::new(&image.eh_frame, NativeEndian);
    let bases = BaseAddresses::default()
        .set_eh_frame_hdr(image.eh_frame_hdr_address)
        .set_eh_frame(image.eh_frame_address)
        .set_text(image.code_start);
    let mut ctx = UnwindContext::new();
    let mut rules: Vec<Rule> = Vec::new();
    let mut entries = eh_frame.entries(&bases);
    while let Ok(Some(entry)) = entries.next() {
        let CieOrFde::Fde(partial) = entry else {
            continue;
        };
        let Ok(fde) =
            partial.parse(|section, bases, offset| section.cie_from_offset(bases, offset))
        else {
            continue;
        };
        // Code outside the executable segments is not ours to describe.
        let (Some(_), Some(fde_end)) = (
            offset_of(fde.initial_address()),
            offset_of(fde.end_address()),
        ) else {
            continue;
        };
        let Ok(mut table) = fde.rows(&eh_frame, &bases, &mut ctx) else {
            continue;
        };
        while let Ok(Some(row)) = table.next_row() {
            if let Some(pc_offset) = offset_of(row.start_address()) {
                rules.push(convert(row).into_rule(pc_offset));
            }
        }
        // A stop where the function ends, so a gap to the next one ends the
        // walk.
        rules.push(RuleFields::stop().into_rule(fde_end));
    }
    if rules.is_empty() {
        return None;
    }
    // By address, and at one address a real rule ahead of the stop that ended
    // the previous function (a function often starts where the previous one
    // ends). Keep the first rule per address, and only rules that change
    // something: a rule equal to the one before it adds nothing, since a
    // lookup in its range then finds the earlier one.
    rules.sort_unstable_by_key(|r| (r.pc_offset, r.is_stop()));
    rules.dedup_by_key(|r| r.pc_offset);
    rules.dedup_by(|next, prev| prev.same_unwind(next));
    rules.shrink_to_fit();
    Some(Module {
        start: image.code_start,
        end: image.code_end,
        rules: rules.into_boxed_slice(),
    })
}

#[derive(Clone, Copy)]
struct RuleFields {
    cfa_offset: i32,
    ra_offset: i16,
    fp_offset: i16,
    flags: u8,
}

impl RuleFields {
    fn stop() -> Self {
        RuleFields {
            cfa_offset: 0,
            ra_offset: 0,
            fp_offset: 0,
            flags: STOP,
        }
    }

    fn into_rule(self, pc_offset: u32) -> Rule {
        Rule {
            pc_offset,
            cfa_offset: self.cfa_offset,
            ra_offset: self.ra_offset,
            fp_offset: self.fp_offset,
            flags: self.flags,
        }
    }
}

/// One row as a rule, or a stop if the row needs anything the walk cannot do
/// with the stack pointer, the frame pointer and the return address.
fn convert<R: gimli::ReaderOffset>(row: &gimli::UnwindTableRow<R>) -> RuleFields {
    let mut flags = 0;
    let cfa_offset = match row.cfa() {
        CfaRule::RegisterAndOffset { register, offset } => {
            if *register == signal::DWARF_FP {
                flags |= CFA_FROM_FP;
            } else if *register != signal::DWARF_SP {
                return RuleFields::stop();
            }
            match i32::try_from(*offset) {
                Ok(offset) => offset,
                Err(_) => return RuleFields::stop(),
            }
        }
        CfaRule::Expression(_) => return RuleFields::stop(),
    };
    // gimli reports both "no rule" and an explicit DW_CFA_undefined as
    // Undefined. With no rule, the return address on aarch64 is still in
    // the link register; on x86_64 (which always describes where it is)
    // and for an explicitly undefined one (the outermost frame) the walk
    // must end, which the walker guarantees: it uses the link register for
    // the innermost frame only.
    let ra_offset = match row.register(signal::DWARF_RA) {
        RegisterRule::Offset(offset) => match i16::try_from(offset) {
            Ok(offset) => offset,
            Err(_) => return RuleFields::stop(),
        },
        RegisterRule::Undefined | RegisterRule::SameValue if signal::RA_MAY_BE_IN_LR => {
            flags |= RA_IN_LR;
            0
        }
        _ => return RuleFields::stop(),
    };
    let fp_offset = match row.register(signal::DWARF_FP) {
        RegisterRule::Undefined | RegisterRule::SameValue => {
            flags |= FP_UNCHANGED;
            0
        }
        RegisterRule::Offset(offset) => match i16::try_from(offset) {
            Ok(offset) => offset,
            Err(_) => return RuleFields::stop(),
        },
        _ => return RuleFields::stop(),
    };
    RuleFields {
        cfa_offset,
        ra_offset,
        fp_offset,
        flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_covers_own_code() {
        let table = Table::build();
        assert!(table.module_count() > 0);
        let here = test_build_covers_own_code as *const () as u64;
        let rule = table.lookup(here).expect("a rule for this test function");
        assert!(!rule.cfa_from_fp() || rule.cfa_offset != 0);
    }
}
