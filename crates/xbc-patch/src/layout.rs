//! The tables a write barrier reads, and how it indexes them.
//!
//! A barrier has to run between two instructions of the title's own code,
//! so it may not change the flags (the title can test flags a store sits
//! between: `cmp`, store, `jne`) and may not branch on anything it computes.
//! It therefore only uses `lea`, `mov`, `shrx` and `shlx`, and finds both
//! the address to store at and the dirty byte to set by table lookups that
//! need no range check:
//!
//! ```text
//! slot   = ea >> 36                      (64 GiB slots; user space has 2048)
//! blocks = DELTA[slot]                   one u64 per 64 KiB block of the slot
//! delta  = blocks[(ea << 28) >> 44]      0, or writer view - title view
//! store at ea + delta
//! map    = DIRTY[slot]                   a slot's dirty bytes, or a junk map
//! map[(ea << 28) >> 40] = 1              one byte per 4 KiB page of the slot
//! ```
//!
//! A block of graphics memory has a delta that sends the store to the
//! writer view of the same memory (never guarded). Everything else (other
//! slots, and blocks the title itself made read-only) has delta 0, so a
//! patched instruction that also writes ordinary memory (a `memcpy` loop does
//! both) stores where it always did, and a store the title expects to fault
//! still faults. Other slots mark a shared junk map.
//!
//! The delta is per block rather than per slot so that the title's own page
//! protection keeps working under barriers (`title_protect`): a block the
//! title made read-only gets delta 0 until it makes it writable again.
//!
//! Line marks (`Tables::lines` not null): a store of up to 64 bytes marks
//! the 64-byte lines it wrote, then a per-page summary byte that says "this
//! page has marked lines"; the page map then only means "the whole page".
//! The order (store, lines, summary) is what the submission's order (summary,
//! lines, copy) relies on: see `xbc-watch`'s protocol test.
//!
//! ```text
//! lines   = LINES[slot];   lines[(ea << 28) >> 34] = 1    first and last byte's line
//! summary = SUMMARY[slot]; summary[(ea << 28) >> 40] = 1  first and last byte's page
//! ```

/// Bits of an address below its slot index.
pub const SLOT_SHIFT: u32 = 36;
/// Slots covering the 47-bit user address space.
pub const SLOTS: usize = 1 << (47 - SLOT_SHIFT);
/// The dirty map's unit: 4 KiB, the host's page.
pub const TRACK_SHIFT: u32 = 12;
/// The delta's unit: 64 KiB, the console's page.
pub const BLOCK_SHIFT: u32 = 16;
/// Dirty bytes per slot.
pub const TRACK_PAGES_PER_SLOT: usize = 1 << (SLOT_SHIFT - TRACK_SHIFT);
/// Deltas per slot.
pub const BLOCKS_PER_SLOT: usize = 1 << (SLOT_SHIFT - BLOCK_SHIFT);
/// The line map's unit: 64 bytes, a cache line.
pub const LINE_SHIFT: u32 = 6;
/// Line bytes per slot (1 GiB of map, touched where marked).
pub const LINES_PER_SLOT: usize = 1 << (SLOT_SHIFT - LINE_SHIFT);
/// Lines per page.
pub const LINES_PER_PAGE: usize = 1 << (TRACK_SHIFT - LINE_SHIFT);
/// Stores up to this size mark lines; larger ones mark whole pages.
pub const LINE_STORE_MAX: u32 = 64;
/// `ea << SHL >> PAGE_SHR` is the page index of `ea` within its slot,
/// `ea << SHL >> BLOCK_SHR` the block index, `>> LINE_SHR` the line.
pub const LINE_SHR: u32 = 64 - SLOT_SHIFT + LINE_SHIFT;
pub const INDEX_SHL: u32 = 64 - SLOT_SHIFT;
pub const PAGE_SHR: u32 = INDEX_SHL + TRACK_SHIFT;
pub const BLOCK_SHR: u32 = INDEX_SHL + BLOCK_SHIFT;

/// Where the barrier's tables are. Both hold `SLOTS` u64s: `delta` the
/// address of the slot's per-block deltas, `dirty` the address of the slot's
/// dirty map.
#[derive(Clone, Copy, Debug)]
pub struct Tables {
    pub delta: *const u64,
    pub dirty: *const u64,
    /// Per slot: its line map; null: no line marks, whole pages only.
    pub lines: *const u64,
    /// Per slot: its summary map (pages with marked lines).
    pub summary: *const u64,
}

// SAFETY: the slot tables are written once before any barrier runs; the
// per-block deltas are changed atomically, a u64 at a time.
unsafe impl Send for Tables {}
unsafe impl Sync for Tables {}

impl Tables {
    /// Where a store at `ea` goes, and its dirty byte: what the barrier
    /// computes, for the host's own uses of it.
    #[inline]
    pub fn resolve(&self, ea: u64) -> (u64, *mut u8) {
        let slot = (ea >> SLOT_SHIFT) as usize & (SLOTS - 1);
        // SAFETY: both tables hold SLOTS entries; each block table holds
        // BLOCKS_PER_SLOT.
        unsafe {
            let blocks = *self.delta.add(slot) as *const u64;
            let delta = std::ptr::read_volatile(blocks.add(((ea << INDEX_SHL) >> BLOCK_SHR) as usize));
            let map = *self.dirty.add(slot);
            (ea.wrapping_add(delta), (map + ((ea << INDEX_SHL) >> PAGE_SHR)) as *mut u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_are_within_the_slot() {
        let slot_base = 0x6000_0000_0000u64;
        assert_eq!(slot_base >> SLOT_SHIFT, 0x600);
        for page in [0u64, 1, 4095, 4096, (TRACK_PAGES_PER_SLOT - 1) as u64] {
            let ea = slot_base + (page << TRACK_SHIFT) + 123;
            assert_eq!((ea << INDEX_SHL) >> PAGE_SHR, page);
            assert_eq!((ea << INDEX_SHL) >> BLOCK_SHR, page >> 4);
        }
    }
}

#[cfg(test)]
mod coverage {
    use super::*;

    /// Marking a store's first and last byte marks every line (stores up to
    /// 64 bytes) and every page (up to 4 KiB) it writes, at every offset.
    #[test]
    fn first_and_last_cover_the_store() {
        let base = 0x6000_0000_0000u64 + (5 << TRACK_SHIFT);
        let unit = |ea: u64, shr: u32| (ea << INDEX_SHL) >> shr;
        for ea in base - 128..base + 4096 + 128 {
            for size in 1..=u64::from(LINE_STORE_MAX) {
                let (a, b) = (unit(ea, LINE_SHR), unit(ea + size - 1, LINE_SHR));
                assert!((ea..ea + size).all(|x| unit(x, LINE_SHR) == a || unit(x, LINE_SHR) == b), "{ea:#x}+{size}");
            }
        }
        for ea in (base - 4096..base + 4096).step_by(7) {
            for size in [65u64, 512, 2696, 4095, 4096] {
                let (a, b) = (unit(ea, PAGE_SHR), unit(ea + size - 1, PAGE_SHR));
                assert!((ea..ea + size).all(|x| unit(x, PAGE_SHR) == a || unit(x, PAGE_SHR) == b), "{ea:#x}+{size}");
            }
        }
    }
}
