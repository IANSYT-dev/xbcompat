//! Which graphics memory the title changed since the GPU's copy took it.
//!
//! This is the job of VIctory's `victory-gpu/src/watch.rs`, done six ways so
//! they can be measured against each other on the same title:
//!
//! | Mode | How a change is found |
//! |------|-----------------------|
//! | `none` | not at all: nothing is copied (the title's own cost) |
//! | `full` | not at all: everything submitted is copied every time |
//! | `compare` | each submitted page compared with the copy |
//! | `guards` | blocks made read-only; the first write faults and reopens one (VIctory today) |
//! | `writewatch` | the kernel's write watch, asked at each submission |
//! | `patch` | guards, but each faulting store is patched into a write barrier |
//!
//! Every mode but `none` keeps the same dirty map: one byte per 4 KiB page
//! of the title view's slot, the map the barriers write (`xbc_patch::layout`).
//! Guards set it on a fault, write watch from the kernel's list, barriers
//! from the title's own stores; a submission takes the dirty pages of what
//! it submits and copies them to the shadow (the GPU's copy).
//!
//! The order that keeps a write from being lost: a writer stores, then
//! marks; a submission clears the mark (an atomic swap, a full fence),
//! closes the guard, then copies. A store after the clear is either in the
//! copy or marks the page again; a store after the guard closes faults.
//!
//! With line marks (patch mode, unless `--page-marks`) a barrier's store of
//! up to 64 bytes marks its 64-byte lines, then the page's summary byte; the
//! page map then only means "copy the whole page". A submission swaps the
//! summary, then the page's lines, then copies the lines it took. `protocol`
//! checks every interleaving of that order under x86's memory model.
//!
//! The platform's own writes (`host_write`), the title's page protection
//! (`title_protect`) and the title's own use of write watch
//! (`title_get_write_watch`) are what the host's import hooks route here.

pub mod arena;
mod handler;
#[cfg(test)]
mod protocol;

use arena::{Arena, BLOCK_SHIFT, PAGE, PAGE_SHIFT, PAGES_PER_BLOCK, TITLE_BASE, WRITER_DELTA};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::{
    GetWriteWatch, MEM_COMMIT, MEM_RESERVE, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::SystemServices::WRITE_WATCH_FLAG_RESET;
use xbc_abi::Range;
use xbc_patch::layout::{BLOCKS_PER_SLOT, LINE_SHIFT, LINES_PER_PAGE, LINES_PER_SLOT, SLOTS, TRACK_PAGES_PER_SLOT, Tables};
use xbc_patch::{Config, PatchStats, Patcher};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    None,
    Full,
    Compare,
    Guards,
    WriteWatch,
    Patch,
}

impl Mode {
    pub const ALL: [Mode; 6] = [Mode::None, Mode::Full, Mode::Compare, Mode::Guards, Mode::WriteWatch, Mode::Patch];

    pub fn name(self) -> &'static str {
        match self {
            Mode::None => "none",
            Mode::Full => "full",
            Mode::Compare => "compare",
            Mode::Guards => "guards",
            Mode::WriteWatch => "writewatch",
            Mode::Patch => "patch",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Self::ALL.into_iter().find(|m| m.name() == s)
    }

    /// Whether the mode can see writes through an alias.
    pub fn sees_aliases(self) -> bool {
        self != Mode::WriteWatch
    }

    pub fn guarded(self) -> bool {
        matches!(self, Mode::Guards | Mode::Patch)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub mode: Mode,
    pub guard_kb: u32,
    pub relocate: bool,
    /// Barriers mark 64-byte lines (patch mode); else whole pages.
    pub line_marks: bool,
    /// Patch only the title's image.
    pub title_only: Option<u64>,
}

/// Counters since the start; a frame's are the difference of two readings.
#[derive(Default)]
struct Counters {
    faults: AtomicU64,
    protects: AtomicU64,
    write_watch_calls: AtomicU64,
    bytes_copied: AtomicU64,
    bytes_compared: AtomicU64,
    host_writes: AtomicU64,
    patch_faults: AtomicU64,
    breakpoints: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub faults: u64,
    pub protects: u64,
    pub write_watch_calls: u64,
    pub bytes_copied: u64,
    pub bytes_compared: u64,
    pub host_writes: u64,
    /// Faults the patcher saw (each patches a site, or is refused one).
    pub patch_faults: u64,
    /// int3 sites run (each a kernel round trip).
    pub breakpoints: u64,
}

impl Snapshot {
    pub fn since(&self, earlier: &Snapshot) -> Snapshot {
        Snapshot {
            faults: self.faults - earlier.faults,
            protects: self.protects - earlier.protects,
            write_watch_calls: self.write_watch_calls - earlier.write_watch_calls,
            bytes_copied: self.bytes_copied - earlier.bytes_copied,
            bytes_compared: self.bytes_compared - earlier.bytes_compared,
            host_writes: self.host_writes - earlier.host_writes,
            patch_faults: self.patch_faults - earlier.patch_faults,
            breakpoints: self.breakpoints - earlier.breakpoints,
        }
    }
}

/// What a verification found: pages of submitted memory whose copy differs.
#[derive(Clone, Debug, Default)]
pub struct Verified {
    pub pages: u64,
    pub stale_pages: u64,
    pub first_stale: Vec<u64>,
}

pub struct Watch {
    pub mode: Mode,
    arena: Arena,
    /// Guard unit: 64 KiB (VIctory's) or 4 KiB.
    guard_shift: u32,
    /// One byte per guard unit: 1 while it is writable.
    open: Box<[AtomicU8]>,
    /// One byte per 4 KiB page of the title slot (the barriers' map).
    dirty: *mut AtomicU8,
    /// One byte per 4 KiB page: some of its lines are marked.
    summary: *mut AtomicU8,
    /// One byte per 64-byte line (null without line marks).
    lines: *mut AtomicU8,
    /// One byte per page: the title made it read-only itself.
    title_ro: *mut AtomicU8,
    /// One byte per page: written since the title last asked write watch.
    title_ww: *mut AtomicU8,
    /// The per-block deltas of the title slot (the barriers' table).
    deltas: *mut AtomicU64,
    /// Physical pages whose dirty mark had no view left to live on.
    orphans: Mutex<HashSet<u32>>,
    patcher: Option<Patcher>,
    counters: Counters,
}

// SAFETY: the maps are atomics; the rest is shared read-only or locked.
unsafe impl Send for Watch {}
unsafe impl Sync for Watch {}

static WATCH: OnceLock<Watch> = OnceLock::new();

/// Zeroed memory; untouched pages cost nothing.
fn zeroed(bytes: usize) -> Result<*mut u8, String> {
    // SAFETY: a fresh allocation.
    let map = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
    if map.is_null() { Err("cannot allocate a tracking map".into()) } else { Ok(map) }
}

impl Watch {
    /// Sets up the tracker for the process.
    pub fn init(o: Options) -> Result<&'static Watch, String> {
        let guard_shift = match o.guard_kb {
            64 => BLOCK_SHIFT,
            4 => PAGE_SHIFT,
            _ => return Err("guard units are 4 or 64 KiB".into()),
        };
        let arena = Arena::new(o.mode == Mode::Patch, o.mode == Mode::WriteWatch)?;
        let dirty = zeroed(TRACK_PAGES_PER_SLOT)?;
        let junk = zeroed(TRACK_PAGES_PER_SLOT)?;
        let line_marks = o.mode == Mode::Patch && o.line_marks;
        let summary = zeroed(TRACK_PAGES_PER_SLOT)?;
        // Committed but untouched: costs commit charge, not memory.
        let (lines, junk_lines) =
            if line_marks { (zeroed(LINES_PER_SLOT)?, zeroed(LINES_PER_SLOT)?) } else { (std::ptr::null_mut(), std::ptr::null_mut()) };
        let title_ro = zeroed(TRACK_PAGES_PER_SLOT)?;
        let title_ww = zeroed(TRACK_PAGES_PER_SLOT)?;
        let no_delta = zeroed(BLOCKS_PER_SLOT * 8)?;
        let deltas = zeroed(BLOCKS_PER_SLOT * 8)? as *mut AtomicU64;
        if o.mode == Mode::Patch {
            for b in 0..BLOCKS_PER_SLOT {
                // SAFETY: the table has a u64 per block.
                unsafe { (*deltas.add(b)).store(WRITER_DELTA, Ordering::Relaxed) };
            }
        }
        // The barrier's tables: the title slot sends stores to the writer
        // view and marks this dirty map; every other slot stores in place
        // and marks the junk map.
        let mut delta = vec![no_delta as u64; SLOTS].into_boxed_slice();
        let mut maps = vec![junk as u64; SLOTS].into_boxed_slice();
        delta[arena::TITLE_SLOT as usize] = deltas as u64;
        maps[arena::TITLE_SLOT as usize] = dirty as u64;
        let (line_table, summary_table) = if line_marks {
            let mut l = vec![junk_lines as u64; SLOTS].into_boxed_slice();
            let mut s = vec![junk as u64; SLOTS].into_boxed_slice();
            l[arena::TITLE_SLOT as usize] = lines as u64;
            s[arena::TITLE_SLOT as usize] = summary as u64;
            (Box::leak(l).as_ptr(), Box::leak(s).as_ptr())
        } else {
            (std::ptr::null(), std::ptr::null())
        };
        let tables = Tables { delta: Box::leak(delta).as_ptr(), dirty: Box::leak(maps).as_ptr(), lines: line_table, summary: summary_table };
        let patcher = match o.mode {
            Mode::Patch => {
                let config = Config { relocate: o.relocate, only: o.title_only, reserved_slots: [arena::TITLE_SLOT, arena::WRITER_SLOT] };
                // SAFETY: the tables are leaked and live for the process.
                Some(unsafe { Patcher::new(tables, config) }?)
            }
            _ => None,
        };
        let units = 1usize << (36 - guard_shift);
        let watch = Watch {
            mode: o.mode,
            arena,
            guard_shift,
            open: (0..units).map(|_| AtomicU8::new(0)).collect(),
            dirty: dirty as *mut AtomicU8,
            summary: summary as *mut AtomicU8,
            lines: lines as *mut AtomicU8,
            title_ro: title_ro as *mut AtomicU8,
            title_ww: title_ww as *mut AtomicU8,
            deltas,
            orphans: Mutex::new(HashSet::new()),
            patcher,
            counters: Counters::default(),
        };
        WATCH.set(watch).map_err(|_| "the tracker is set up once per process")?;
        let watch = WATCH.get().unwrap();
        if o.mode.guarded() {
            handler::install()?;
        }
        Ok(watch)
    }

    pub(crate) fn get() -> Option<&'static Watch> {
        WATCH.get()
    }

    pub fn patch_stats(&self) -> Option<PatchStats> {
        self.patcher.as_ref().map(|p| p.stats())
    }

    pub fn patcher(&self) -> Option<&Patcher> {
        self.patcher.as_ref()
    }

    pub fn snapshot(&self) -> Snapshot {
        let c = &self.counters;
        Snapshot {
            faults: c.faults.load(Ordering::Relaxed),
            protects: c.protects.load(Ordering::Relaxed),
            write_watch_calls: c.write_watch_calls.load(Ordering::Relaxed),
            bytes_copied: c.bytes_copied.load(Ordering::Relaxed),
            bytes_compared: c.bytes_compared.load(Ordering::Relaxed),
            host_writes: c.host_writes.load(Ordering::Relaxed),
            patch_faults: c.patch_faults.load(Ordering::Relaxed),
            breakpoints: c.breakpoints.load(Ordering::Relaxed),
        }
    }

    /// Whether `at` is in graphics memory's address range.
    pub fn contains(at: u64) -> bool {
        Arena::in_slot(at)
    }

    fn page_index(at: u64) -> usize {
        ((at - TITLE_BASE) >> PAGE_SHIFT) as usize
    }

    fn byte(map: *mut AtomicU8, page: usize) -> &'static AtomicU8 {
        // SAFETY: every map has a byte for every page of the slot.
        unsafe { &*map.add(page) }
    }

    fn dirty(&self, page: usize) -> &AtomicU8 {
        Self::byte(self.dirty, page)
    }

    fn mark(&self, from_page: usize, to_page: usize) {
        for p in from_page..to_page {
            self.dirty(p).store(1, Ordering::Release);
        }
    }

    fn protect(&self, at: u64, bytes: usize, protection: PAGE_PROTECTION_FLAGS) {
        let mut old = 0;
        // SAFETY: mapped graphics memory.
        let ok = unsafe { VirtualProtect(at as *const _, bytes, protection, &mut old) };
        debug_assert!(ok != 0, "VirtualProtect {at:#x}+{bytes:#x}");
        self.counters.protects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn alloc(&self, bytes: usize) -> Result<u64, String> {
        let at = self.arena.alloc(bytes)?;
        if self.mode.guarded() {
            self.protect(at, bytes.next_multiple_of(arena::BLOCK), PAGE_READONLY);
        }
        Ok(at)
    }

    pub fn alias(&self, at: u64, bytes: usize) -> Result<u64, String> {
        let new = self.arena.alias(at, bytes)?;
        if self.mode.guarded() {
            self.protect(new, bytes, PAGE_READONLY);
        }
        Ok(new)
    }

    pub fn reserve_tiled(&self, bytes: usize) -> Result<u64, String> {
        self.arena.reserve_tiled(bytes)
    }

    pub fn alloc_physical(&self, bytes: usize) -> Result<u64, String> {
        self.arena.alloc_physical(bytes)
    }

    /// Remaps tiles. What shows at the address changes, but the GPU's copy
    /// is by physical page, so nothing needs copying for that: only a mark
    /// that lived on the unmapped view has to survive it.
    pub fn map_tiles(&self, at: u64, pool: u64, offset: usize, bytes: usize) -> Result<(), String> {
        let changed = self.arena.map_tiles(at, pool, offset, bytes)?;
        for c in changed {
            let first = c.block * PAGES_PER_BLOCK;
            if let Some(old) = c.old {
                // Move marks the old view held to another view of its page,
                // or keep them until the page is mapped again.
                for sub in 0..PAGES_PER_BLOCK {
                    let (whole, lines) = self.take_page(first + sub);
                    if whole || lines != 0 {
                        match self.arena.with_views(old, |v| v.first().copied()) {
                            Some(v) => self.dirty(v as usize * PAGES_PER_BLOCK + sub).store(1, Ordering::Release),
                            None => {
                                self.orphans.lock().unwrap().insert(old * PAGES_PER_BLOCK as u32 + sub as u32);
                            }
                        }
                    }
                }
            }
            let mut orphans = self.orphans.lock().unwrap();
            for sub in 0..PAGES_PER_BLOCK {
                if orphans.remove(&(c.new * PAGES_PER_BLOCK as u32 + sub as u32)) {
                    self.dirty(first + sub).store(1, Ordering::Release);
                }
            }
            drop(orphans);
            if self.mode.guarded() {
                let units = 1usize << BLOCK_SHIFT.saturating_sub(self.guard_shift);
                let unit0 = (c.block << BLOCK_SHIFT) >> self.guard_shift;
                for u in unit0..unit0 + units {
                    self.open[u].store(0, Ordering::Release);
                }
                self.protect(TITLE_BASE + ((c.block as u64) << BLOCK_SHIFT), arena::BLOCK, PAGE_READONLY);
            }
        }
        Ok(())
    }

    pub fn section_of(&self, at: u64) -> Option<(HANDLE, u64)> {
        self.arena.section_of(at)
    }

    /// The platform writes title memory (VIctory's `watch::writing`): the
    /// write goes past the guards and marks what it wrote. `fill` gets the
    /// address to write at (the writer view in patch mode).
    pub fn host_write<R>(&self, at: u64, bytes: usize, fill: impl FnOnce(*mut u8) -> R) -> R {
        self.counters.host_writes.fetch_add(1, Ordering::Relaxed);
        if !Arena::in_slot(at) || bytes == 0 {
            return fill(at as *mut u8);
        }
        let (first, last) = (Self::page_index(at), Self::page_index(at + bytes as u64 - 1) + 1);
        match self.mode {
            Mode::Patch => {
                let r = fill((at + WRITER_DELTA) as *mut u8);
                self.mark(first, last);
                r
            }
            Mode::Guards => {
                let unit = 1u64 << self.guard_shift;
                let (from, to) = (at & !(unit - 1), (at + bytes as u64).next_multiple_of(unit));
                for u in (from - TITLE_BASE) >> self.guard_shift..(to - TITLE_BASE) >> self.guard_shift {
                    self.open[u as usize].store(1, Ordering::Release);
                }
                self.protect(from, (to - from) as usize, PAGE_READWRITE);
                self.keep_title_protection(from, to);
                let r = fill(at as *mut u8);
                // The whole units are open now: the title's own stores to
                // them no longer fault, so all their pages count as written.
                self.mark(Self::page_index(from), Self::page_index(to - 1) + 1);
                r
            }
            // Write watch saw unbuffered (DMA) reads in `file_read` too;
            // marking them here costs nothing and does not depend on that.
            Mode::WriteWatch => {
                let r = fill(at as *mut u8);
                self.mark(first, last);
                r
            }
            _ => fill(at as *mut u8),
        }
    }

    /// Pages in `[from, to)` the title made read-only stay so when a guard
    /// unit around them opens.
    fn keep_title_protection(&self, from: u64, to: u64) {
        for p in Self::page_index(from)..Self::page_index(to - 1) + 1 {
            if Self::byte(self.title_ro, p).load(Ordering::Acquire) != 0 {
                self.protect(TITLE_BASE + ((p as u64) << PAGE_SHIFT), PAGE, PAGE_READONLY);
            }
        }
    }

    /// The title changes the protection of its own graphics memory. In the
    /// guarded modes the real protection belongs to the guards, so this
    /// records what the title wants: a page it made read-only faults on
    /// write and the fault goes to the title (barriers too: the block's
    /// delta goes to 0, so a patched store faults as the title expects).
    /// Returns whether the first page was read-only before.
    pub fn title_protect(&self, at: u64, bytes: usize, writable: bool) -> bool {
        let (first, last) = (Self::page_index(at), Self::page_index(at + bytes.max(1) as u64 - 1) + 1);
        let was = Self::byte(self.title_ro, first).load(Ordering::Acquire) != 0;
        for p in first..last {
            Self::byte(self.title_ro, p).store(u8::from(!writable), Ordering::Release);
            let page_at = TITLE_BASE + ((p as u64) << PAGE_SHIFT);
            if !writable {
                self.protect(page_at, PAGE, PAGE_READONLY);
            } else if self.open[p >> (self.guard_shift - PAGE_SHIFT)].load(Ordering::Acquire) != 0 {
                self.protect(page_at, PAGE, PAGE_READWRITE);
            }
        }
        if self.mode == Mode::Patch {
            for b in first / PAGES_PER_BLOCK..(last - 1) / PAGES_PER_BLOCK + 1 {
                let any = (0..PAGES_PER_BLOCK).any(|s| Self::byte(self.title_ro, b * PAGES_PER_BLOCK + s).load(Ordering::Acquire) != 0);
                // SAFETY: the table has a u64 per block.
                unsafe { (*self.deltas.add(b)).store(if any { 0 } else { WRITER_DELTA }, Ordering::Release) };
            }
        }
        was
    }

    /// The title asks write watch about its own graphics memory. Only
    /// write-watch mode has it; asking would take the host's answer away,
    /// so the host asks, keeps its share, and answers from a copy.
    /// Returns pages written (up to `max`), or None if not watched.
    pub fn title_get_write_watch(&self, at: u64, bytes: usize, reset: bool, max: usize) -> Option<Vec<u64>> {
        if self.mode != Mode::WriteWatch {
            return None;
        }
        self.ask_write_watch();
        let (first, last) = (Self::page_index(at), Self::page_index(at + bytes as u64 - 1) + 1);
        let mut pages = Vec::new();
        for p in first..last {
            let b = Self::byte(self.title_ww, p);
            if b.load(Ordering::Acquire) != 0 {
                if pages.len() == max {
                    break;
                }
                if reset {
                    b.store(0, Ordering::Release);
                }
                pages.push(TITLE_BASE + ((p as u64) << PAGE_SHIFT));
            }
        }
        Some(pages)
    }

    pub fn title_reset_write_watch(&self, at: u64, bytes: usize) -> bool {
        if self.mode != Mode::WriteWatch {
            return false;
        }
        self.ask_write_watch();
        for p in Self::page_index(at)..Self::page_index(at + bytes as u64 - 1) + 1 {
            Self::byte(self.title_ww, p).store(0, Ordering::Release);
        }
        true
    }

    /// A write fault at `at` on a guard. Returns false if it is not ours.
    pub(crate) fn on_fault(&self, at: u64, rip: &mut u64) -> bool {
        if !Arena::in_slot(at) || self.arena.phys(Arena::block_of(at)).is_none() {
            return false;
        }
        // The title's own read-only page: its fault, not ours.
        if Self::byte(self.title_ro, Self::page_index(at)).load(Ordering::Acquire) != 0 {
            return false;
        }
        if let Some(patcher) = &self.patcher {
            self.counters.patch_faults.fetch_add(1, Ordering::Relaxed);
            match patcher.on_write_fault(rip) {
                xbc_patch::Outcome::Patched | xbc_patch::Outcome::Redirected => return true,
                xbc_patch::Outcome::Refused(r) => {
                    if std::env::var_os("XBC_DEBUG").is_some() {
                        static SHOWN: AtomicU64 = AtomicU64::new(0);
                        if SHOWN.fetch_add(1, Ordering::Relaxed) < 12 {
                            eprintln!("refused {r:?} at rip {:#x} (store to {at:#x})", *rip);
                        }
                    }
                }
            }
        }
        self.counters.faults.fetch_add(1, Ordering::Relaxed);
        let unit = (at - TITLE_BASE) >> self.guard_shift;
        let from = TITLE_BASE + (unit << self.guard_shift);
        let bytes = 1usize << self.guard_shift;
        self.protect(from, bytes, PAGE_READWRITE);
        self.keep_title_protection(from, from + bytes as u64);
        self.open[unit as usize].store(1, Ordering::Release);
        let first = Self::page_index(from);
        self.mark(first, first + (bytes >> PAGE_SHIFT));
        true
    }

    /// An int3 a patched site wrote: where its thread goes.
    pub(crate) fn on_breakpoint(&self, rip: u64) -> Option<u64> {
        let t = self.patcher.as_ref()?.breakpoint(rip)?;
        self.counters.breakpoints.fetch_add(1, Ordering::Relaxed);
        Some(t)
    }

    /// Brings the shadow up to date for `ranges`, as a submission would
    /// before the GPU reads them.
    pub fn submit(&self, ranges: &[Range]) {
        match self.mode {
            Mode::None => {}
            Mode::Full => self.for_pages(ranges, |page, phys, sub| {
                self.copy_page(page, phys, sub);
            }),
            Mode::Compare => self.for_pages(ranges, |page, phys, sub| {
                let (title, copy) = (self.title_page(page), self.arena.shadow_page(phys, sub));
                self.counters.bytes_compared.fetch_add(PAGE as u64, Ordering::Relaxed);
                // SAFETY: a mapped title page and its shadow page.
                if unsafe { std::slice::from_raw_parts(title, PAGE) != std::slice::from_raw_parts(copy, PAGE) } {
                    self.copy_page(page, phys, sub);
                }
            }),
            Mode::WriteWatch => {
                self.ask_write_watch();
                self.take_dirty(ranges);
            }
            Mode::Guards | Mode::Patch => self.take_dirty(ranges),
        }
    }

    fn title_page(&self, page: usize) -> *const u8 {
        (TITLE_BASE + ((page as u64) << PAGE_SHIFT)) as *const u8
    }

    fn copy_page(&self, page: usize, phys: u32, sub: usize) {
        // SAFETY: a mapped title page and its committed shadow page.
        unsafe { std::ptr::copy_nonoverlapping(self.title_page(page), self.arena.shadow_page(phys, sub), PAGE) };
        self.counters.bytes_copied.fetch_add(PAGE as u64, Ordering::Relaxed);
    }

    /// Copies the lines of a page set in `mask`, a run of lines at a time.
    fn copy_lines(&self, page: usize, phys: u32, sub: usize, mut mask: u64) {
        let line = 1usize << LINE_SHIFT;
        while mask != 0 {
            let first = mask.trailing_zeros() as usize;
            let run = (mask >> first).trailing_ones() as usize;
            // SAFETY: lines of a mapped title page and of its shadow page.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.title_page(page).add(first * line),
                    self.arena.shadow_page(phys, sub).add(first * line),
                    run * line,
                )
            };
            self.counters.bytes_copied.fetch_add((run * line) as u64, Ordering::Relaxed);
            mask &= if first + run >= 64 { 0 } else { !((1u64 << (first + run)) - 1) };
        }
    }

    /// Takes a view page's marks: whether the whole page is dirty, and the
    /// lines marked (bit k: line k). The summary is swapped before the lines
    /// (a barrier sets them in the other order), each with a full fence.
    fn take_page(&self, view_page: usize) -> (bool, u64) {
        let w = self.dirty(view_page);
        let whole = w.load(Ordering::Relaxed) != 0 && w.swap(0, Ordering::AcqRel) != 0;
        if self.lines.is_null() {
            return (whole, 0);
        }
        let s = Self::byte(self.summary, view_page);
        if s.load(Ordering::Relaxed) == 0 || s.swap(0, Ordering::AcqRel) == 0 {
            return (whole, 0);
        }
        let mut mask = 0u64;
        for k in 0..LINES_PER_PAGE / 8 {
            // SAFETY: eight line bytes of this page, aligned.
            let eight = unsafe { &*(self.lines.add(view_page * LINES_PER_PAGE + k * 8) as *const AtomicU64) };
            if eight.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let bytes = eight.swap(0, Ordering::AcqRel).to_le_bytes();
            for (b, &v) in bytes.iter().enumerate() {
                if v != 0 {
                    mask |= 1 << (k * 8 + b);
                }
            }
        }
        (whole, mask)
    }

    /// Calls `f(page, phys, sub)` for every 4 KiB page the ranges touch.
    fn for_pages(&self, ranges: &[Range], mut f: impl FnMut(usize, u32, usize)) {
        for r in ranges {
            let at = r.at as u64;
            if !Arena::in_slot(at) || r.bytes == 0 {
                continue;
            }
            let (first, last) = (Self::page_index(at), Self::page_index(at + r.bytes as u64 - 1) + 1);
            for page in first..last {
                if let Some(phys) = self.arena.phys(page / PAGES_PER_BLOCK) {
                    f(page, phys, page % PAGES_PER_BLOCK);
                }
            }
        }
    }

    /// Takes the dirty pages and lines of `ranges` (through any alias),
    /// closes the guards of what it takes, then copies.
    fn take_dirty(&self, ranges: &[Range]) {
        // (page, phys, sub, lines; u64::MAX: the whole page)
        let mut copies: Vec<(usize, u32, usize, u64)> = Vec::new();
        let mut close: Vec<usize> = Vec::new();
        let aliased = self.arena.has_aliases();
        let mut take = |view_page: usize| -> u64 {
            let (whole, lines) = self.take_page(view_page);
            if whole && self.mode.guarded() {
                let unit = view_page >> (self.guard_shift - PAGE_SHIFT);
                if self.open[unit].load(Ordering::Relaxed) != 0 && self.open[unit].swap(0, Ordering::AcqRel) != 0 {
                    close.push(unit);
                }
            }
            if whole { u64::MAX } else { lines }
        };
        let summary = !self.lines.is_null();
        for r in ranges {
            let at = r.at as u64;
            if !Arena::in_slot(at) || r.bytes == 0 {
                continue;
            }
            let (first, last) = (Self::page_index(at), Self::page_index(at + r.bytes as u64 - 1) + 1);
            let mut page = first;
            while page < last {
                // Eight clean pages are a load or two.
                if !aliased && page % 8 == 0 && page + 8 <= last {
                    // SAFETY: eight bytes of each map, aligned.
                    let clean = unsafe {
                        (*(self.dirty.add(page) as *const AtomicU64)).load(Ordering::Relaxed) == 0
                            && (!summary || (*(self.summary.add(page) as *const AtomicU64)).load(Ordering::Relaxed) == 0)
                    };
                    if clean {
                        page += 8;
                        continue;
                    }
                }
                let Some(phys) = self.arena.phys(page / PAGES_PER_BLOCK) else {
                    page += 1;
                    continue;
                };
                let sub = page % PAGES_PER_BLOCK;
                let mask = if aliased {
                    self.arena.with_views(phys, |views| views.iter().fold(0, |m, &v| m | take(v as usize * PAGES_PER_BLOCK + sub)))
                } else {
                    take(page)
                };
                if mask != 0 {
                    copies.push((page, phys, sub, mask));
                }
                page += 1;
            }
        }
        // Close guards before copying: a store after this faults again.
        close.sort_unstable();
        close.dedup();
        let mut i = 0;
        while i < close.len() {
            let mut j = i + 1;
            while j < close.len() && close[j] == close[j - 1] + 1 {
                j += 1;
            }
            let from = TITLE_BASE + ((close[i] as u64) << self.guard_shift);
            self.protect(from, (j - i) << self.guard_shift, PAGE_READONLY);
            i = j;
        }
        for (page, phys, sub, mask) in copies {
            if mask == u64::MAX {
                self.copy_page(page, phys, sub);
            } else {
                self.copy_lines(page, phys, sub, mask);
            }
        }
    }

    /// Moves the kernel's write-watch list into the dirty map (and the
    /// title's copy of it).
    fn ask_write_watch(&self) {
        thread_local! {
            static LIST: std::cell::RefCell<Vec<*mut core::ffi::c_void>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        for (at, bytes) in self.arena.allocations() {
            LIST.with_borrow_mut(|list| {
                list.resize(bytes / PAGE, std::ptr::null_mut());
                let mut count = list.len();
                let mut granularity = 0u32;
                // SAFETY: a write-watched allocation and a list as long as
                // its pages.
                let r = unsafe {
                    GetWriteWatch(WRITE_WATCH_FLAG_RESET, at as *const _, bytes, list.as_mut_ptr(), &mut count, &mut granularity)
                };
                self.counters.write_watch_calls.fetch_add(1, Ordering::Relaxed);
                if r == 0 {
                    for &p in &list[..count] {
                        let page = Self::page_index(p as u64);
                        self.dirty(page).store(1, Ordering::Release);
                        Self::byte(self.title_ww, page).store(1, Ordering::Release);
                    }
                }
            });
        }
    }

    /// Compares every submitted page with its copy (the oracle). Only
    /// meaningful while the title keeps the ranges still, as it promises
    /// for the length of a submission.
    pub fn verify(&self, ranges: &[Range]) -> Verified {
        let mut v = Verified::default();
        self.for_pages(ranges, |page, phys, sub| {
            v.pages += 1;
            // SAFETY: as in `copy_page`.
            let same = unsafe {
                std::slice::from_raw_parts(self.title_page(page), PAGE) == std::slice::from_raw_parts(self.arena.shadow_page(phys, sub), PAGE)
            };
            if !same {
                v.stale_pages += 1;
                if v.first_stale.len() < 8 {
                    v.first_stale.push(TITLE_BASE + ((page as u64) << PAGE_SHIFT));
                }
            }
        });
        v
    }
}

/// Times a closure.
pub fn timed<R>(f: impl FnOnce() -> R) -> (R, f64) {
    let began = Instant::now();
    let r = f();
    (r, began.elapsed().as_secs_f64() * 1000.0)
}
