//! The title's Windows imports the host binds to its own code, as VIctory's
//! loader binds a title's imports to `victory-hle`.
//!
//! Each of these writes title memory, or changes how it can be written,
//! without a store in the title's code, so no guard and no barrier sees it:
//!
//! | Import | Without the hook |
//! |--------|------------------|
//! | `ReadFile` | the kernel writes the buffer: fails on a guard (ERROR_NOACCESS); a read that bypasses the cache arrives by DMA |
//! | `QueryThreadCycleTime` | the kernel writes the result: fails on a guard |
//! | `WriteProcessMemory` (to itself) | Windows makes the page writable for the write and puts the guard back: the write is never seen |
//! | `VirtualProtect` | the title opens or closes the guards' pages itself |
//! | `GetWriteWatch`, `ResetWriteWatch` | the title takes write watch's answer from the host |
//! | `AddVectoredExceptionHandler` | the title's handler runs before the guards' and can take their faults |
//!
//! With the hook each becomes a platform write (`Watch::host_write`), a
//! recorded protection (`Watch::title_protect`) or a copy of the write-watch
//! answer. Anything not listed here (`QueryProcessCycleTime`, say) still goes to
//! Windows: that is the gap a real layer closes one import at a time.

use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{BOOL, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::PVECTORED_EXCEPTION_HANDLER;
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualProtect};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetProcessId};
use xbc_watch::Watch;

static WATCH: OnceLock<&'static Watch> = OnceLock::new();

macro_rules! original {
    ($name:ident: $ty:ty) => {
        static $name: OnceLock<$ty> = OnceLock::new();
    };
}

type ReadFileFn = unsafe extern "system" fn(HANDLE, *mut u8, u32, *mut u32, *mut OVERLAPPED) -> BOOL;
type QueryThreadCycleTimeFn = unsafe extern "system" fn(HANDLE, *mut u64) -> BOOL;
type WriteProcessMemoryFn = unsafe extern "system" fn(HANDLE, *const c_void, *const c_void, usize, *mut usize) -> BOOL;
type GetWriteWatchFn = unsafe extern "system" fn(u32, *const c_void, usize, *mut *mut c_void, *mut usize, *mut u32) -> u32;
type ResetWriteWatchFn = unsafe extern "system" fn(*const c_void, usize) -> u32;
type VirtualProtectFn = unsafe extern "system" fn(*const c_void, usize, u32, *mut u32) -> BOOL;
type AddVehFn = unsafe extern "system" fn(u32, PVECTORED_EXCEPTION_HANDLER) -> *mut c_void;

original!(READ_FILE: ReadFileFn);
original!(QUERY_THREAD_CYCLE_TIME: QueryThreadCycleTimeFn);
original!(WRITE_PROCESS_MEMORY: WriteProcessMemoryFn);
original!(GET_WRITE_WATCH: GetWriteWatchFn);
original!(RESET_WRITE_WATCH: ResetWriteWatchFn);
original!(VIRTUAL_PROTECT: VirtualProtectFn);
original!(ADD_VEH: AddVehFn);

fn watch() -> &'static Watch {
    WATCH.get().unwrap()
}

unsafe extern "system" fn read_file(h: HANDLE, buf: *mut u8, n: u32, read: *mut u32, ovl: *mut OVERLAPPED) -> BOOL {
    let real = *READ_FILE.get().unwrap();
    if !Watch::contains(buf as u64) {
        // SAFETY: the title's own arguments.
        return unsafe { real(h, buf, n, read, ovl) };
    }
    // SAFETY: as above, with the buffer where the platform may write it.
    watch().host_write(buf as u64, n as usize, |to| unsafe { real(h, to, n, read, ovl) })
}

unsafe extern "system" fn query_thread_cycle_time(h: HANDLE, out: *mut u64) -> BOOL {
    let real = *QUERY_THREAD_CYCLE_TIME.get().unwrap();
    let mut v = 0u64;
    // SAFETY: the result into the host's own memory first.
    let ok = unsafe { real(h, &mut v) };
    if ok != 0 {
        // SAFETY: the title's result pointer.
        watch().host_write(out as u64, 8, |to| unsafe { (to as *mut u64).write_unaligned(v) });
    }
    ok
}

unsafe extern "system" fn write_process_memory(p: HANDLE, base: *const c_void, buf: *const c_void, n: usize, written: *mut usize) -> BOOL {
    let real = *WRITE_PROCESS_MEMORY.get().unwrap();
    // SAFETY: a process handle the title passed.
    let to_self = unsafe { GetProcessId(p) == GetCurrentProcessId() };
    if !to_self || !Watch::contains(base as u64) {
        // SAFETY: the title's own arguments.
        return unsafe { real(p, base, buf, n, written) };
    }
    // SAFETY: the title's source buffer and its own graphics memory.
    watch().host_write(base as u64, n, |to| unsafe { std::ptr::copy(buf as *const u8, to, n) });
    if !written.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *written = n };
    }
    1
}

unsafe extern "system" fn get_write_watch(flags: u32, base: *const c_void, size: usize, addrs: *mut *mut c_void, count: *mut usize, gran: *mut u32) -> u32 {
    let real = *GET_WRITE_WATCH.get().unwrap();
    if !Watch::contains(base as u64) {
        // SAFETY: the title's own arguments.
        return unsafe { real(flags, base, size, addrs, count, gran) };
    }
    // SAFETY: the title's out pointers, `*count` entries long.
    unsafe {
        match watch().title_get_write_watch(base as u64, size, flags & 1 != 0, *count) {
            Some(pages) => {
                for (k, p) in pages.iter().enumerate() {
                    *addrs.add(k) = *p as *mut c_void;
                }
                *count = pages.len();
                *gran = 4096;
                0
            }
            // As Windows answers for memory that is not write-watched.
            None => u32::MAX,
        }
    }
}

unsafe extern "system" fn reset_write_watch(base: *const c_void, size: usize) -> u32 {
    let real = *RESET_WRITE_WATCH.get().unwrap();
    if !Watch::contains(base as u64) {
        // SAFETY: the title's own arguments.
        return unsafe { real(base, size) };
    }
    if watch().title_reset_write_watch(base as u64, size) { 0 } else { 87 }
}

unsafe extern "system" fn virtual_protect(at: *const c_void, size: usize, new: u32, old: *mut u32) -> BOOL {
    let real = *VIRTUAL_PROTECT.get().unwrap();
    if !Watch::contains(at as u64) || !watch().mode.guarded() {
        // SAFETY: the title's own arguments.
        return unsafe { real(at, size, new, old) };
    }
    let writable = new & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    let was = watch().title_protect(at as u64, size, writable);
    if !old.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *old = if was { PAGE_READONLY } else { PAGE_READWRITE } };
    }
    1
}

unsafe extern "system" fn add_veh(_first: u32, handler: PVECTORED_EXCEPTION_HANDLER) -> *mut c_void {
    let real = *ADD_VEH.get().unwrap();
    // After the guards' handler, whatever the title asked for.
    // SAFETY: the title's handler.
    unsafe { real(0, handler) }
}

/// Rewrites the title image's import address table entries for these
/// functions. Returns the names bound.
///
/// # Safety
///
/// `module` is the loaded title image, not yet running.
pub unsafe fn install(module: u64, watch: &'static Watch) -> Vec<&'static str> {
    let _ = WATCH.set(watch);
    let hooks: [(&str, usize, &dyn Fn(usize)); 7] = [
        ("ReadFile", read_file as *const () as usize, &|o| ignore(READ_FILE.set(unsafe { std::mem::transmute::<usize, ReadFileFn>(o) }))),
        ("QueryThreadCycleTime", query_thread_cycle_time as *const () as usize, &|o| ignore(QUERY_THREAD_CYCLE_TIME.set(unsafe { std::mem::transmute::<usize, QueryThreadCycleTimeFn>(o) }))),
        ("WriteProcessMemory", write_process_memory as *const () as usize, &|o| {
            ignore(WRITE_PROCESS_MEMORY.set(unsafe { std::mem::transmute::<usize, WriteProcessMemoryFn>(o) }))
        }),
        ("GetWriteWatch", get_write_watch as *const () as usize, &|o| ignore(GET_WRITE_WATCH.set(unsafe { std::mem::transmute::<usize, GetWriteWatchFn>(o) }))),
        ("ResetWriteWatch", reset_write_watch as *const () as usize, &|o| ignore(RESET_WRITE_WATCH.set(unsafe { std::mem::transmute::<usize, ResetWriteWatchFn>(o) }))),
        ("VirtualProtect", virtual_protect as *const () as usize, &|o| ignore(VIRTUAL_PROTECT.set(unsafe { std::mem::transmute::<usize, VirtualProtectFn>(o) }))),
        ("AddVectoredExceptionHandler", add_veh as *const () as usize, &|o| ignore(ADD_VEH.set(unsafe { std::mem::transmute::<usize, AddVehFn>(o) }))),
    ];
    let mut bound = Vec::new();
    let u32_at = |at: u64| unsafe { (at as *const u32).read_unaligned() };
    let nt = module + u64::from(u32_at(module + 0x3C));
    let (imports, size) = (u64::from(u32_at(nt + 24 + 112 + 8)), u64::from(u32_at(nt + 24 + 112 + 12)));
    if size == 0 {
        return bound;
    }
    let mut desc = module + imports;
    while u32_at(desc + 12) != 0 {
        let (names, iat) = (u64::from(u32_at(desc)), u64::from(u32_at(desc + 16)));
        let names = if names != 0 { names } else { iat };
        let mut k = 0;
        loop {
            // SAFETY: the image's import lookup and address tables.
            let entry = unsafe { ((module + names + k * 8) as *const u64).read() };
            if entry == 0 {
                break;
            }
            if entry >> 63 == 0 {
                // SAFETY: an IMAGE_IMPORT_BY_NAME: a hint, then the name.
                let name = unsafe { std::ffi::CStr::from_ptr((module + entry + 2) as *const i8) }.to_str().unwrap_or("");
                if let Some((n, hook, keep)) = hooks.iter().find(|h| h.0 == name) {
                    let slot = (module + iat + k * 8) as *mut usize;
                    let mut old = 0;
                    // SAFETY: the title's IAT entry, made writable for the
                    // write; the title is not running yet.
                    unsafe {
                        VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut old);
                        keep(*slot);
                        *slot = *hook;
                        VirtualProtect(slot as *const _, 8, old, &mut old);
                    }
                    bound.push(*n);
                }
            }
            k += 1;
        }
        desc += 20;
    }
    bound
}

/// `OnceLock::set` fails only if already set, which a second install does.
fn ignore<T>(_: T) {}
