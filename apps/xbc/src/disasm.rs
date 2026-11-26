//! `xbc disasm SYMBOL [BYTES]`: disassembles a function of the title, by
//! its debug symbol, to see what the code scan sees.

use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter};
use windows_sys::Win32::System::Diagnostics::Debug::{SYMBOL_INFO, SymFromName, SymInitialize, SymSetOptions};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub fn run(title: &str, symbol: &str, bytes: usize) -> Result<(), String> {
    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: our own fixture DLL; its entry point is not called.
    if unsafe { LoadLibraryW(wide.as_ptr()) }.is_null() {
        return Err(format!("cannot load {title}"));
    }
    let dir = std::path::Path::new(title).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = std::ffi::CString::new(dir).unwrap_or_default();
    #[repr(C)]
    struct Buf {
        info: SYMBOL_INFO,
        name: [u8; 512],
    }
    // SAFETY: plain data filled in by dbghelp.
    let mut b: Buf = unsafe { std::mem::zeroed() };
    b.info.SizeOfStruct = size_of::<SYMBOL_INFO>() as u32;
    b.info.MaxNameLen = 512;
    let name = std::ffi::CString::new(symbol).unwrap_or_default();
    // SAFETY: dbghelp on this process.
    let at = unsafe {
        SymSetOptions(0x2);
        SymInitialize(GetCurrentProcess(), dir.as_ptr() as *const u8, 1);
        if SymFromName(GetCurrentProcess(), name.as_ptr() as *const u8, &mut b.info) == 0 {
            return Err(format!("no symbol {symbol}"));
        }
        b.info.Address
    };
    let size = if b.info.Size != 0 { b.info.Size as usize } else { bytes };
    disassemble(at, size.min(bytes));
    Ok(())
}

/// `module.dll+0xOFFSET`: disassembles there, without symbols.
pub fn run_at(spec: &str, bytes: usize) -> Result<(), String> {
    use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
    let (module, offset) = spec.split_once('+').ok_or("MODULE+0xOFFSET")?;
    let offset = u64::from_str_radix(offset.trim_start_matches("0x"), 16).map_err(|e| e.to_string())?;
    let wide: Vec<u16> = module.encode_utf16().chain(Some(0)).collect();
    // SAFETY: mapped for reading; no entry point runs.
    let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) } as u64;
    if base == 0 {
        return Err(format!("cannot load {module}"));
    }
    disassemble(base + offset, bytes);
    Ok(())
}

fn disassemble(at: u64, size: usize) {
    // SAFETY: code bytes in a loaded image.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, size) };
    let mut decoder = Decoder::with_ip(64, code, at, DecoderOptions::NONE);
    let mut f = IntelFormatter::new();
    let mut text = String::new();
    for i in &mut decoder {
        text.clear();
        f.format(&i, &mut text);
        println!("+{:#06x}  {text}", i.ip() - at);
    }
}
