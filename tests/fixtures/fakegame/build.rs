//! Writes `many.s`: thousands of distinct store instructions.

use std::fmt::Write;

fn main() {
    let mut s = String::from("    .text\n    .p2align 4\n    .globl xbc_many\n// xbc_many(base, value): 4,096 stores, each its own instruction.\nxbc_many:\n");
    for i in 0..4096u32 {
        // disp32 (>= 128): six-byte stores, each patched in place.
        writeln!(s, "    mov dword ptr [rcx + {}], edx", 128 + i * 256).unwrap();
    }
    s.push_str("    ret\n    .fill 160, 1, 0x90\n    .p2align 4\n    .globl xbc_many_short\n");
    s.push_str("// xbc_many_short(base, value): 512 two-byte stores, one per page.\nxbc_many_short:\n");
    for _ in 0..512 {
        s.push_str("    mov dword ptr [rcx], edx\n    add rcx, 4096\n");
    }
    s.push_str("    ret\n    .fill 160, 1, 0x90\n");
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(format!("{out}/many.s"), s).unwrap();
}
