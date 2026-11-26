//! A writer in another process: `xbc external-writer`, spawned once.
//!
//! It writes title memory either through its own mapping of the section
//! behind it (as a device, a GPU or a decoder service sharing the memory
//! would) or with `WriteProcessMemory` (as a debugger or an overlay would).
//! No code in this process runs for those writes, and the host does not
//! tell the tracker: this is the writer nothing in-process can see.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_WRITE};
use xbc_abi::{EXTERNAL_SECTION, EXTERNAL_WRITE_PROCESS_MEMORY, FAILED, OK, UNSUPPORTED};
use xbc_watch::Watch;

struct Writer {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    process: HANDLE,
    sections: Vec<(usize, usize)>,
}

// SAFETY: used under the mutex only.
unsafe impl Send for Writer {}

static WRITER: Mutex<Option<Writer>> = Mutex::new(None);

fn spawn() -> Result<Writer, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg("external-writer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let process = child.as_raw_handle() as HANDLE;
    Ok(Writer { _child: child, stdin, stdout, process, sections: Vec::new() })
}

pub fn fill(watch: &Watch, dst: u64, bytes: usize, seed: u64, how: u32) -> i32 {
    let mut guard = WRITER.lock().unwrap();
    if guard.is_none() {
        match spawn() {
            Ok(w) => *guard = Some(w),
            Err(e) => {
                eprintln!("external writer: {e}");
                return FAILED;
            }
        }
    }
    let w = guard.as_mut().unwrap();
    let line = match how {
        EXTERNAL_SECTION => {
            let Some((section, offset)) = watch.section_of(dst) else { return UNSUPPORTED };
            let theirs = match w.sections.iter().find(|s| s.0 == section as usize) {
                Some(s) => s.1,
                None => {
                    let mut out: HANDLE = std::ptr::null_mut();
                    // SAFETY: our section handle, duplicated into the child.
                    let ok = unsafe { DuplicateHandle(GetCurrentProcess(), section, w.process, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) };
                    if ok == 0 {
                        return FAILED;
                    }
                    w.sections.push((section as usize, out as usize));
                    out as usize
                }
            };
            format!("section {theirs} {offset} {bytes} {seed}\n")
        }
        EXTERNAL_WRITE_PROCESS_MEMORY => format!("wpm {} {dst} {bytes} {seed}\n", unsafe { GetCurrentProcessId() }),
        _ => return UNSUPPORTED,
    };
    if w.stdin.write_all(line.as_bytes()).and_then(|_| w.stdin.flush()).is_err() {
        return FAILED;
    }
    let mut reply = String::new();
    if w.stdout.read_line(&mut reply).is_err() {
        return FAILED;
    }
    if reply.trim() == "ok" { OK } else { FAILED }
}

fn pattern(to: *mut u8, bytes: usize, seed: u64) {
    let mut x = seed | 1;
    for k in 0..bytes / 8 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        // SAFETY: the caller's buffer, `bytes` long.
        unsafe { (to as *mut u64).add(k).write_unaligned(x) };
    }
}

/// The child: one command per line on stdin, "ok" or "err" on stdout.
pub fn serve() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    let mut target: Option<(u32, HANDLE)> = None;
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let f: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let ok = match f.first().copied() {
            Some("section") => {
                let (handle, offset, bytes, seed) = (n(1) as usize as HANDLE, n(2), n(3) as usize, n(4));
                let aligned = offset & !0xFFFF;
                let skip = (offset - aligned) as usize;
                // SAFETY: a section handle the parent gave us.
                let view = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, (aligned >> 32) as u32, aligned as u32, bytes + skip) };
                if view.Value.is_null() {
                    false
                } else {
                    // SAFETY: our view, `bytes + skip` long.
                    pattern(unsafe { (view.Value as *mut u8).add(skip) }, bytes, seed);
                    unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value }) };
                    true
                }
            }
            Some("wpm") => {
                let (pid, dst, bytes, seed) = (n(1) as u32, n(2), n(3) as usize, n(4));
                if target.is_none_or(|t| t.0 != pid) {
                    // SAFETY: opens the parent for writing its memory.
                    let h = unsafe { OpenProcess(PROCESS_VM_WRITE | PROCESS_VM_OPERATION, 0, pid) };
                    target = Some((pid, h));
                }
                let mut buf = vec![0u8; bytes];
                pattern(buf.as_mut_ptr(), bytes, seed);
                let mut written = 0;
                // SAFETY: the parent's address it asked us to write.
                unsafe { WriteProcessMemory(target.unwrap().1, dst as *const _, buf.as_ptr() as *const _, bytes, &mut written) != 0 && written == bytes }
            }
            _ => false,
        };
        writeln!(out, "{}", if ok { "ok" } else { "err" }).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}
