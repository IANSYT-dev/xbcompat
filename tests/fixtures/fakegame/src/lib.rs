//! A stand-in "title": our own code, built apart from the host, that writes
//! graphics memory the way the projects describe a console title doing it
//! (VIctory's tests/fixtures/hle-probe plays the same part for its loader).
//!
//! The host never sees this code. All it gets is the addresses this code
//! writes, so a tracker has to find these writes as it would find a real
//! title's: from faults, from the kernel's write watch, or by patching the
//! instructions that do them.
//!
//! `TitleConfig::case` picks the workload: `frame` (`frame.rs`), the
//! realistic one, or one of the torture cases (`cases.rs`), each built to
//! break one assumption a tracker makes.

mod asm;
mod cases;
mod frame;

use xbc_abi::{ABI_VERSION, HostApi, Range, TitleConfig};

/// The host's table, shared by the title's threads.
#[derive(Clone, Copy)]
pub(crate) struct Host(*const HostApi);
// SAFETY: the host's functions may be called from any thread.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

impl Host {
    fn api(&self) -> &HostApi {
        // SAFETY: the host keeps the table alive while the title runs.
        unsafe { &*self.0 }
    }
    pub fn alloc(&self, bytes: usize) -> *mut u8 {
        let api = self.api();
        // SAFETY: the host's own function and context.
        let at = unsafe { (api.alloc_graphics)(api.ctx, bytes) };
        assert!(!at.is_null(), "graphics allocation of {bytes} bytes failed");
        at
    }
    pub fn alias(&self, at: *mut u8, bytes: usize) -> *mut u8 {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.alias_graphics)(api.ctx, at, bytes) }
    }
    pub fn stream_read(&self, dst: *mut u8, bytes: usize, seed: u64) {
        let api = self.api();
        // SAFETY: `dst` is graphics memory this title owns.
        unsafe { (api.stream_read)(api.ctx, dst, bytes, seed) }
    }
    pub fn submit(&self, ranges: &[Range]) {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.submit)(api.ctx, ranges.as_ptr(), ranges.len()) }
    }
    /// Submits whole ranges given as (address, bytes).
    pub fn submit_ranges(&self, ranges: &[(*mut u8, usize)]) {
        let r: Vec<Range> = ranges.iter().map(|&(at, bytes)| Range { at, bytes }).collect();
        self.submit(&r);
    }
    pub fn log(&self, text: &str) {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.log)(api.ctx, text.as_ptr(), text.len()) }
    }
    pub fn fail(&self, text: &str) {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.fail)(api.ctx, text.as_ptr(), text.len()) }
    }
    pub fn skip(&self, text: &str) {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.skip)(api.ctx, text.as_ptr(), text.len()) }
    }
    pub fn external_fill(&self, dst: *mut u8, bytes: usize, seed: u64, how: u32) -> i32 {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.external_fill)(api.ctx, dst, bytes, seed, how) }
    }
    pub fn reserve_tiled(&self, bytes: usize) -> *mut u8 {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.reserve_tiled)(api.ctx, bytes) }
    }
    pub fn alloc_physical(&self, bytes: usize) -> u64 {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.alloc_physical)(api.ctx, bytes) }
    }
    pub fn map_tiles(&self, at: *mut u8, pool: u64, offset: usize, bytes: usize) -> i32 {
        let api = self.api();
        // SAFETY: as above.
        unsafe { (api.map_tiles)(api.ctx, at, pool, offset, bytes) }
    }
}

/// xorshift64*: cheap, and the same on every run with the same seed.
pub(crate) struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn title_main(api: *const HostApi, config: *const TitleConfig) -> i32 {
    // SAFETY: the host passes valid pointers.
    let (host, config) = (Host(api), unsafe { *config });
    if host.api().version != ABI_VERSION || config.version != ABI_VERSION {
        return 1;
    }
    match config.case_name() {
        "frame" | "" => frame::run(host, config),
        name => match cases::run(name, host, &config) {
            Some(()) => 0,
            None => {
                host.log(&format!("title: no case named {name}"));
                3
            }
        },
    }
}
