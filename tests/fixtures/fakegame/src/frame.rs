//! A stand-in "title": our own code, built apart from the host, that writes
//! graphics memory the way the projects describe a console title doing it
//! (VIctory's tests/fixtures/hle-probe plays the same part for its loader).
//!
//! The host never sees this code. All it gets is the addresses this code
//! writes, so a tracker has to find these writes as it would find a real
//! title's: from faults, from the kernel's write watch, or by patching the
//! instructions that do them.
//!
//! What one frame writes, and the pattern each part stands for:
//!
//! | Pool | Size | Per frame | Pattern |
//! |------|------|-----------|---------|
//! | constants | 64 MiB ring | a 4 MiB segment, 16,384 blocks of 256 B | struct stores from all threads |
//! | descriptors | 64 MiB heap | 3,000 descriptors of 32 B at random | sparse: a few bytes in many pages |
//! | geometry | 64 MiB ring | an 8 MiB segment, chunks of 4-64 KiB | `memcpy` from CPU staging (the CRT's AVX and non-temporal loops) |
//! | commands | 8 MiB ring | a 2 MiB segment of packets | sequential u32s, `lock xadd`/`cmpxchg`/`xchg` on fences, stores across page boundaries |
//! | textures | 256 MiB, 1 MiB slots | 4 slots streamed (another thread) | platform writes (DirectStorage), `rep movsb`, `rep stosq` |
//! | sparse | last 16 MiB of textures | 48 tiles of 4 KiB | AVX2 and non-temporal stores, through an alias of the pool |
//!
//! Every 97th frame and every 499th one other functions write too: code
//! that runs rarely, so a patching tracker meets new store sites late.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use crate::{Host, Rng};
use xbc_abi::{Range, TitleConfig};

const MB: usize = 1 << 20;
const KB: usize = 1 << 10;

const CONSTANTS: usize = 64 * MB;
const CONSTANT_FRAME: usize = 4 * MB;
const DESCRIPTORS: usize = 64 * MB;
const DESCRIPTOR: usize = 32;
const DESCRIPTOR_WRITES: usize = 3000;
const GEOMETRY: usize = 64 * MB;
const GEOMETRY_FRAME: usize = 8 * MB;
const COMMANDS: usize = 8 * MB;
const COMMAND_FRAME: usize = 2 * MB;
const TEXTURES: usize = 256 * MB;
const SLOT: usize = MB;
const SPARSE_SLOTS: usize = 16;
const STREAM_SLOTS: usize = TEXTURES / SLOT - SPARSE_SLOTS;
const STREAMED_PER_FRAME: u32 = 4;
const TILE: usize = 4 * KB;

/// Graphics memory the title owns. Raw addresses, as a title keeps them.
#[derive(Clone, Copy)]
struct Pools {
    constants: *mut u8,
    descriptors: *mut u8,
    geometry: *mut u8,
    commands: *mut u8,
    textures: *mut u8,
    /// Where the sparse slots are written: an alias of their range in
    /// `textures` when the host gives one, else that range itself.
    sparse_writes: *mut u8,
}
// SAFETY: threads write disjoint parts, or atomically, as the GPU's data
// would be written.
unsafe impl Send for Pools {}
unsafe impl Sync for Pools {}

impl Pools {
    fn sparse(&self) -> *mut u8 {
        // SAFETY: inside the texture pool.
        unsafe { self.textures.add(STREAM_SLOTS * SLOT) }
    }
}

/// One draw's constants, as an engine lays them out: 256 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct DrawConstants {
    world: [[f32; 4]; 4],
    view_proj: [[f32; 4]; 4],
    params: [f32; 16],
    ids: [u32; 16],
}

const _: () = assert!(size_of::<DrawConstants>() == 256);

/// A texture descriptor's dwords: 32 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor([u64; 4]);

/// Texture slots being streamed: the GPU must not read them, so a frame
/// leaves them out of what it submits.
struct Streaming {
    in_flight: Mutex<Vec<bool>>,
    streamed: AtomicU32,
}

pub fn run(host: Host, config: TitleConfig) -> i32 {
    let textures = host.alloc(TEXTURES);
    // SAFETY: inside the texture pool.
    let sparse = unsafe { textures.add(STREAM_SLOTS * SLOT) };
    let alias = if config.alias != 0 { host.alias(sparse, SPARSE_SLOTS * SLOT) } else { std::ptr::null_mut() };
    let pools = Pools {
        constants: host.alloc(CONSTANTS),
        descriptors: host.alloc(DESCRIPTORS),
        geometry: host.alloc(GEOMETRY),
        commands: host.alloc(COMMANDS),
        textures,
        sparse_writes: if alias.is_null() { sparse } else { alias },
    };
    host.log(&format!(
        "title: {} workers, {} frames, sparse slots written {}",
        config.workers,
        config.frames,
        if alias.is_null() { "directly" } else { "through an alias" }
    ));

    let threads = config.workers as usize + 1;
    let frame = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(threads));
    let streaming = Arc::new(Streaming { in_flight: Mutex::new(vec![false; STREAM_SLOTS]), streamed: AtomicU32::new(0) });

    let mut joins = Vec::new();
    for t in 0..config.workers as usize {
        let (frame, stop, barrier) = (frame.clone(), stop.clone(), barrier.clone());
        let seed = config.seed;
        joins.push(std::thread::spawn(move || {
            loop {
                barrier.wait();
                if stop.load(Ordering::Acquire) {
                    break;
                }
                record(&pools, frame.load(Ordering::Acquire), t, threads, seed);
                barrier.wait();
            }
        }));
    }
    let streamer = {
        let (frame, stop, streaming) = (frame.clone(), stop.clone(), streaming.clone());
        let seed = config.seed;
        std::thread::spawn(move || stream(host, &pools, &frame, &stop, &streaming, seed))
    };

    let mut ranges = Vec::new();
    for f in 0..config.frames {
        frame.store(f, Ordering::Release);
        barrier.wait();
        record(&pools, f, threads - 1, threads, config.seed);
        barrier.wait();
        // The fences everyone bumped, read back as a title checks them.
        // SAFETY: inside the command pool.
        let fence = unsafe { &*(pools.commands as *const AtomicU32) };
        let _ = fence.load(Ordering::Acquire);

        // What the GPU reads this frame. Holding the lock keeps the streamer
        // from claiming a slot while the host looks at the ranges.
        let in_flight = streaming.in_flight.lock().unwrap();
        ranges.clear();
        let f = f as usize;
        // SAFETY: every range is inside its pool.
        unsafe {
            ranges.push(Range { at: pools.constants.add(f % (CONSTANTS / CONSTANT_FRAME) * CONSTANT_FRAME), bytes: CONSTANT_FRAME });
            ranges.push(Range { at: pools.descriptors, bytes: DESCRIPTORS });
            ranges.push(Range { at: pools.geometry.add(f % (GEOMETRY / GEOMETRY_FRAME) * GEOMETRY_FRAME), bytes: GEOMETRY_FRAME });
            ranges.push(Range { at: pools.commands.add(f % (COMMANDS / COMMAND_FRAME) * COMMAND_FRAME), bytes: COMMAND_FRAME });
            ranges.push(Range { at: pools.sparse(), bytes: SPARSE_SLOTS * SLOT });
            let mut s = 0;
            while s < STREAM_SLOTS {
                if in_flight[s] {
                    s += 1;
                    continue;
                }
                let first = s;
                while s < STREAM_SLOTS && !in_flight[s] {
                    s += 1;
                }
                ranges.push(Range { at: pools.textures.add(first * SLOT), bytes: (s - first) * SLOT });
            }
        }
        host.submit(&ranges);
        drop(in_flight);
    }

    stop.store(true, Ordering::Release);
    barrier.wait();
    for j in joins {
        j.join().unwrap();
    }
    streamer.join().unwrap();
    0
}

/// One thread's share of a frame's GPU data.
fn record(pools: &Pools, frame: u32, t: usize, threads: usize, seed: u64) {
    let mut rng = Rng::new(seed ^ (u64::from(frame) << 20) ^ t as u64);
    let f = frame as usize;
    // SAFETY: each thread writes its own share of each segment; the fences
    // are atomics.
    unsafe {
        write_constants(pools.constants.add(f % (CONSTANTS / CONSTANT_FRAME) * CONSTANT_FRAME), frame, t, threads);
        write_descriptors(pools.descriptors, &mut rng, frame, DESCRIPTOR_WRITES / threads);
        let share = (GEOMETRY_FRAME / threads) & !(64 * KB - 1);
        let segment = pools.geometry.add(f % (GEOMETRY / GEOMETRY_FRAME) * GEOMETRY_FRAME);
        copy_geometry(segment.add(t * share), share, &mut rng, frame);
        let share = (COMMAND_FRAME / threads) & !(4 * KB - 1);
        let segment = pools.commands.add(f % (COMMANDS / COMMAND_FRAME) * COMMAND_FRAME);
        write_commands(pools.commands, segment.add(t * share), share, &mut rng, frame);
        if t == 0 {
            write_sparse(pools.sparse_writes, &mut rng, frame);
        }
        if t == threads - 1 {
            if frame % 97 == 0 {
                rare_update(pools.descriptors, frame);
            }
            if frame % 499 == 250 {
                very_rare_update(pools.constants, frame);
            }
        }
    }
}

#[inline(never)]
unsafe fn write_constants(segment: *mut u8, frame: u32, t: usize, threads: usize) {
    let blocks = CONSTANT_FRAME / size_of::<DrawConstants>();
    let at = segment as *mut DrawConstants;
    let fr = frame as f32;
    let mut i = t;
    while i < blocks {
        let x = i as f32;
        let c = DrawConstants {
            world: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, fr], [0.0, 0.0, 1.0, 0.5], [0.0, 0.0, 0.0, 1.0]],
            view_proj: [[x * 0.01, 0.0, 0.0, 0.0], [0.0, fr * 0.01, 0.0, 0.0], [0.0, 0.0, 1.0, 1.0], [0.0, 0.0, -0.1, 0.0]],
            params: [x, fr, x + fr, x * fr, 0.25, 0.5, 0.75, 1.0, x, x, x, x, fr, fr, fr, fr],
            ids: [i as u32, frame, t as u32, 7, 0, 0, 0, 0, i as u32 ^ frame, 1, 2, 3, 4, 5, 6, 7],
        };
        // SAFETY: inside this frame's segment.
        unsafe { at.add(i).write(c) };
        i += threads;
    }
}

#[inline(never)]
unsafe fn write_descriptors(heap: *mut u8, rng: &mut Rng, frame: u32, count: usize) {
    let slots = DESCRIPTORS / DESCRIPTOR;
    let heap = heap as *mut Descriptor;
    for _ in 0..count {
        let slot = rng.below(slots);
        let d = Descriptor([rng.next(), u64::from(frame) << 32 | slot as u64, 0x8000_0000_0000_0000 | rng.next() >> 16, 0]);
        // SAFETY: inside the heap.
        unsafe { heap.add(slot).write(d) };
    }
}

#[inline(never)]
unsafe fn copy_geometry(dst: *mut u8, bytes: usize, rng: &mut Rng, frame: u32) {
    thread_local! {
        static STAGING: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    STAGING.with_borrow_mut(|staging| {
        if staging.is_empty() {
            *staging = (0..256 * KB).map(|i| (i * 31 % 251) as u8).collect();
        }
        // The CPU's vertices change a little each frame.
        for k in 0..64 {
            let at = rng.below(staging.len() - 8);
            staging[at..at + 8].copy_from_slice(&(u64::from(frame) ^ k).to_le_bytes());
        }
        let mut done = 0;
        while done < bytes {
            let chunk = (4 * KB + rng.below(60 * KB)).min(bytes - done);
            let from = rng.below(staging.len() - chunk + 1);
            // SAFETY: inside this thread's share of the segment.
            unsafe { std::ptr::copy_nonoverlapping(staging.as_ptr().add(from), dst.add(done), chunk) };
            done += chunk;
        }
    });
}

#[inline(never)]
unsafe fn write_commands(pool: *mut u8, share: *mut u8, bytes: usize, rng: &mut Rng, frame: u32) {
    // Fences and a lock-free list head at the start of the pool, as the
    // GPU and the title both look at them.
    // SAFETY: the first 64 bytes of the pool, aligned.
    let (fence, head, owner) = unsafe {
        (&*(pool as *const AtomicU32), &*(pool.add(8) as *const AtomicU64), &*(pool.add(16) as *const AtomicU64))
    };
    let words = share as *mut u32;
    let count = bytes / 4;
    let mut at = 0;
    let mut packets = 0u32;
    while at + 16 < count {
        let payload = 1 + rng.below(14);
        // SAFETY: inside this thread's share.
        unsafe {
            words.add(at).write(0xC000_0000 | (payload as u32) << 16 | packets & 0xFFFF);
            for k in 0..payload {
                words.add(at + 1 + k).write(frame.wrapping_mul(2654435761) ^ (k as u32));
            }
        }
        at += 1 + payload;
        packets += 1;
        if packets % 64 == 0 {
            fence.fetch_add(1, Ordering::AcqRel);
        }
    }
    let seen = head.load(Ordering::Acquire);
    let _ = head.compare_exchange(seen, seen.wrapping_add(u64::from(frame)), Ordering::AcqRel, Ordering::Acquire);
    owner.swap(u64::from(frame), Ordering::AcqRel);
    // SAFETY: inside the share, which is larger than 64 KiB.
    unsafe { straddle(share, bytes, frame) };
}

/// Stores that cross a 4 KiB and a 64 KiB page: half of each lands in the
/// next page.
#[inline(never)]
unsafe fn straddle(share: *mut u8, bytes: usize, frame: u32) {
    let mut at = 64 * KB - 3;
    while at + 8 < bytes {
        // SAFETY: inside the share.
        unsafe { (share.add(at) as *mut u64).write_unaligned(u64::from(frame) * 0x0101_0101_0101_0101) };
        at += 64 * KB + 4 * KB;
    }
}

#[inline(never)]
unsafe fn write_sparse(sparse: *mut u8, rng: &mut Rng, frame: u32) {
    let tiles = SPARSE_SLOTS * SLOT / TILE;
    for _ in 0..32 {
        // SAFETY: a tile inside the sparse slots.
        unsafe { tile_avx2(sparse.add(rng.below(tiles) * TILE), frame) };
    }
    for _ in 0..16 {
        // SAFETY: as above.
        unsafe { tile_stream(sparse.add(rng.below(tiles) * TILE), frame) };
    }
}

#[target_feature(enable = "avx2")]
unsafe fn tile_avx2(tile: *mut u8, frame: u32) {
    use std::arch::x86_64::*;
    let v = _mm256_set1_epi32(frame as i32);
    let step = _mm256_set_epi32(7, 6, 5, 4, 3, 2, 1, 0);
    let mut k = 0;
    while k < TILE {
        // SAFETY: inside the tile.
        unsafe { _mm256_storeu_si256(tile.add(k) as *mut __m256i, _mm256_add_epi32(v, step)) };
        k += 32;
    }
}

unsafe fn tile_stream(tile: *mut u8, frame: u32) {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is part of x86-64.
    let v = unsafe { _mm_set1_epi32(!(frame as i32)) };
    let mut k = 0;
    while k < TILE {
        // SAFETY: inside the tile, which is 16-byte aligned.
        unsafe { _mm_stream_si128(tile.add(k) as *mut __m128i, v) };
        k += 16;
    }
    // SAFETY: as above.
    unsafe { _mm_sfence() };
}

#[inline(never)]
unsafe fn rare_update(heap: *mut u8, frame: u32) {
    let heap = heap as *mut u32;
    for k in 0..2048 {
        // SAFETY: inside the descriptor heap.
        unsafe { std::ptr::write_volatile(heap.add(k * 997 % (DESCRIPTORS / 4)), frame ^ k as u32) };
    }
}

#[inline(never)]
unsafe fn very_rare_update(constants: *mut u8, frame: u32) {
    // SAFETY: the last 256 bytes of every segment of the ring.
    unsafe {
        for s in 0..CONSTANTS / CONSTANT_FRAME {
            let at = constants.add(s * CONSTANT_FRAME + CONSTANT_FRAME - 256) as *mut u16;
            for k in 0..128 {
                std::ptr::write_volatile(at.add(k), (frame as u16).wrapping_add(k as u16));
            }
        }
    }
}

/// The streaming thread: fills texture slots while frames run.
fn stream(host: Host, pools: &Pools, frame: &AtomicU32, stop: &AtomicBool, streaming: &Streaming, seed: u64) {
    let mut rng = Rng::new(seed ^ 0x5157);
    let mut staging = vec![0u8; SLOT];
    let mut n = 0u64;
    while !stop.load(Ordering::Acquire) {
        if streaming.streamed.load(Ordering::Relaxed) >= (frame.load(Ordering::Acquire) + 1) * STREAMED_PER_FRAME {
            std::thread::yield_now();
            continue;
        }
        let slot = {
            let mut in_flight = streaming.in_flight.lock().unwrap();
            let mut slot = rng.below(STREAM_SLOTS);
            while in_flight[slot] {
                slot = (slot + 1) % STREAM_SLOTS;
            }
            in_flight[slot] = true;
            slot
        };
        // SAFETY: the slot is inside the pool and claimed.
        let dst = unsafe { pools.textures.add(slot * SLOT) };
        match n % 3 {
            // DirectStorage: the platform writes the slot.
            0 => host.stream_read(dst, SLOT, seed ^ n),
            // The title decompresses into it.
            1 => {
                for (i, b) in staging.iter_mut().enumerate() {
                    *b = (i as u64 ^ n) as u8;
                }
                // SAFETY: a slot's worth of bytes into a claimed slot.
                unsafe { rep_movsb(dst, staging.as_ptr(), SLOT) };
            }
            // Cleared, then a header.
            _ => {
                // SAFETY: as above.
                unsafe {
                    rep_stosq(dst as *mut u64, n, SLOT / 8);
                    (dst as *mut [u64; 4]).write([n, slot as u64, 0xDD5, 1]);
                }
            }
        }
        n += 1;
        streaming.in_flight.lock().unwrap()[slot] = false;
        streaming.streamed.fetch_add(1, Ordering::Release);
    }
}

unsafe fn rep_movsb(dst: *mut u8, src: *const u8, n: usize) {
    // SAFETY: the caller gives `n` bytes at each.
    unsafe {
        std::arch::asm!("rep movsb", inout("rdi") dst => _, inout("rsi") src => _, inout("rcx") n => _,
            options(nostack, preserves_flags));
    }
}

unsafe fn rep_stosq(dst: *mut u64, value: u64, n: usize) {
    // SAFETY: the caller gives `n` u64s at `dst`.
    unsafe {
        std::arch::asm!("rep stosq", inout("rdi") dst => _, inout("rcx") n => _, in("rax") value,
            options(nostack, preserves_flags));
    }
}
