//! What the stand-in title and the host see of each other.
//!
//! On a console the title imports its platform (graphics memory, the GPU's
//! queues, DirectStorage) from system DLLs; VIctory's loader binds those
//! imports to its own implementations (`victory-hle`). This prototype keeps
//! that shape without a loader: the host loads the title DLL and passes it
//! one table of functions, the only thing the title knows about the host.
//! The title gets addresses of graphics memory from it and writes there with
//! its own code, which the host has never seen: that code is what the
//! trackers have to find.
//!
//! The title may also call Windows itself (it is a Windows DLL); the host
//! can bind some of those imports to its own wrappers, as VIctory binds a
//! title's (`--no-hooks` turns that off).

use core::ffi::c_void;

/// Bumped when a field changes meaning.
pub const ABI_VERSION: u32 = 2;

/// The name the title exports its entry point under.
pub const TITLE_ENTRY: &[u8] = b"title_main\0";

/// A byte range of title memory.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub at: *const u8,
    pub bytes: usize,
}

// SAFETY: a range is an address and a length; nothing is dereferenced by
// moving it between threads.
unsafe impl Send for Range {}
unsafe impl Sync for Range {}

/// How the title should run, chosen by the host's command line.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct TitleConfig {
    pub version: u32,
    /// Worker threads that record a frame's GPU data (the main thread
    /// records too).
    pub workers: u32,
    pub frames: u32,
    pub seed: u64,
    /// 1: the title may map memory twice (`alias_graphics`).
    pub alias: u32,
    /// Which workload to run, NUL-padded: "frame" (the default) or one of
    /// the torture cases.
    pub case: [u8; 32],
}

impl TitleConfig {
    pub fn case_name(&self) -> &str {
        let end = self.case.iter().position(|&b| b == 0).unwrap_or(self.case.len());
        core::str::from_utf8(&self.case[..end]).unwrap_or("")
    }
}

/// How `external_fill` reaches the memory.
pub const EXTERNAL_SECTION: u32 = 0;
pub const EXTERNAL_WRITE_PROCESS_MEMORY: u32 = 1;

/// `external_fill` and `map_tiles` results.
pub const OK: i32 = 0;
pub const UNSUPPORTED: i32 = 1;
pub const FAILED: i32 = 2;

/// The platform the host gives the title.
#[repr(C)]
pub struct HostApi {
    pub version: u32,
    pub ctx: *mut c_void,
    /// Graphics memory the GPU can read, zeroed, 64 KiB aligned (the
    /// console's page). Null on failure.
    pub alloc_graphics: unsafe extern "C" fn(ctx: *mut c_void, bytes: usize) -> *mut u8,
    /// Maps `bytes` of graphics memory at `at` a second time and returns the
    /// new address (writes at either are writes at both). Null if the host
    /// cannot alias memory.
    pub alias_graphics: unsafe extern "C" fn(ctx: *mut c_void, at: *mut u8, bytes: usize) -> *mut u8,
    /// Writes `bytes` of deterministic data derived from `seed` at `dst`, the
    /// way DirectStorage or a file read lands in title memory: written by the
    /// platform, not by title code.
    pub stream_read: unsafe extern "C" fn(ctx: *mut c_void, dst: *mut u8, bytes: usize, seed: u64),
    /// Hands the GPU the ranges it reads this frame. The title promises not
    /// to write them until the call returns (a GPU would read them then).
    pub submit: unsafe extern "C" fn(ctx: *mut c_void, ranges: *const Range, count: usize),
    pub log: unsafe extern "C" fn(ctx: *mut c_void, text: *const u8, bytes: usize),
    /// The title found something wrong with how it ran (a value it read
    /// back, an API that failed): the run fails.
    pub fail: unsafe extern "C" fn(ctx: *mut c_void, text: *const u8, bytes: usize),
    /// The case cannot run on this host (the memory kind it needs is not
    /// there): the run is reported as not applicable.
    pub skip: unsafe extern "C" fn(ctx: *mut c_void, text: *const u8, bytes: usize),
    /// Another process writes `bytes` derived from `seed` at `dst`, through
    /// its own mapping of the memory or with WriteProcessMemory. Nothing in
    /// this process writes: a writer the tracker is not told about, as the
    /// GPU or a device is.
    pub external_fill: unsafe extern "C" fn(ctx: *mut c_void, dst: *mut u8, bytes: usize, seed: u64, how: u32) -> i32,
    /// Address space for tiles: nothing is mapped there until `map_tiles`.
    pub reserve_tiled: unsafe extern "C" fn(ctx: *mut c_void, bytes: usize) -> *mut u8,
    /// Physical memory without an address; returns a pool id, or u64::MAX.
    pub alloc_physical: unsafe extern "C" fn(ctx: *mut c_void, bytes: usize) -> u64,
    /// Maps `bytes` of physical pool `pool` from `offset` at `at` (in a tiled
    /// reservation), replacing what was mapped there, in 64 KiB tiles. The
    /// pages' contents come with them: what shows at `at` changes without a
    /// write.
    pub map_tiles: unsafe extern "C" fn(ctx: *mut c_void, at: *mut u8, pool: u64, offset: usize, bytes: usize) -> i32,
}

/// The title's entry point: runs `config.frames` frames and returns 0.
pub type TitleMain = unsafe extern "C" fn(api: *const HostApi, config: *const TitleConfig) -> i32;
