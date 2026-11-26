//! Torture cases: each breaks one assumption a tracker makes. They are
//! contrived on purpose; a real title may never do most of them.
//!
//! The title checks what it can itself (a value read back, an API's
//! result, its own stack walk) and reports a problem with `Host::fail`; the
//! host's oracle checks the GPU's copy of everything submitted. A case
//! that needs something the host does not have reports `Host::skip`.
//!
//! See `xbc cases` for the list and what each does.

use crate::asm;
use crate::{Host, Rng};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use xbc_abi::{EXTERNAL_SECTION, EXTERNAL_WRITE_PROCESS_MEMORY, FAILED, TitleConfig, UNSUPPORTED};

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;
const PAGE: usize = 4096;

type Handle = *mut c_void;

// Windows, as the title imports it (by name, through its import table:
// what the host's hooks rebind).
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
    fn ReadFile(h: Handle, buf: *mut u8, n: u32, read: *mut u32, ovl: *mut Overlapped) -> i32;
    fn SetFilePointerEx(h: Handle, to: i64, new: *mut i64, how: u32) -> i32;
    fn GetOverlappedResult(h: Handle, ovl: *mut Overlapped, n: *mut u32, wait: i32) -> i32;
    fn CreateEventW(sa: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn DeleteFileW(name: *const u16) -> i32;
    fn GetLastError() -> u32;
    fn WriteProcessMemory(p: Handle, base: *mut c_void, buf: *const c_void, n: usize, written: *mut usize) -> i32;
    fn GetWriteWatch(flags: u32, base: *const c_void, size: usize, addrs: *mut *mut c_void, count: *mut usize, gran: *mut u32) -> u32;
    fn VirtualProtect(at: *const c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> i32;
    fn VirtualAlloc(at: *const c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut c_void;
    fn RemoveVectoredExceptionHandler(h: *mut c_void) -> u32;
    fn SuspendThread(h: Handle) -> u32;
    fn ResumeThread(h: Handle) -> u32;
    fn GetThreadContext(h: Handle, ctx: *mut Context) -> i32;
    fn SetThreadContext(h: Handle, ctx: *const Context) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentThread() -> Handle;
    fn FlushInstructionCache(p: Handle, at: *const c_void, n: usize) -> i32;
    fn QueryThreadCycleTime(h: Handle, out: *mut u64) -> i32;
    fn QueryProcessCycleTime(h: Handle, out: *mut u64) -> i32;
    fn RtlFillMemory(at: *mut c_void, n: usize, fill: u8);
    fn lstrcpynA(dst: *mut u8, src: *const u8, max: i32) -> *mut u8;
    fn MultiByteToWideChar(cp: u32, flags: u32, src: *const u8, len: i32, dst: *mut u16, cap: i32) -> i32;
    fn QueryPerformanceCounter(out: *mut i64) -> i32;
    fn GetSystemTimePreciseAsFileTime(out: *mut u64);
    fn GetModuleHandleExW(flags: u32, at: *const u16, module: *mut usize) -> i32;
    fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, history: *mut c_void) -> *mut RuntimeFunction;
    fn RtlVirtualUnwind(
        kind: u32,
        base: u64,
        pc: u64,
        entry: *mut RuntimeFunction,
        ctx: *mut Context,
        data: *mut *mut c_void,
        frame: *mut u64,
        ptrs: *mut c_void,
    ) -> *mut c_void;
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQueryInformationThread(h: Handle, class: u32, out: *mut c_void, bytes: u32, written: *mut u32) -> i32;
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: Handle,
}

#[repr(C)]
struct RuntimeFunction {
    begin: u32,
    end: u32,
    unwind: u32,
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    record: *mut ExceptionRecord,
    address: *mut c_void,
    parameters: u32,
    information: [usize; 15],
}

#[repr(C)]
struct ExceptionPointers {
    record: *mut ExceptionRecord,
    context: *mut Context,
}

/// The x64 CONTEXT, with the 16-byte alignment Windows needs.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Context {
    home: [u64; 6],
    flags: u32,
    mxcsr: u32,
    segments: [u16; 6],
    eflags: u32,
    debug: [u64; 6],
    rax: u64,
    rcx: u64,
    rdx: u64,
    rbx: u64,
    rsp: u64,
    rbp: u64,
    rsi: u64,
    rdi: u64,
    r8_15: [u64; 8],
    rip: u64,
    rest: [u8; 976],
}

const _: () = assert!(size_of::<Context>() == 1232);
const CONTEXT_FULL: u32 = 0x10_000B;
const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

fn blank_context() -> Context {
    // SAFETY: plain data.
    let mut c: Context = unsafe { std::mem::zeroed() };
    c.flags = CONTEXT_FULL;
    c
}

fn at(p: *mut u8, offset: usize) -> *mut u8 {
    // SAFETY: callers stay inside their pools.
    unsafe { p.add(offset) }
}

fn read32(p: *mut u8) -> u32 {
    // SAFETY: graphics memory the case owns.
    unsafe { std::ptr::read_volatile(p as *const u32) }
}

fn expect(h: &Host, what: &str, got: u64, want: u64) {
    if got != want {
        h.fail(&format!("{what}: read {got:#x}, expected {want:#x}"));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn run(name: &str, h: Host, config: &TitleConfig) -> Option<()> {
    let f = config.frames;
    match name {
        "jump_table" => jump_table(&h, f),
        "computed_jump" => computed_jump(&h, f),
        "manual_return" => manual_return(&h, f),
        "exception_resume" => exception_resume(&h, f),
        "tail_store" => tail_store(&h, f),
        "bit_ops" => bit_ops(&h, f),
        "exotic_stores" => exotic_stores(&h, f),
        "gs_store" => gs_store(&h, f),
        "jit" => jit(&h, f),
        "red_zone" => red_zone(&h, f),
        "self_check" => self_check(&h, f),
        "saved_context" => saved_context(&h, f),
        "stack_walk" => stack_walk(&h, f, config.workers.clamp(1, 4)),
        "string_edge" => string_edge(&h, f),
        "hammer" => hammer(&h, f),
        "block_start" => block_start(&h, f),
        "leaf_piece" => leaf_piece(&h, f),
        "stack_in_gpu" => stack_in_gpu(&h, f),
        "alias_multi" => alias_multi(&h, f),
        "remap" => remap(&h, f),
        "external_section" => external(&h, f, EXTERNAL_SECTION),
        "external_wpm" => external(&h, f, EXTERNAL_WRITE_PROCESS_MEMORY),
        "self_wpm" => self_wpm(&h, f),
        "file_read" => file_read(&h, f),
        "syscall_out" => syscall_out(&h, f),
        "decommit" => decommit(&h, f),
        "title_writewatch" => title_writewatch(&h, f),
        "title_protect" => title_protect(&h, f),
        "system_code" => system_code(&h, f),
        "many_sites" => many_sites(&h, f),
        "huge_sparse" => huge_sparse(&h, f),
        "fault_storm" => fault_storm(&h, f),
        _ => return None,
    }
    Some(())
}

// --- Control flow into what a patch overwrites -----------------------------

fn jump_table(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        let v = f * 10;
        for case in 0..4u64 {
            let dst = at(pool, case as usize * PAGE);
            // SAFETY: a page of the pool.
            let r = unsafe { asm::xbc_jt(dst as *mut u32, case, v) };
            let (ret, want): (u32, &[(usize, u32)]) = match case {
                0 => (v + 2, &[(0, v), (4, v + 1), (8, v + 2)]),
                1 => (v + 2, &[(4, v + 1), (8, v + 2)]),
                2 => (v + 1, &[(8, v + 1)]),
                _ => (v, &[(8, v)]),
            };
            expect(h, &format!("case {case} result"), r.into(), ret.into());
            for &(o, w) in want {
                expect(h, &format!("case {case} [+{o}]"), read32(at(dst, o)).into(), w.into());
            }
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn computed_jump(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    // SAFETY: data the assembly defines.
    let [store, land] = unsafe { asm::xbc_cj_offsets };
    for f in 0..frames {
        let v = f * 10;
        // SAFETY: pages of the pool.
        let r = unsafe { asm::xbc_cj(pool as *mut u32, store, v) };
        expect(h, "entered at the store", r.into(), (v + 1).into());
        expect(h, "[0]", read32(pool).into(), v.into());
        let p1 = at(pool, PAGE);
        // SAFETY: as above.
        let r = unsafe { asm::xbc_cj(p1 as *mut u32, land, v) };
        expect(h, "entered after the store", r.into(), (v + 1).into());
        expect(h, "[4]", read32(at(p1, 4)).into(), (v + 1).into());
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn manual_return(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        let v = f * 10;
        // SAFETY: pages of the pool.
        unsafe {
            expect(h, "a", asm::xbc_mr_a(pool as *mut u32, v).into(), (v + 1).into());
            let p1 = at(pool, PAGE);
            expect(h, "b", asm::xbc_mr_b(p1 as *mut u32, v).into(), (v + 1).into());
            expect(h, "b [8]", read32(at(p1, 8)).into(), v.into());
            expect(h, "b [4]", read32(at(p1, 4)).into(), (v + 1).into());
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

unsafe extern "system" fn resume_handler(info: *mut ExceptionPointers) -> i32 {
    // SAFETY: the system's record and context.
    unsafe {
        let (r, c) = (&*(*info).record, &mut *(*info).context);
        if r.code == 0xC000_001D && c.rip == asm::xbc_er_fault as *const () as u64 {
            c.rip = asm::xbc_er_resume as *const () as u64;
            return CONTINUE_EXECUTION;
        }
    }
    CONTINUE_SEARCH
}

fn exception_resume(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    // SAFETY: a handler that outlives its use.
    let handler = unsafe { AddVectoredExceptionHandler(1, resume_handler) };
    for f in 0..frames {
        let v = f * 10;
        // SAFETY: pages of the pool.
        unsafe {
            expect(h, "straight", asm::xbc_er(pool as *mut u32, v).into(), (v + 1).into());
            let p1 = at(pool, PAGE);
            expect(h, "resumed", asm::xbc_er_fault(p1 as *mut u32, v).into(), (v + 1).into());
            expect(h, "resumed [4]", read32(at(p1, 4)).into(), (v + 1).into());
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
    // SAFETY: the handler added above.
    unsafe { RemoveVectoredExceptionHandler(handler) };
}

fn tail_store(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        let v = u64::from(f) * 0x0101_0101_0101 + 7;
        let p = at(pool, (f as usize % 8) * PAGE);
        // SAFETY: a page of the pool.
        unsafe {
            asm::xbc_ts1(p, v);
            asm::xbc_ts2(p, v);
            asm::xbc_ts3(p, v);
            asm::xbc_ts4(p, v);
            expect(h, "u32", read32(p).into(), v & 0xFFFF_FFFF);
            expect(h, "u16", std::ptr::read_volatile(at(p, 8) as *const u16).into(), v & 0xFFFF);
            expect(h, "u8", std::ptr::read_volatile(at(p, 16)).into(), v & 0xFF);
            expect(h, "u64", std::ptr::read_volatile(at(p, 24) as *const u64), v);
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn bit_ops(h: &Host, frames: u32) {
    let pool = h.alloc(4 * MB);
    let base = at(pool, 2 * MB);
    // SAFETY: the pool's lower half, for btr to clear.
    unsafe { std::ptr::write_bytes(pool, 0xFF, 2 * MB) };
    for f in 0..frames {
        let k = i64::from(f);
        // SAFETY: every bit offset stays within the pool.
        unsafe {
            asm::xbc_bts64(base, 70_000 + (k % 512));
            asm::xbc_btr32(base, -100 - (k % 256) as i32 * 33);
            asm::xbc_btc16(base, -30_000);
            asm::xbc_btc64(base, 8_000_000);
            asm::xbc_btc64(base, -8_000_000 - 1);
            let word = std::ptr::read_volatile(at(base, 1_000_000) as *const u64);
            expect(h, "btc64 bit after toggling", (word >> 0) & 1, u64::from(f % 2 == 0));
        }
        h.submit_ranges(&[(pool, 4 * MB)]);
    }
}

// --- Stores a barrier has to understand --------------------------------------

static LANES: [u32; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

#[target_feature(enable = "avx2,f16c")]
unsafe fn exotic_vector(p: *mut u8, v: u64) {
    // SAFETY: a page of the pool.
    unsafe {
        std::arch::asm!(
            "vmovq xmm1, {v}",
            "vpbroadcastq ymm1, xmm1",
            "vpextrd dword ptr [{p}], xmm1, 1",
            "vextracti128 xmmword ptr [{p} + 16], ymm1, 1",
            "vcvtps2ph xmmword ptr [{p} + 32], ymm1, 0",
            "vmovhps qword ptr [{p} + 48], xmm1",
            "vmaskmovps ymmword ptr [{p} + 64], ymm1, ymm1",
            p = in(reg) p, v = in(reg) v, out("ymm1") _,
        );
    }
}

#[target_feature(enable = "avx512f")]
unsafe fn exotic_512(p: *mut u8, scatter: *mut u8, v: u64) {
    // SAFETY: a page of the pool, and sixteen pages for the scatter.
    unsafe {
        std::arch::asm!(
            "vpbroadcastq zmm4, {v}",
            "mov {t:e}, 0x5555",
            "kmovw k1, {t:e}",
            "vmovdqu32 zmmword ptr [{p}]{{k1}}, zmm4",
            "vpcompressd zmmword ptr [{p} + 256]{{k1}}, zmm4",
            "mov {t:e}, 1024",
            "vpbroadcastd zmm5, {t:e}",
            "vpmulld zmm5, zmm5, zmmword ptr [{lanes}]",
            "kxnorw k2, k2, k2",
            "vpscatterdd dword ptr [{s} + zmm5*4]{{k2}}, zmm4",
            v = in(reg) v, t = out(reg) _, p = in(reg) p, s = in(reg) scatter, lanes = in(reg) LANES.as_ptr(),
            out("zmm4") _, out("zmm5") _, out("k1") _, out("k2") _,
        );
    }
}

fn has_clzero() -> bool {
    std::arch::x86_64::__cpuid(0x8000_0008).ebx & 1 != 0
}

unsafe fn exotic(p: *mut u8, f: u32) {
    let page = |k: usize| at(p, k * PAGE);
    let v = u64::from(f).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let fv = f64::from(f) + 0.5;
    // SAFETY: each op writes its own page of the pool.
    unsafe {
        std::arch::asm!("movq xmm0, {v}", "xsave64 [{p}]", v = in(reg) v, p = in(reg) page(0), in("eax") -1i32, in("edx") -1i32, out("xmm0") _);
        std::arch::asm!("fxsave64 [{p}]", p = in(reg) page(1));
        std::arch::asm!(
            "fld qword ptr [{s}]", "fnstenv [{p}]", "fstp tbyte ptr [{p} + 64]",
            "fld qword ptr [{s}]", "fistp qword ptr [{p} + 128]",
            s = in(reg) &fv, p = in(reg) page(2),
            out("st(0)") _, out("st(1)") _, out("st(2)") _, out("st(3)") _, out("st(4)") _, out("st(5)") _, out("st(6)") _, out("st(7)") _,
        );
        if std::arch::is_x86_feature_detected!("movbe") {
            std::arch::asm!("movbe qword ptr [{p}], {v}", p = in(reg) page(3), v = in(reg) v);
        }
        std::arch::asm!(
            "mov rax, qword ptr [{p}]", "mov rdx, qword ptr [{p} + 8]",
            "xchg {t}, rbx", "lock cmpxchg16b xmmword ptr [{p}]", "mov rbx, {t}",
            p = in(reg) page(4), t = inout(reg) v => _, in("rcx") !v, out("rax") _, out("rdx") _,
        );
        std::arch::asm!(
            "bt {f}, 0", "setc byte ptr [{p}]", "setnc byte ptr [{p} + 1]",
            "shld qword ptr [{p} + 8], {v}, 7", "ror qword ptr [{p} + 16], 3", "not qword ptr [{p} + 24]",
            "inc dword ptr [{p} + 32]", "lock or dword ptr [{p} + 36], {v:e}", "adc dword ptr [{p} + 40], {v:e}",
            "xchg qword ptr [{p} + 48], {x}", "lock xadd qword ptr [{p} + 56], {y}", "movnti qword ptr [{p} + 64], {v}",
            "mov rax, 1", "cmpxchg qword ptr [{p} + 72], {v}",
            f = in(reg) u64::from(f), p = in(reg) page(5), v = in(reg) v, x = inout(reg) v => _, y = inout(reg) v => _, out("rax") _,
        );
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("f16c") {
            exotic_vector(page(6), v);
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            exotic_512(page(7), page(8), v);
        }
        if has_clzero() {
            std::arch::asm!("clzero", in("rax") at(page(24), 192));
        }
        std::arch::asm!("movq xmm2, {v}", "pcmpeqb xmm3, xmm3", "maskmovdqu xmm2, xmm3", in("rdi") page(25), v = in(reg) v, out("xmm2") _, out("xmm3") _);
        std::arch::asm!("push {v}", "pop qword ptr [{p}]", v = in(reg) v, p = in(reg) page(26));
        // mov qword ptr cs:[rdi + 0x100], 0x11223344 with four cs prefixes: 15 bytes.
        std::arch::asm!(".byte 0x2e,0x2e,0x2e,0x2e,0x48,0xc7,0x87,0x00,0x01,0x00,0x00,0x44,0x33,0x22,0x11", in("rdi") page(27));
        let src = [v, !v];
        std::arch::asm!("stosd", inout("rdi") page(28) => _, in("eax") f);
        std::arch::asm!("movsq", inout("rdi") at(page(28), 64) => _, inout("rsi") src.as_ptr() => _);
    }
}

fn exotic_stores(h: &Host, frames: u32) {
    let pool = h.alloc(64 * PAGE);
    for f in 0..frames {
        if f % 2 == 1 {
            // A known pattern between frames, so an op that writes the same
            // bytes every time still changes the page.
            // SAFETY: the pool.
            unsafe { std::ptr::write_bytes(pool, 0xAB, 64 * PAGE) };
        } else {
            // SAFETY: the pool.
            unsafe { exotic(pool, f) };
        }
        h.submit_ranges(&[(pool, 64 * PAGE)]);
    }
}

fn gs_store(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        for k in 0..4 {
            let dst = at(pool, k * PAGE + (f as usize % 64) * 16);
            // SAFETY: gs: is the TEB; base + (dst - base) is dst.
            unsafe {
                std::arch::asm!(
                    "mov {t}, qword ptr gs:[0x30]", "mov {o}, {d}", "sub {o}, {t}",
                    "mov dword ptr gs:[{o}], {v:e}", "mov qword ptr gs:[{o} + 8], {w}",
                    t = out(reg) _, o = out(reg) _, d = in(reg) dst, v = in(reg) f, w = in(reg) u64::from(f) << 32 | k as u64,
                );
            }
            expect(h, "gs store", read32(dst).into(), f.into());
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

/// Two layouts of the same function: (code, offsets it writes).
fn jit_code(version: u32, code_at: u64, pool: u64) -> (Vec<u8>, [usize; 3]) {
    let (pad, short, long, rel) = if version == 0 { (0, 0x40u8, 0x1000u32, 0x2000u64) } else { (7, 0x7C, 0x3000, 0x4000) };
    let mut c = vec![0x90; pad];
    c.extend_from_slice(&[0x89, 0x51, short]); // mov [rcx+short], edx
    c.extend_from_slice(&[0x89, 0x91]); // mov [rcx+long], edx
    c.extend_from_slice(&long.to_le_bytes());
    let next = code_at + c.len() as u64 + 6;
    c.extend_from_slice(&[0x89, 0x15]); // mov [rip+disp], edx
    c.extend_from_slice(&((pool + rel).wrapping_sub(next) as i32).to_le_bytes());
    c.push(0xC3);
    (c, [short as usize, long as usize, rel as usize])
}

fn jit(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    // Executable memory just below graphics memory, so RIP-relative stores
    // reach it.
    let mut code = std::ptr::null_mut();
    for k in 1..8u64 {
        // SAFETY: fresh memory at a hint.
        code = unsafe { VirtualAlloc((pool as u64 - k * (256 << 20)) as *const c_void, 64 * KB, 0x3000, 0x40) };
        if !code.is_null() {
            break;
        }
    }
    if code.is_null() {
        h.skip("no executable memory near graphics memory");
        return;
    }
    let mut offsets = [0; 3];
    for f in 0..frames {
        if f % 10 == 0 {
            let (bytes, o) = jit_code((f / 10) % 2, code as u64, pool as u64);
            // SAFETY: our own executable buffer.
            unsafe {
                std::ptr::write_bytes(code as *mut u8, 0xCC, 256);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), code as *mut u8, bytes.len());
                FlushInstructionCache(GetCurrentProcess(), code, 256);
            }
            offsets = o;
        }
        // SAFETY: the generated code's ABI is (dst, value).
        let func: unsafe extern "C" fn(*mut u8, u32) = unsafe { std::mem::transmute(code) };
        unsafe { func(pool, f) };
        for o in offsets {
            expect(h, &format!("jit [+{o:#x}]"), read32(at(pool, o)).into(), f.into());
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn red_zone(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        // SAFETY: a page of the pool.
        if unsafe { asm::xbc_rz(at(pool, (f as usize % 16) * PAGE), u64::from(f) | 0x5A00_0000_0000) } == 0 {
            h.fail("a value below rsp did not survive the store");
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn self_check(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    let (from, to) = (asm::xbc_sc as *const () as usize, asm::xbc_sc_end as *const () as usize);
    // SAFETY: the function's own bytes.
    let code = || fnv(unsafe { std::slice::from_raw_parts(from as *const u8, to - from) });
    let first = code();
    for f in 0..frames {
        // SAFETY: a page of the pool.
        unsafe { asm::xbc_sc(at(pool, (f as usize % 8) * PAGE), f) };
        if code() != first {
            h.fail("the title's own code changed");
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

// --- Threads that do unusual things to each other ---------------------------

struct Shared(*mut u8);
// SAFETY: graphics memory addresses, shared as titles share them.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn saved_context(h: &Host, frames: u32) {
    use std::os::windows::io::AsRawHandle;
    let pool = h.alloc(64 * KB);
    let stop = Arc::new(AtomicU8::new(0));
    let count = Arc::new(AtomicU32::new(0));
    let heap = Box::leak(Box::new(0u32)) as *mut u32 as usize;
    let worker = {
        let (stop, count) = (stop.clone(), count.clone());
        std::thread::spawn(move || {
            // SAFETY: a heap word, a flag and a counter that outlive the loop.
            unsafe { asm::xbc_spin(heap as *mut u32, 0, stop.as_ptr() as *const u8, count.as_ptr()) };
        })
    };
    let handle = worker.as_raw_handle() as Handle;
    while count.load(Ordering::Relaxed) < 10_000 {
        std::thread::yield_now();
    }
    // Save where the worker is, many times, before the store is patched.
    let mut saved = Vec::new();
    for _ in 0..64 {
        let mut c = blank_context();
        // SAFETY: our own worker thread.
        unsafe {
            SuspendThread(handle);
            GetThreadContext(handle, &mut c);
            ResumeThread(handle);
        }
        saved.push(c);
        std::thread::sleep(std::time::Duration::from_micros(300));
    }
    let one = AtomicU8::new(1);
    let mut scratch = 0u32;
    for f in 0..frames {
        // The same loop, once, on graphics memory: the store faults and is
        // patched while the worker runs it.
        // SAFETY: a page of the pool.
        unsafe { asm::xbc_spin(at(pool, (f as usize % 16) * PAGE) as *mut u32, f, one.as_ptr() as *const u8, &mut scratch) };
        // XBC_NO_REWIND=1: only patch while the worker runs the span (the
        // patcher has to move it out), without rewinding it afterwards.
        if f == 0 && std::env::var_os("XBC_NO_REWIND").is_none() {
            // Rewind the worker to each saved point.
            for c in &saved {
                let before = count.load(Ordering::Relaxed);
                // SAFETY: as above; the context is the worker's own.
                unsafe {
                    SuspendThread(handle);
                    SetThreadContext(handle, c);
                    ResumeThread(handle);
                }
                let began = std::time::Instant::now();
                while count.load(Ordering::Relaxed) == before && began.elapsed().as_millis() < 500 {
                    std::thread::yield_now();
                }
                if count.load(Ordering::Relaxed) == before {
                    h.fail("the rewound worker stopped running");
                    break;
                }
            }
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
    stop.store(1, Ordering::Release);
    worker.join().unwrap();
}

#[inline(never)]
fn stack_hot(p: *mut u8, i: u32) {
    for k in 0..64usize {
        // SAFETY: inside the pool.
        unsafe { std::ptr::write_volatile(at(p, (k * 1031 + i as usize * 7) % (60 * KB)) as *mut u32, i ^ k as u32) };
    }
}

#[inline(never)]
fn stack_worker(p: Arc<Shared>, stop: Arc<AtomicU8>, lock: Arc<RwLock<()>>, running: Arc<AtomicU32>) {
    running.fetch_add(1, Ordering::AcqRel);
    let mut i = 0u32;
    while stop.load(Ordering::Relaxed) == 0 {
        let _g = lock.read().unwrap();
        for _ in 0..16 {
            stack_hot(p.0, i);
            i = i.wrapping_add(1);
        }
    }
}

/// Walks a stopped thread's stack to `stack_worker`. Ok, or the RIPs the
/// walk went through.
fn walk(mut c: Context, worker: (u64, u64)) -> Result<(), [u64; 8]> {
    let mut chain = [0u64; 8];
    for n in 0..64 {
        if n < 8 {
            chain[n] = c.rip;
        }
        if c.rip >= worker.0 && c.rip < worker.1 {
            return Ok(());
        }
        let mut base = 0u64;
        // SAFETY: lookups and unwinding on a copy of a stopped thread's
        // context; its stack stays valid while it is stopped.
        unsafe {
            let entry = RtlLookupFunctionEntry(c.rip, &mut base, std::ptr::null_mut());
            if entry.is_null() {
                c.rip = std::ptr::read(c.rsp as *const u64);
                c.rsp += 8;
            } else {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                RtlVirtualUnwind(0, base, c.rip, entry, &mut c, &mut data, &mut frame, std::ptr::null_mut());
            }
        }
        if c.rip == 0 {
            return Err(chain);
        }
    }
    Err(chain)
}

/// "module+offset" for an address, for messages.
fn where_(at: u64) -> String {
    let mut module = 0usize;
    // SAFETY: a lookup without a reference.
    if at != 0 && unsafe { GetModuleHandleExW(6, at as *const u16, &mut module) } != 0 {
        let mut name = [0u16; 260];
        #[link(name = "kernel32", kind = "raw-dylib")]
        unsafe extern "system" {
            fn GetModuleFileNameW(m: usize, name: *mut u16, n: u32) -> u32;
        }
        // SAFETY: a module handle and a buffer.
        let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), 260) } as usize;
        let path = String::from_utf16_lossy(&name[..n]);
        let file = path.rsplit('\\').next().unwrap_or("").to_string();
        format!("{file}+{:#x}", at - module as u64)
    } else {
        format!("{at:#x}")
    }
}

fn stack_walk(h: &Host, frames: u32, workers: u32) {
    use std::os::windows::io::AsRawHandle;
    let pool = Arc::new(Shared(h.alloc(64 * KB)));
    let stop = Arc::new(AtomicU8::new(0));
    let lock = Arc::new(RwLock::new(()));
    let mut base = 0;
    // SAFETY: the function table entry of our own function.
    let entry = unsafe { RtlLookupFunctionEntry(stack_worker as *const () as u64, &mut base, std::ptr::null_mut()) };
    if entry.is_null() {
        h.skip("no function table entry for the worker");
        return;
    }
    // SAFETY: as above.
    let worker_range = unsafe { (base + u64::from((*entry).begin), base + u64::from((*entry).end)) };
    let running = Arc::new(AtomicU32::new(0));
    let threads: Vec<_> = (0..workers)
        .map(|_| {
            let (p, s, l, r) = (pool.clone(), stop.clone(), lock.clone(), running.clone());
            std::thread::spawn(move || stack_worker(p, s, l, r))
        })
        .collect();
    // Sample only threads that are in their loop: one still starting is in
    // the loader's code, not under stack_worker yet.
    while running.load(Ordering::Acquire) < workers {
        std::thread::yield_now();
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    let handles: Vec<Handle> = threads.iter().map(|t| t.as_raw_handle() as Handle).collect();
    let mut failures = 0;
    let mut first_bad = [0u64; 8];
    let mut contexts = vec![blank_context(); 1];
    for f in 0..frames {
        for s in 0..200 {
            let t = handles[s % handles.len()];
            contexts[0] = blank_context();
            // SAFETY: our own worker thread, resumed right after.
            let ok = unsafe {
                SuspendThread(t);
                let got = GetThreadContext(t, &mut contexts[0]) != 0;
                let r = if got { walk(contexts[0], worker_range) } else { Ok(()) };
                ResumeThread(t);
                r
            };
            if let Err(chain) = ok {
                failures += 1;
                if first_bad[0] == 0 {
                    first_bad = chain;
                }
            }
        }
        let _w = lock.write().unwrap();
        let p = pool.0;
        h.submit_ranges(&[(p, 64 * KB)]);
        let _ = f;
    }
    stop.store(1, Ordering::Release);
    for t in threads {
        t.join().unwrap();
    }
    if failures > 0 {
        let chain: Vec<String> = first_bad.iter().take_while(|&&r| r != 0).map(|&r| where_(r)).collect();
        h.fail(&format!("{failures} stack walks of a stopped worker went wrong; the first went {}", chain.join(" <- ")));
    }
}

/// `rep movsb` with the direction flag set as asked.
unsafe fn movsb(dst: *mut u8, src: *const u8, n: usize, down: bool) {
    // SAFETY: the caller's ranges.
    unsafe {
        if down {
            std::arch::asm!("std", "rep movsb", "cld", inout("rdi") dst => _, inout("rsi") src => _, inout("rcx") n => _);
        } else {
            std::arch::asm!("rep movsb", inout("rdi") dst => _, inout("rsi") src => _, inout("rcx") n => _);
        }
    }
}

fn string_edge(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    let alias = h.alias(pool, 64 * KB);
    const N: usize = 16 * KB;
    for f in 0..frames {
        let mut m: Vec<u8> = (0..N).map(|i| (i * 7 + f as usize) as u8).collect();
        // SAFETY: all offsets are inside the first 16 KiB of the pool.
        unsafe {
            std::ptr::copy_nonoverlapping(m.as_ptr(), pool, N);
            // Backwards and overlapping (a memmove downwards).
            movsb(at(pool, 1100 + 2999), at(pool, 1000 + 2999), 3000, true);
            m.copy_within(1000..4000, 1100);
            // Forwards with the destination one byte ahead: replicates.
            movsb(at(pool, 5001), at(pool, 5000), 2000, false);
            for k in 0..2000 {
                m[5001 + k] = m[5000 + k];
            }
            // rep stosw downwards.
            let w = (f as u16).wrapping_mul(31) | 1;
            std::arch::asm!("std", "rep stosw", "cld", inout("rdi") at(pool, 9000) => _, inout("rcx") 500usize => _, in("ax") w);
            for k in 0..500 {
                m[9000 - 2 * k..9002 - 2 * k].copy_from_slice(&w.to_le_bytes());
            }
            // One movsd, one stosq.
            std::arch::asm!("movsd", inout("rdi") at(pool, 12000) => _, inout("rsi") at(pool, 100) => _);
            m.copy_within(100..104, 12000);
            let q = u64::from(f) * 0x1_0001;
            std::arch::asm!("stosq", inout("rdi") at(pool, 12008) => _, in("rax") q);
            m[12008..12016].copy_from_slice(&q.to_le_bytes());
            // Nothing to do.
            movsb(at(pool, 13000), at(pool, 0), 0, false);
            // From an alias of the same memory.
            if !alias.is_null() {
                std::arch::asm!("rep movsq", inout("rdi") at(pool, 14000) => _, inout("rsi") alias => _, inout("rcx") 64usize => _);
                m.copy_within(0..512, 14000);
            }
            let got = std::slice::from_raw_parts(pool, N);
            if let Some(i) = got.iter().zip(&m).position(|(a, b)| a != b) {
                h.fail(&format!("string ops: byte {i} is {:#x}, expected {:#x}", got[i], m[i]));
            }
        }
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

fn hammer(h: &Host, frames: u32) {
    const POOL: usize = 16 * MB;
    let pool = Arc::new(Shared(h.alloc(POOL)));
    let stop = Arc::new(AtomicU8::new(0));
    let threads: Vec<_> = (0..3)
        .map(|k| {
            let (p, s) = (pool.clone(), stop.clone());
            // Odd pages, a third of them each.
            std::thread::spawn(move || unsafe { asm::xbc_hammer(at(p.0, PAGE + k * POOL / 3 / 8192 * 8192), (POOL / 3 / 8192) as u64, s.as_ptr() as *const u8) })
        })
        .collect();
    let pages = POOL / 8192;
    let mut ranges = Vec::with_capacity(pages);
    for f in 0..frames {
        ranges.clear();
        for k in 0..pages {
            let p = at(pool.0, k * 8192);
            // SAFETY: an even page of the pool.
            unsafe { std::ptr::write_volatile(at(p, (f as usize % 1024) * 4) as *mut u32, f ^ k as u32) };
            ranges.push((p, PAGE));
        }
        h.submit_ranges(&ranges);
    }
    stop.store(1, Ordering::Release);
    for t in threads {
        t.join().unwrap();
    }
}

/// What xbc_jcc should have left in a zeroed buffer.
fn jcc_ok(buf: &[u8], v: u32, rounds: u64) -> bool {
    (0..rounds as usize).all(|k| {
        let got = u32::from_le_bytes(buf[64 * k..64 * k + 4].try_into().unwrap());
        let value = v + k as u32;
        got == if value % 2 == 0 { value } else { 0 }
    })
}

fn block_start(h: &Host, frames: u32) {
    const ROUNDS: u64 = 512;
    let pool = h.alloc(64 * (ROUNDS as usize + 2));
    let stop = Arc::new(AtomicU8::new(0));
    let errors = Arc::new(AtomicU32::new(0));
    // Threads running the same block on ordinary memory while the store is
    // patched: some are stopped inside the block and must be moved.
    let threads: Vec<_> = (0..3)
        .map(|k| {
            let (stop, errors) = (stop.clone(), errors.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 64 * (ROUNDS as usize + 2)];
                let mut v = k * 1_000_000;
                while stop.load(Ordering::Relaxed) == 0 {
                    // SAFETY: a buffer of ROUNDS + 2 lines.
                    let r = unsafe { asm::xbc_block(buf.as_mut_ptr(), v, ROUNDS, 0) };
                    let last = u32::from_le_bytes(buf[64 * ROUNDS as usize..64 * ROUNDS as usize + 4].try_into().unwrap());
                    if r != v + ROUNDS as u32 || last != r {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    buf.iter_mut().for_each(|b| *b = 0);
                    // SAFETY: as above.
                    let r = unsafe { asm::xbc_jcc(buf.as_mut_ptr(), v, ROUNDS) };
                    if r != v + ROUNDS as u32 || !jcc_ok(&buf, v, ROUNDS) {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    v = v.wrapping_add(7);
                }
            })
        })
        .collect();
    std::thread::sleep(std::time::Duration::from_millis(20));
    for f in 0..frames {
        let v = f * 10_000;
        // SAFETY: the pool holds ROUNDS + 2 lines.
        let r = unsafe { asm::xbc_block(pool, v, ROUNDS, 0) };
        expect(h, "block result", r.into(), (v + ROUNDS as u32).into());
        expect(h, "block last", read32(at(pool, 64 * ROUNDS as usize)).into(), (v + ROUNDS as u32).into());
        let v2 = v + 1 + f % 2;
        // SAFETY: the pool, cleared, then the jcc loop over it.
        unsafe {
            std::ptr::write_bytes(pool, 0, 64 * (ROUNDS as usize + 2));
            expect(h, "jcc result", asm::xbc_jcc(pool, v2, ROUNDS).into(), (v2 + ROUNDS as u32).into());
            if !jcc_ok(std::slice::from_raw_parts(pool, 64 * (ROUNDS as usize + 2)), v2, ROUNDS) {
                h.fail("the jcc loop wrote the wrong values");
            }
        }
        h.submit_ranges(&[(pool, 64 * (ROUNDS as usize + 2))]);
    }
    stop.store(1, Ordering::Release);
    for t in threads {
        t.join().unwrap();
    }
    if errors.load(Ordering::Relaxed) > 0 {
        h.fail(&format!("{} runs of the block on ordinary memory went wrong", errors.load(Ordering::Relaxed)));
    }
}

fn leaf_piece(h: &Host, frames: u32) {
    const ROUNDS: u64 = 512;
    let len = 64 * (ROUNDS as usize + 2);
    let pool = h.alloc(len + 64 * KB);
    let stop = Arc::new(AtomicU8::new(0));
    let errors = Arc::new(AtomicU32::new(0));
    // Threads in the clean leaf on ordinary memory while it is patched.
    let threads: Vec<_> = (0..3)
        .map(|k| {
            let (stop, errors) = (stop.clone(), errors.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 64 * (ROUNDS as usize + 2)];
                let mut v = k * 1_000_000;
                while stop.load(Ordering::Relaxed) == 0 {
                    // SAFETY: a buffer of ROUNDS + 2 lines.
                    let r = unsafe { asm::xbc_lf(buf.as_mut_ptr(), v, ROUNDS) };
                    let last = u32::from_le_bytes(buf[64 * (ROUNDS as usize - 1)..][..4].try_into().unwrap());
                    if r != v + ROUNDS as u32 || last != r - 1 {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    v = v.wrapping_add(7);
                }
            })
        })
        .collect();
    std::thread::sleep(std::time::Duration::from_millis(20));
    // SAFETY: data the assembly defines.
    let [start, land] = unsafe { asm::xbc_lc_offsets };
    let tail = at(pool, len);
    for f in 0..frames {
        let v = f * 10_000;
        // SAFETY: the pool holds ROUNDS + 2 lines, then 64 KiB.
        unsafe {
            expect(h, "leaf result", asm::xbc_lf(pool, v, ROUNDS).into(), (v + ROUNDS as u32).into());
            expect(h, "leaf last", read32(at(pool, 64 * (ROUNDS as usize - 1))).into(), (v + ROUNDS as u32 - 1).into());
            // The store of xbc_lc2, by a call and through the computed jump
            // to its start; then the jump to right after it.
            expect(h, "called", asm::xbc_lc2(tail as *mut u32, 0, v).into(), (v + 1).into());
            expect(h, "called [0]", read32(tail).into(), v.into());
            let p1 = at(tail, PAGE);
            expect(h, "jumped to the start", asm::xbc_lc(p1 as *mut u32, start, v + 2).into(), (v + 3).into());
            expect(h, "jumped [0]", read32(p1).into(), (v + 2).into());
            let p2 = at(tail, 2 * PAGE);
            expect(h, "jumped after the store", asm::xbc_lc(p2 as *mut u32, land, v + 4).into(), (v + 5).into());
            expect(h, "jumped [4]", read32(at(p2, 4)).into(), (v + 5).into());
        }
        h.submit_ranges(&[(pool, len + 64 * KB)]);
    }
    stop.store(1, Ordering::Release);
    for t in threads {
        t.join().unwrap();
    }
    if errors.load(Ordering::Relaxed) > 0 {
        h.fail(&format!("{} runs of the leaf on ordinary memory went wrong", errors.load(Ordering::Relaxed)));
    }
}

fn stack_in_gpu(h: &Host, frames: u32) {
    let pool = h.alloc(256 * KB);
    for f in 0..frames {
        // SAFETY: a stack top inside the pool, 16-byte aligned.
        unsafe { asm::xbc_gpu_stack(at(pool, 256 * KB - 64), u64::from(f) | 0x7700_0000_0000) };
        h.submit_ranges(&[(pool, 256 * KB)]);
    }
}

// --- Memory that changes without a store in this process -------------------

fn alias_multi(h: &Host, frames: u32) {
    let pool = h.alloc(MB);
    let (a1, a2) = (h.alias(pool, MB), h.alias(pool, MB));
    if a1.is_null() || a2.is_null() {
        h.skip("the host cannot map memory twice");
        return;
    }
    for f in 0..frames {
        let k = (f as usize % 64) * PAGE;
        // SAFETY: pages of the pool, through its three views.
        unsafe {
            std::ptr::write_volatile(at(pool, k) as *mut u64, u64::from(f));
            std::ptr::write_volatile(at(a1, k + PAGE) as *mut u64, u64::from(f) << 8);
            std::ptr::write_volatile(at(a2, k + 8) as *mut u64, u64::from(f) << 16);
        }
        h.submit_ranges(&[(a2, MB), (pool, MB)]);
    }
}

fn remap(h: &Host, frames: u32) {
    const TILE: usize = 64 * KB;
    let tiled = h.reserve_tiled(16 * TILE);
    let pool = h.alloc_physical(32 * TILE);
    if tiled.is_null() || pool == u64::MAX {
        h.skip("the host cannot map tiles");
        return;
    }
    if h.map_tiles(tiled, pool, 0, 16 * TILE) != 0 {
        h.fail("map_tiles failed");
        return;
    }
    let mut mapping: Vec<usize> = (0..16).collect();
    let mut free: std::collections::VecDeque<usize> = (16..32).collect();
    for f in 0..frames {
        let t = f as usize % 16;
        let write = |t: usize, salt: u64| {
            for k in 0..128 {
                // SAFETY: a mapped tile.
                unsafe { std::ptr::write_volatile(at(tiled, t * TILE + k * 8) as *mut u64, u64::from(f) << 20 | salt << 8 | k as u64) };
            }
        };
        write(t, 1);
        // Remap the tile just written before anything is submitted: its
        // mark has to follow the physical page.
        let new = free.pop_front().unwrap();
        if h.map_tiles(at(tiled, t * TILE), pool, new * TILE, TILE) != 0 {
            h.fail("map_tiles failed");
        }
        free.push_back(std::mem::replace(&mut mapping[t], new));
        write((t + 5) % 16, 2);
        h.submit_ranges(&[(tiled, 16 * TILE)]);
    }
}

fn external(h: &Host, frames: u32, how: u32) {
    let pool = h.alloc(MB);
    for f in 0..frames {
        match h.external_fill(at(pool, (f as usize % 16) * 64 * KB), 64 * KB, 0x51 ^ u64::from(f) << 8, how) {
            UNSUPPORTED => {
                h.skip("this memory has no section another process could map");
                return;
            }
            FAILED => h.fail("the other process could not write"),
            _ => {}
        }
        h.submit_ranges(&[(pool, MB)]);
    }
}

fn self_wpm(h: &Host, frames: u32) {
    let pool = h.alloc(MB);
    for f in 0..frames {
        let buf: Vec<u8> = (0..PAGE).map(|i| (i as u32 ^ f) as u8).collect();
        let mut n = 0;
        // SAFETY: our own process and graphics memory.
        let ok = unsafe { WriteProcessMemory(GetCurrentProcess(), at(pool, (f as usize % 64) * PAGE) as *mut c_void, buf.as_ptr() as *const c_void, PAGE, &mut n) };
        if ok == 0 || n != PAGE {
            h.fail(&format!("WriteProcessMemory to itself failed ({})", unsafe { GetLastError() }));
        }
        h.submit_ranges(&[(pool, MB)]);
    }
}

fn file_read(h: &Host, frames: u32) {
    const CHUNK: usize = 64 * KB;
    let path = std::env::temp_dir().join(format!("xbc_fakegame_{}.bin", std::process::id()));
    let data: Vec<u8> = (0..64 * CHUNK).map(|i| ((i / 8) as u64).wrapping_mul(0x9E37_79B9) as u8 ^ (i >> 16) as u8).collect();
    if std::fs::write(&path, &data).is_err() {
        h.skip("cannot write a temporary file");
        return;
    }
    let name = wide(&path.to_string_lossy());
    // SAFETY: our own file.
    let (buffered, direct, overlapped) = unsafe {
        let open = |flags| CreateFileW(name.as_ptr(), 0x8000_0000, 1, std::ptr::null(), 3, flags, std::ptr::null_mut());
        (open(0x80), open(0x2000_0000), open(0x2000_0000 | 0x4000_0000))
    };
    let pool = h.alloc(4 * CHUNK);
    // SAFETY: an event for the overlapped read.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    for f in 0..frames {
        let chunk = |k: u32| (u64::from(f * 3 + k) % 64) * CHUNK as u64;
        let mut n = 0u32;
        // SAFETY: reads into chunks of the pool.
        unsafe {
            SetFilePointerEx(buffered, chunk(0) as i64, std::ptr::null_mut(), 0);
            if ReadFile(buffered, pool, CHUNK as u32, &mut n, std::ptr::null_mut()) == 0 || n as usize != CHUNK {
                h.fail(&format!("buffered ReadFile into graphics memory failed ({})", GetLastError()));
            }
            SetFilePointerEx(direct, chunk(1) as i64, std::ptr::null_mut(), 0);
            if ReadFile(direct, at(pool, CHUNK), CHUNK as u32, &mut n, std::ptr::null_mut()) == 0 || n as usize != CHUNK {
                h.fail(&format!("unbuffered ReadFile into graphics memory failed ({})", GetLastError()));
            }
            let mut ov = Overlapped { internal: 0, internal_high: 0, offset: chunk(2) as u32, offset_high: 0, event };
            let started = ReadFile(overlapped, at(pool, 2 * CHUNK), CHUNK as u32, std::ptr::null_mut(), &mut ov);
            if started == 0 && GetLastError() != 997 {
                h.fail(&format!("overlapped ReadFile into graphics memory failed ({})", GetLastError()));
            } else if GetOverlappedResult(overlapped, &mut ov, &mut n, 1) == 0 || n as usize != CHUNK {
                h.fail(&format!("overlapped ReadFile into graphics memory did not complete ({})", GetLastError()));
            }
        }
        for (k, c) in [0u32, 1, 2].iter().enumerate() {
            let want = &data[chunk(*c) as usize..chunk(*c) as usize + 64];
            // SAFETY: the chunk just read.
            let got = unsafe { std::slice::from_raw_parts(at(pool, k * CHUNK), 64) };
            if got != want {
                h.fail(&format!("read {k} did not land in graphics memory"));
            }
        }
        h.submit_ranges(&[(pool, 4 * CHUNK)]);
    }
    // SAFETY: our own handles and file.
    unsafe {
        CloseHandle(buffered);
        CloseHandle(direct);
        CloseHandle(overlapped);
        CloseHandle(event);
        DeleteFileW(name.as_ptr());
    }
}

fn syscall_out(h: &Host, frames: u32) {
    // The kernel's buffer in a 64 KiB block of its own: a guard opened by a
    // store elsewhere must not open it by chance.
    let pool = h.alloc(256 * KB);
    for f in 0..frames {
        let k = (f as usize % 8) * 16;
        // SAFETY: results into pages of the pool.
        unsafe {
            if QueryThreadCycleTime(GetCurrentThread(), at(pool, k) as *mut u64) == 0 {
                h.fail(&format!("QueryThreadCycleTime into graphics memory failed ({})", GetLastError()));
            }
            if QueryProcessCycleTime(GetCurrentProcess(), at(pool, PAGE + k) as *mut u64) == 0 {
                h.fail(&format!("QueryProcessCycleTime into graphics memory failed ({})", GetLastError()));
            }
            // ThreadCycleTime (23): the kernel itself writes the buffer.
            let status = NtQueryInformationThread(GetCurrentThread(), 23, at(pool, 128 * KB + k) as *mut c_void, 16, std::ptr::null_mut());
            if status < 0 {
                h.fail(&format!("NtQueryInformationThread into graphics memory failed ({status:#x})"));
            }
        }
        h.submit_ranges(&[(pool, 256 * KB)]);
    }
}

fn decommit(h: &Host, frames: u32) {
    let pool = h.alloc(MB);
    for f in 0..frames {
        let page = at(pool, (f as usize % 16) * PAGE);
        for k in 0..PAGE / 8 {
            // SAFETY: a page of the pool.
            unsafe { std::ptr::write_volatile(at(page, k * 8) as *mut u64, u64::from(f) | 0x100) };
        }
        h.submit_ranges(&[(pool, MB)]);
        // SAFETY: the page just written; it comes back zeroed.
        unsafe {
            if VirtualFree(page as *mut c_void, PAGE, 0x4000) == 0 {
                h.skip("graphics memory here is a mapped section: it cannot be decommitted");
                return;
            }
            VirtualAlloc(page as *const c_void, PAGE, 0x1000, 0x04);
        }
        h.submit_ranges(&[(pool, MB)]);
    }
}

fn title_writewatch(h: &Host, frames: u32) {
    let pool = h.alloc(MB);
    let mut rng = Rng::new(7);
    let mut list = vec![std::ptr::null_mut::<c_void>(); 256];
    for f in 0..frames {
        let pages: Vec<usize> = (0..8).map(|_| rng.below(256)).collect();
        for &p in &pages {
            // SAFETY: a page of the pool.
            unsafe { std::ptr::write_volatile(at(pool, p * PAGE) as *mut u32, f + 1) };
        }
        let (mut count, mut gran) = (list.len(), 0u32);
        // SAFETY: the pool, and a list of 256 entries.
        let r = unsafe { GetWriteWatch(1, pool as *const c_void, MB, list.as_mut_ptr(), &mut count, &mut gran) };
        if r != 0 {
            h.skip("graphics memory here is not write-watched");
            return;
        }
        for &p in &pages {
            if !list[..count].contains(&(at(pool, p * PAGE) as *mut c_void)) {
                h.fail("the title's own write watch missed a page it wrote");
                break;
            }
        }
        h.submit_ranges(&[(pool, MB)]);
    }
}

static TITLE_POOL: AtomicUsize = AtomicUsize::new(0);
static TITLE_SEEN: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];

unsafe extern "system" fn title_guard(info: *mut ExceptionPointers) -> i32 {
    // SAFETY: the system's record.
    let r = unsafe { &*(*info).record };
    let base = TITLE_POOL.load(Ordering::Acquire);
    let addr = r.information[1];
    if r.code != 0xC000_0005 || r.information[0] != 1 || addr < base || addr >= base + MB {
        return CONTINUE_SEARCH;
    }
    let page = (addr - base) / PAGE;
    TITLE_SEEN[page].store(1, Ordering::Release);
    let mut old = 0;
    // SAFETY: the title's own page.
    unsafe { VirtualProtect((base + page * PAGE) as *const c_void, PAGE, 0x04, &mut old) };
    CONTINUE_EXECUTION
}

fn title_protect(h: &Host, frames: u32) {
    let pool = h.alloc(MB);
    TITLE_POOL.store(pool as usize, Ordering::Release);
    // SAFETY: a handler that lives as long as the case.
    let handler = unsafe { AddVectoredExceptionHandler(1, title_guard) };
    let mut rng = Rng::new(11);
    for f in 0..frames {
        for s in &TITLE_SEEN {
            s.store(0, Ordering::Relaxed);
        }
        let mut old = 0;
        // SAFETY: the title guards its own pool, as the host does.
        unsafe { VirtualProtect(pool as *const c_void, MB, 0x02, &mut old) };
        let pages: Vec<usize> = (0..16).map(|_| rng.below(256)).collect();
        for &p in &pages {
            // SAFETY: a page of the pool.
            unsafe { std::ptr::write_volatile(at(pool, p * PAGE + 64) as *mut u32, f + 1) };
        }
        for &p in &pages {
            if TITLE_SEEN[p].load(Ordering::Acquire) == 0 {
                h.fail("the title's own guard missed a page it wrote");
                break;
            }
        }
        // SAFETY: as above.
        unsafe { VirtualProtect(pool as *const c_void, MB, 0x04, &mut old) };
        h.submit_ranges(&[(pool, MB)]);
    }
    // SAFETY: the handler added above.
    unsafe { RemoveVectoredExceptionHandler(handler) };
}

fn system_code(h: &Host, frames: u32) {
    let pool = h.alloc(64 * KB);
    for f in 0..frames {
        let text = format!("frame {f} of the system code case\0");
        // SAFETY: Windows writes pages of the pool.
        unsafe {
            RtlFillMemory(pool as *mut c_void, PAGE, f as u8);
            lstrcpynA(at(pool, PAGE), text.as_ptr(), 64);
            MultiByteToWideChar(65001, 0, text.as_ptr(), -1, at(pool, 2 * PAGE) as *mut u16, 64);
            QueryPerformanceCounter(at(pool, 3 * PAGE) as *mut i64);
            GetSystemTimePreciseAsFileTime(at(pool, 3 * PAGE + 8) as *mut u64);
        }
        expect(h, "RtlFillMemory", unsafe { std::ptr::read_volatile(at(pool, 100)) }.into(), u64::from(f as u8));
        h.submit_ranges(&[(pool, 64 * KB)]);
    }
}

// --- Cost -------------------------------------------------------------------

fn many_sites(h: &Host, frames: u32) {
    let (a, b) = (h.alloc(MB + 64 * KB), h.alloc(2 * MB + 64 * KB));
    for f in 0..frames {
        // SAFETY: the generated code writes inside each pool.
        unsafe {
            asm::xbc_many(a, f);
            asm::xbc_many_short(b, f);
        }
        h.submit_ranges(&[(a, MB + 64 * KB), (b, 2 * MB + 64 * KB)]);
    }
}

fn huge_sparse(h: &Host, frames: u32) {
    const POOL: usize = 2 << 30;
    let pool = h.alloc(POOL);
    let mut rng = Rng::new(3);
    for f in 0..frames {
        for _ in 0..32 {
            // SAFETY: a page of the pool.
            unsafe { std::ptr::write_volatile(at(pool, rng.below(POOL / PAGE) * PAGE) as *mut u64, u64::from(f) + 1) };
        }
        h.submit_ranges(&[(pool, POOL)]);
    }
}

fn fault_storm(h: &Host, frames: u32) {
    const POOL: usize = 1 << 30;
    let pool = h.alloc(POOL);
    for f in 0..frames {
        for k in 0..POOL / (64 * KB) {
            // SAFETY: inside the pool.
            unsafe { std::ptr::write_volatile(at(pool, k * 64 * KB + (f as usize % 4096) * 8), f as u8 + 1) };
        }
        h.submit_ranges(&[(pool, POOL)]);
    }
}
