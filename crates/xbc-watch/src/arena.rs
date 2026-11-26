//! Where graphics memory lives, and the "GPU's copy" of it.
//!
//! All graphics memory is mapped inside one 64 GiB slot of address space
//! (the title view), so a barrier finds it by the slot index alone (see
//! `xbc_patch::layout`). In patch mode every view is mapped a second time at
//! the same offset in the next slot (the writer view), which is never
//! guarded: barriers store there. Memory is a pagefile-backed section per
//! allocation, so it can be mapped again elsewhere in the slot (an alias,
//! as a title maps physical pages into several heaps) or mapped tile by
//! tile into a reservation and remapped (tiled resources), except in
//! write-watch mode, which only works on private memory.
//!
//! Every 64 KiB block of the slot that is mapped knows which physical block
//! it shows (`phys_of`); a physical block knows every block that shows it
//! (`views`). The shadow is the GPU's copy: one buffer indexed by physical
//! block, which a submission brings up to date and a verification compares.
//! Indexing it by physical block is what makes remapping free for the GPU's
//! copy, as remapping a page table is for a GPU.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, RwLock};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_COMMIT, MEM_RESERVE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile,
    VirtualAlloc,
};
use windows_sys::Win32::System::SystemServices::MEM_WRITE_WATCH;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use xbc_patch::layout::SLOT_SHIFT;

pub const BLOCK_SHIFT: u32 = 16;
pub const BLOCK: usize = 1 << BLOCK_SHIFT;
pub const PAGE_SHIFT: u32 = 12;
pub const PAGE: usize = 1 << PAGE_SHIFT;
pub const PAGES_PER_BLOCK: usize = BLOCK / PAGE;

/// The title view's slot and the writer view's.
pub const TITLE_SLOT: u64 = 0x600;
pub const WRITER_SLOT: u64 = 0x601;
pub const TITLE_BASE: u64 = TITLE_SLOT << SLOT_SHIFT;
pub const WRITER_BASE: u64 = WRITER_SLOT << SLOT_SHIFT;
pub const WRITER_DELTA: u64 = WRITER_BASE - TITLE_BASE;
pub const SLOT_BYTES: u64 = 1 << SLOT_SHIFT;
pub const SLOT_BLOCKS: usize = (SLOT_BYTES >> BLOCK_SHIFT) as usize;
const NO_PHYS: u32 = u32::MAX;
const UNMAPPED: u32 = u32::MAX;

/// The most graphics memory the shadow can hold.
const SHADOW_BYTES: usize = 24 << 30;

struct Section {
    handle: HANDLE,
    /// Its first block in the slot, where it was first mapped (UNMAPPED for
    /// physical pools, which have no address of their own).
    first_block: u32,
    first_phys: u32,
    blocks: u32,
}

struct Layout {
    next_block: u32,
    next_phys: u32,
    sections: Vec<Section>,
    /// Private allocations (write-watch mode): offset and bytes.
    private: Vec<(u64, usize)>,
    /// Tiled reservations: first block, blocks.
    tiled: Vec<(u32, u32)>,
}

/// A block whose mapping a remap changed.
pub struct Remapped {
    pub block: usize,
    pub old: Option<u32>,
    pub new: u32,
}

pub struct Arena {
    pub writer_view: bool,
    pub write_watch: bool,
    phys_of: Box<[AtomicU32]>,
    /// Blocks showing each physical block, the first mapping first.
    views: RwLock<Vec<Vec<u32>>>,
    layout: Mutex<Layout>,
    shadow: *mut u8,
}

// SAFETY: the shadow is written by submissions, which the host serialises;
// the rest is atomics and locks.
unsafe impl Send for Arena {}
unsafe impl Sync for Arena {}

impl Arena {
    pub fn new(writer_view: bool, write_watch: bool) -> Result<Self, String> {
        // SAFETY: fresh reservation; pages are committed as allocations grow.
        let shadow = unsafe { VirtualAlloc(std::ptr::null(), SHADOW_BYTES, MEM_RESERVE, PAGE_READWRITE) } as *mut u8;
        if shadow.is_null() {
            return Err("cannot reserve the shadow".into());
        }
        Ok(Self {
            writer_view,
            write_watch,
            phys_of: (0..SLOT_BLOCKS).map(|_| AtomicU32::new(NO_PHYS)).collect(),
            views: RwLock::new(Vec::new()),
            // Block 0 stays unmapped: a pointer just below the first pool
            // faults as a real error would.
            layout: Mutex::new(Layout { next_block: 16, next_phys: 0, sections: Vec::new(), private: Vec::new(), tiled: Vec::new() }),
            shadow,
        })
    }

    /// Whether `at` is in the title view's slot.
    pub fn in_slot(at: u64) -> bool {
        at >> SLOT_SHIFT == TITLE_SLOT
    }

    /// The block index of a title view address.
    pub fn block_of(at: u64) -> usize {
        ((at - TITLE_BASE) >> BLOCK_SHIFT) as usize
    }

    pub fn phys(&self, block: usize) -> Option<u32> {
        let p = self.phys_of.get(block)?.load(Ordering::Acquire);
        (p != NO_PHYS).then_some(p)
    }

    /// Calls `f` with every block showing the physical block `phys`.
    pub fn with_views<R>(&self, phys: u32, f: impl FnOnce(&[u32]) -> R) -> R {
        let views = self.views.read().unwrap();
        f(&views[phys as usize])
    }

    /// Whether any physical block is shown at more than one place, or the
    /// slot has tiled reservations (whose blocks can move between pages).
    pub fn has_aliases(&self) -> bool {
        self.views.read().unwrap().iter().any(|v| v.len() > 1)
    }

    /// The shadow's copy of a physical page.
    pub fn shadow_page(&self, phys: u32, sub: usize) -> *mut u8 {
        // SAFETY: committed when the block was allocated.
        unsafe { self.shadow.add(phys as usize * BLOCK + sub * PAGE) }
    }

    fn new_section(&self, layout: &mut Layout, blocks: u32, first_block: u32) -> Result<(HANDLE, u32), String> {
        let first_phys = layout.next_phys;
        let bytes = blocks as usize * BLOCK;
        if (first_phys as usize + blocks as usize) * BLOCK > SHADOW_BYTES {
            return Err("graphics memory full".into());
        }
        let size = bytes as u64;
        // SAFETY: a fresh pagefile-backed section.
        let handle = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, (size >> 32) as u32, size as u32, std::ptr::null())
        };
        if handle.is_null() {
            return Err("CreateFileMappingW failed".into());
        }
        // SAFETY: the shadow's reservation.
        if unsafe { VirtualAlloc(self.shadow.add(first_phys as usize * BLOCK) as *const _, bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            return Err("cannot commit the shadow".into());
        }
        layout.sections.push(Section { handle, first_block, first_phys, blocks });
        layout.next_phys += blocks;
        let mut views = self.views.write().unwrap();
        views.resize(layout.next_phys as usize, Vec::new());
        Ok((handle, first_phys))
    }

    /// New graphics memory, zeroed, at a fresh place in the slot.
    pub fn alloc(&self, bytes: usize) -> Result<u64, String> {
        let blocks = bytes.div_ceil(BLOCK) as u32;
        let bytes = blocks as usize * BLOCK;
        let mut layout = self.layout.lock().unwrap();
        let first_block = layout.next_block;
        let offset = u64::from(first_block) << BLOCK_SHIFT;
        if offset + bytes as u64 > SLOT_BYTES {
            return Err("graphics memory full".into());
        }
        let at = TITLE_BASE + offset;
        let first_phys;
        if self.write_watch {
            // SAFETY: the slot's addresses are ours.
            let got = unsafe { VirtualAlloc(at as *const _, bytes, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
            if got as u64 != at {
                return Err(format!("cannot allocate at {at:#x} (is the slot free?)"));
            }
            layout.private.push((offset, bytes));
            first_phys = layout.next_phys;
            layout.next_phys += blocks;
            // SAFETY: the shadow's reservation.
            if unsafe { VirtualAlloc(self.shadow.add(first_phys as usize * BLOCK) as *const _, bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
                return Err("cannot commit the shadow".into());
            }
            self.views.write().unwrap().resize(layout.next_phys as usize, Vec::new());
        } else {
            let (handle, phys) = self.new_section(&mut layout, blocks, first_block)?;
            first_phys = phys;
            // SAFETY: free addresses in the slot and a live section.
            unsafe {
                self.map(handle, at, 0, bytes)?;
                if self.writer_view {
                    self.map(handle, at + WRITER_DELTA, 0, bytes)?;
                }
            }
        }
        let mut views = self.views.write().unwrap();
        for k in 0..blocks {
            self.phys_of[(first_block + k) as usize].store(first_phys + k, Ordering::Release);
            views[(first_phys + k) as usize].push(first_block + k);
        }
        // A free block after each allocation, as below the first.
        layout.next_block = first_block + blocks + 1;
        Ok(at)
    }

    /// Maps `bytes` of the graphics memory at `at` again, elsewhere in the
    /// slot. Not possible for private (write-watch) memory.
    pub fn alias(&self, at: u64, bytes: usize) -> Result<u64, String> {
        if self.write_watch {
            return Err("write watch tracks private memory, which cannot be mapped twice".into());
        }
        if at % BLOCK as u64 != 0 || bytes % BLOCK != 0 || !Self::in_slot(at) {
            return Err("aliases are whole blocks of graphics memory".into());
        }
        let mut layout = self.layout.lock().unwrap();
        let block = Self::block_of(at) as u32;
        let blocks = (bytes / BLOCK) as u32;
        let section = layout
            .sections
            .iter()
            .find(|s| s.first_block != UNMAPPED && block >= s.first_block && block + blocks <= s.first_block + s.blocks)
            .ok_or("an alias must lie inside one allocation's first mapping")?;
        let (handle, within, phys) = (section.handle, block - section.first_block, section.first_phys + (block - section.first_block));
        let new_block = layout.next_block;
        let new_at = TITLE_BASE + (u64::from(new_block) << BLOCK_SHIFT);
        let section_offset = u64::from(within) << BLOCK_SHIFT;
        // SAFETY: fresh addresses in the slot, a live section.
        unsafe {
            self.map(handle, new_at, section_offset, bytes)?;
            if self.writer_view {
                self.map(handle, new_at + WRITER_DELTA, section_offset, bytes)?;
            }
        }
        let mut views = self.views.write().unwrap();
        for k in 0..blocks {
            self.phys_of[(new_block + k) as usize].store(phys + k, Ordering::Release);
            views[(phys + k) as usize].push(new_block + k);
        }
        layout.next_block = new_block + blocks + 1;
        Ok(new_at)
    }

    /// Address space for tiles; nothing mapped.
    pub fn reserve_tiled(&self, bytes: usize) -> Result<u64, String> {
        if self.write_watch {
            return Err("write watch tracks private memory, which cannot be remapped".into());
        }
        let blocks = bytes.div_ceil(BLOCK) as u32;
        let mut layout = self.layout.lock().unwrap();
        let first = layout.next_block;
        layout.tiled.push((first, blocks));
        layout.next_block = first + blocks + 1;
        Ok(TITLE_BASE + (u64::from(first) << BLOCK_SHIFT))
    }

    /// Physical memory without an address: a pool id.
    pub fn alloc_physical(&self, bytes: usize) -> Result<u64, String> {
        if self.write_watch {
            return Err("write watch tracks private memory, which has no physical pages to map".into());
        }
        let blocks = bytes.div_ceil(BLOCK) as u32;
        let mut layout = self.layout.lock().unwrap();
        self.new_section(&mut layout, blocks, UNMAPPED)?;
        Ok(layout.sections.len() as u64 - 1)
    }

    /// Maps tiles of a physical pool into a tiled reservation.
    pub fn map_tiles(&self, at: u64, pool: u64, offset: usize, bytes: usize) -> Result<Vec<Remapped>, String> {
        if at % BLOCK as u64 != 0 || offset % BLOCK != 0 || bytes % BLOCK != 0 || !Self::in_slot(at) {
            return Err("tiles are whole blocks".into());
        }
        let layout = self.layout.lock().unwrap();
        let section = layout.sections.get(pool as usize).ok_or("no such pool")?;
        let (first, blocks) = (Self::block_of(at) as u32, (bytes / BLOCK) as u32);
        if !layout.tiled.iter().any(|&(s, n)| first >= s && first + blocks <= s + n) {
            return Err("tiles go into a tiled reservation".into());
        }
        if offset / BLOCK + blocks as usize > section.blocks as usize {
            return Err("past the pool's end".into());
        }
        let mut changed = Vec::new();
        let mut views = self.views.write().unwrap();
        for k in 0..blocks {
            let block = first + k;
            let addr = TITLE_BASE + (u64::from(block) << BLOCK_SHIFT);
            let new = section.first_phys + (offset / BLOCK) as u32 + k;
            let old = self.phys(block as usize);
            if old == Some(new) {
                continue;
            }
            // SAFETY: a 64 KiB view this arena mapped there earlier.
            unsafe {
                if let Some(old) = old {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: addr as *mut _ });
                    if self.writer_view {
                        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: (addr + WRITER_DELTA) as *mut _ });
                    }
                    views[old as usize].retain(|&b| b != block);
                }
                let section_offset = (u64::from(new - section.first_phys)) << BLOCK_SHIFT;
                self.map(section.handle, addr, section_offset, BLOCK)?;
                if self.writer_view {
                    self.map(section.handle, addr + WRITER_DELTA, section_offset, BLOCK)?;
                }
            }
            self.phys_of[block as usize].store(new, Ordering::Release);
            views[new as usize].push(block);
            changed.push(Remapped { block: block as usize, old, new });
        }
        Ok(changed)
    }

    /// The section and offset behind a title address (for a writer in
    /// another process).
    pub fn section_of(&self, at: u64) -> Option<(HANDLE, u64)> {
        let phys = self.phys(Self::block_of(at))?;
        let layout = self.layout.lock().unwrap();
        let s = layout.sections.iter().find(|s| phys >= s.first_phys && phys < s.first_phys + s.blocks)?;
        Some((s.handle, (u64::from(phys - s.first_phys) << BLOCK_SHIFT) + (at & (BLOCK as u64 - 1))))
    }

    unsafe fn map(&self, handle: HANDLE, at: u64, offset: u64, bytes: usize) -> Result<(), String> {
        // SAFETY: the caller's section and free addresses.
        let view = unsafe { MapViewOfFile3(handle, GetCurrentProcess(), at as *const _, offset, bytes, 0, PAGE_READWRITE, std::ptr::null_mut(), 0) };
        if view.Value as u64 != at {
            return Err(format!("cannot map a view at {at:#x} (is the slot free?)"));
        }
        Ok(())
    }

    /// Every allocation's title view: (address, bytes).
    pub fn allocations(&self) -> Vec<(u64, usize)> {
        let layout = self.layout.lock().unwrap();
        if self.write_watch {
            layout.private.iter().map(|&(o, b)| (TITLE_BASE + o, b)).collect()
        } else {
            layout
                .sections
                .iter()
                .filter(|s| s.first_block != UNMAPPED)
                .map(|s| (TITLE_BASE + (u64::from(s.first_block) << BLOCK_SHIFT), s.blocks as usize * BLOCK))
                .collect()
        }
    }
}
