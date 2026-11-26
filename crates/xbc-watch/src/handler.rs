//! The vectored exception handler that guards and int3 sites report to.
//!
//! It is installed first; a title's own vectored handlers are bound by the
//! host to run after it (`AddVectoredExceptionHandler` hook), so the title
//! sees only faults that are not the guards'.

use crate::Watch;
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT};
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_POINTERS};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const WRITE: usize = 1;

unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes a valid record and context.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    let Some(watch) = Watch::get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    if record.ExceptionCode == EXCEPTION_BREAKPOINT {
        return match watch.on_breakpoint(context.Rip) {
            Some(trampoline) => {
                context.Rip = trampoline;
                EXCEPTION_CONTINUE_EXECUTION
            }
            // A breakpoint with no int3 where it says. Seen when another
            // thread set this thread's context (`saved_context`'s rewinding
            // watchdog) while it was trapping on one of our int3s: Windows
            // delivers the breakpoint with the new registers, and backs RIP
            // up one byte as for any breakpoint. The thread was meant to go
            // on at RIP + 1.
            None if watch.patcher().is_some() && phantom(context.Rip) => {
                context.Rip += 1;
                EXCEPTION_CONTINUE_EXECUTION
            }
            None => EXCEPTION_CONTINUE_SEARCH,
        };
    }
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || record.NumberParameters < 2 || record.ExceptionInformation[0] != WRITE {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let mut rip = context.Rip;
    if watch.on_fault(record.ExceptionInformation[1] as u64, &mut rip) {
        context.Rip = rip;
        EXCEPTION_CONTINUE_EXECUTION
    } else {
        EXCEPTION_CONTINUE_SEARCH
    }
}

/// Whether a breakpoint reported at `rip` has no `int3` (`CC`, or the
/// `CD 03` form) to account for it.
fn phantom(rip: u64) -> bool {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let readable = unsafe { VirtualQuery((rip - 1) as *const _, &mut m, size_of_val(&m)) } != 0
        && m.State == windows_sys::Win32::System::Memory::MEM_COMMIT
        && (m.BaseAddress as u64 + m.RegionSize as u64) > rip;
    if !readable {
        return false;
    }
    // SAFETY: committed code bytes, checked above.
    let (before, at) = unsafe { (*((rip - 1) as *const u8), *(rip as *const u8)) };
    at != 0xCC && before != 0xCD
}

pub(crate) fn install() -> Result<(), String> {
    // SAFETY: a handler that lives as long as the process.
    let handle = unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
    if handle.is_null() { Err("AddVectoredExceptionHandler failed".into()) } else { Ok(()) }
}
