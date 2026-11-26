//! Code laid out by hand: the shapes a patcher has to survive that a
//! compiler does not produce on purpose. Each group sits between `nop`
//! sleds (`.fill 160, 1, 0x90`), so there is no `int3` padding within a
//! `jmp rel8` of its stores: a short store there has to be relocated (and
//! the code after it moved) or trapped with `int3`.
//!
//! Calling convention: Windows x64 (rcx, rdx, r8, r9; rax returned).

use std::arch::global_asm;

global_asm!(
    r#"
    .text

    .fill 160, 1, 0x90
    .p2align 4
    .globl xbc_jt
// xbc_jt(dst: *mut u32, case: u64, value: u32) -> u32
// A switch whose second case starts right after the first case's 3-byte
// store, through a relative jump table (the shape LLVM and MSVC emit).
xbc_jt:
    cmp rdx, 3
    ja xbc_jt_out
    lea r9, [rip + xbc_jt_table]
    movsxd rax, dword ptr [r9 + rdx*4]
    add rax, r9
    jmp rax
xbc_jt_c0:
    mov dword ptr [rcx], r8d
xbc_jt_c1:
    add r8d, 1
    mov dword ptr [rcx + 4], r8d
xbc_jt_c2:
    add r8d, 1
xbc_jt_c3:
    mov dword ptr [rcx + 8], r8d
xbc_jt_out:
    mov eax, r8d
    ret
    .p2align 2
xbc_jt_table:
    .long xbc_jt_c0 - xbc_jt_table
    .long xbc_jt_c1 - xbc_jt_table
    .long xbc_jt_c2 - xbc_jt_table
    .long xbc_jt_c3 - xbc_jt_table
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_cj
// xbc_cj(dst: *mut u32, offset: u64, value: u32) -> u32
// Jumps to its own start plus an offset the caller loads from data: no
// table, no taken label, nothing a static scan can follow.
xbc_cj:
    lea rax, [rip + xbc_cj]
    add rax, rdx
    jmp rax
xbc_cj_store:
    mov dword ptr [rcx], r8d
xbc_cj_land:
    add r8d, 1
    mov dword ptr [rcx + 4], r8d
    mov eax, r8d
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_mr_a
    .globl xbc_mr_b
// xbc_mr_a(dst, value): store, then the shared tail.
// xbc_mr_b(dst, value): pushes the tail's address and jumps to a callee,
// whose ret lands right after xbc_mr_a's store.
xbc_mr_a:
    mov dword ptr [rcx], edx
xbc_mr_back:
    add edx, 1
    mov dword ptr [rcx + 4], edx
    mov eax, edx
    ret
xbc_mr_b:
    lea rax, [rip + xbc_mr_back]
    push rax
    jmp xbc_mr_callee
xbc_mr_callee:
    mov dword ptr [rcx + 8], edx
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_er
    .globl xbc_er_fault
    .globl xbc_er_resume
// xbc_er(dst, value): store, then the tail.
// xbc_er_fault(dst, value): ud2, which the title's exception handler
// resumes at xbc_er_resume, right after the store.
xbc_er:
    mov dword ptr [rcx], edx
xbc_er_resume:
    add edx, 1
    mov dword ptr [rcx + 4], edx
    mov eax, edx
    ret
xbc_er_fault:
    ud2
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_ts1
    .globl xbc_ts2
    .globl xbc_ts3
    .globl xbc_ts4
// Short stores right before ret, functions packed back to back.
xbc_ts1:
    mov dword ptr [rcx], edx
    ret
xbc_ts2:
    mov word ptr [rcx + 8], dx
    ret
xbc_ts3:
    mov byte ptr [rcx + 16], dl
    ret
xbc_ts4:
    mov qword ptr [rcx + 24], rdx
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_bts64
    .globl xbc_btr32
    .globl xbc_btc16
    .globl xbc_btc64
// Bit-string stores with a register bit offset: the word written is
// [rcx + (offset >> log2(bits)) * bytes], anywhere within ±256 MiB.
xbc_bts64:
    bts qword ptr [rcx], rdx
    ret
xbc_btr32:
    btr dword ptr [rcx], edx
    ret
xbc_btc16:
    btc word ptr [rcx], dx
    ret
xbc_btc64:
    btc qword ptr [rcx], rdx
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_rz
// xbc_rz(dst, value) -> 1 if the values kept below rsp survived the store.
xbc_rz:
    mov qword ptr [rsp - 8], rdx
    mov qword ptr [rsp - 64], rdx
    mov dword ptr [rcx + 0x100], edx
    mov rax, qword ptr [rsp - 8]
    cmp rax, rdx
    jne xbc_rz_bad
    mov rax, qword ptr [rsp - 64]
    cmp rax, rdx
    jne xbc_rz_bad
    mov eax, 1
    ret
xbc_rz_bad:
    xor eax, eax
    ret

    .p2align 4
    .globl xbc_sc
    .globl xbc_sc_end
// The function the title checksums.
xbc_sc:
    mov dword ptr [rcx], edx
    mov dword ptr [rcx + 0x200], edx
    ret
xbc_sc_end:
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_spin
// xbc_spin(dst, value, stop: *const u8, count: *mut u32)
// A store loop a watchdog suspends, saves and rewinds.
xbc_spin:
    mov dword ptr [rcx], edx
    add edx, 1
    mov dword ptr [r9], edx
    cmp byte ptr [r8], 0
    je xbc_spin
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_hammer
// xbc_hammer(base, pages, stop: *const u8): writes every other 4 KiB page
// of [base, base + pages * 8 KiB) until *stop.
xbc_hammer:
    xor eax, eax
xbc_hammer_round:
    mov r9, rcx
    mov r10, rdx
xbc_hammer_page:
    mov dword ptr [r9], eax
    add r9, 8192
    dec r10
    jnz xbc_hammer_page
    add eax, 1
    cmp byte ptr [r8], 0
    je xbc_hammer_round
    ret
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_gpu_stack
// xbc_gpu_stack(top, value): runs a call with rsp in graphics memory.
xbc_gpu_stack:
    mov rax, rsp
    mov rsp, rcx
    push rax
    push rdx
    push rdx
    call xbc_gpu_stack_leaf
    pop rdx
    pop rdx
    pop rax
    mov rsp, rax
    ret
xbc_gpu_stack_leaf:
    sub rsp, 64
    mov qword ptr [rsp], rdx
    mov qword ptr [rsp + 8], rdx
    add rsp, 64
    ret

    .fill 160, 1, 0x90
    .p2align 4
    .globl xbc_block
    .seh_proc xbc_block
// xbc_block(dst, value, count, skip) -> value + count: count rounds of
// dst += 64, value += 1, [dst] = value. The store's next bytes are a branch
// target, and there is no padding near: only the jump at its block's start
// fits. The .seh directives give it a function table entry, so the scan can
// prove that safe.
xbc_block:
    .seh_endprologue
    test r8, r8
    je xbc_block_done
    cmp r9d, 7
    je xbc_block_next
xbc_block_loop:
    lea rcx, [rcx + 64]
    add edx, 1
    mov dword ptr [rcx], edx
xbc_block_next:
    dec r8
    jnz xbc_block_loop
xbc_block_done:
    mov eax, edx
    ret
    .seh_endproc
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_jcc
    .seh_proc xbc_jcc
// xbc_jcc(dst, value, count) -> value + count: for k in 0..count, if
// value + k is even, [dst + 64k] = value + k. The store follows a jnz and
// is followed by the jnz's target: patched with the jump at the `test`, the
// conditional branch moved with it.
xbc_jcc:
    .seh_endprologue
    test r8, r8
    je xbc_jcc_done
xbc_jcc_loop:
    test dl, 1
    jnz xbc_jcc_skip
    mov dword ptr [rcx], edx
xbc_jcc_skip:
    add rcx, 64
    add edx, 1
    dec r8
    jnz xbc_jcc_loop
xbc_jcc_done:
    mov eax, edx
    ret
    .seh_endproc
    .fill 160, 1, 0x90

// Leaves without unwind data between `int3` padding, the way MSVC lays them
// out (one byte of it, in `nop` sleds, so no island is near), in two stretches split by a function with unwind data.
// Stretch 1, clean: xbc_lf(dst, value, count) -> value + count, for k in
// 0..count (count >= 1): [dst + 64k] = value + k. Its 2-byte store is moved
// with the `add` after it (a leaf piece the scan may prove).
    .fill 160, 1, 0x90
    .fill 1, 1, 0xcc
    .globl xbc_lf
xbc_lf:
    mov eax, edx
xbc_lf_loop:
    mov dword ptr [rcx], eax
    add rcx, 64
    add eax, 1
    dec r8
    jnz xbc_lf_loop
    ret
    .fill 1, 1, 0xcc
    .fill 160, 1, 0x90

    .p2align 4
    .globl xbc_lsep
    .seh_proc xbc_lsep
xbc_lsep:
    .seh_endprologue
    ret
    .seh_endproc

// Stretch 2: xbc_lc(dst, offset, value) jumps to xbc_lc2 plus an offset
// from data, without REX.W (not a tail call). xbc_lc2 looks like a clean
// leaf piece of its own, but the jump may land right after its 3-byte
// store: the whole stretch must be refused.
    .fill 160, 1, 0x90
    .fill 1, 1, 0xcc
    .globl xbc_lc
xbc_lc:
    lea rax, [rip + xbc_lc2]
    add rax, rdx
    jmp rax
    .fill 1, 1, 0xcc
    .fill 160, 1, 0x90
    .fill 1, 1, 0xcc
    .globl xbc_lc2
// xbc_lc2(dst, _, value) -> value + 1: [dst] = value, [dst + 4] = value + 1.
xbc_lc2:
    mov dword ptr [rcx], r8d
xbc_lc2_land:
    add r8d, 1
    mov dword ptr [rcx + 4], r8d
    mov eax, r8d
    ret
    .fill 1, 1, 0xcc
    .fill 160, 1, 0x90

    .section .rdata,"dr"
    .p2align 3
    .globl xbc_lc_offsets
// Offsets into xbc_lc2: (its start, right after its store).
xbc_lc_offsets:
    .quad 0
    .quad xbc_lc2_land - xbc_lc2
    .p2align 3
    .globl xbc_cj_offsets
// Offsets into xbc_cj, as data: (store, land).
xbc_cj_offsets:
    .quad xbc_cj_store - xbc_cj
    .quad xbc_cj_land - xbc_cj
    .text
"#
);

// Generated: thousands of distinct store instructions (build.rs).
global_asm!(include_str!(concat!(env!("OUT_DIR"), "/many.s")));

unsafe extern "C" {
    pub fn xbc_jt(dst: *mut u32, case: u64, value: u32) -> u32;
    pub fn xbc_cj(dst: *mut u32, offset: u64, value: u32) -> u32;
    pub static xbc_cj_offsets: [u64; 2];
    pub fn xbc_mr_a(dst: *mut u32, value: u32) -> u32;
    pub fn xbc_mr_b(dst: *mut u32, value: u32) -> u32;
    pub fn xbc_er(dst: *mut u32, value: u32) -> u32;
    pub fn xbc_er_fault(dst: *mut u32, value: u32) -> u32;
    pub fn xbc_er_resume();
    pub fn xbc_ts1(dst: *mut u8, value: u64);
    pub fn xbc_ts2(dst: *mut u8, value: u64);
    pub fn xbc_ts3(dst: *mut u8, value: u64);
    pub fn xbc_ts4(dst: *mut u8, value: u64);
    pub fn xbc_bts64(base: *mut u8, bit: i64);
    pub fn xbc_btr32(base: *mut u8, bit: i32);
    pub fn xbc_btc16(base: *mut u8, bit: i16);
    pub fn xbc_btc64(base: *mut u8, bit: i64);
    pub fn xbc_rz(dst: *mut u8, value: u64) -> u32;
    pub fn xbc_sc(dst: *mut u8, value: u32);
    pub fn xbc_sc_end();
    pub fn xbc_spin(dst: *mut u32, value: u32, stop: *const u8, count: *mut u32);
    pub fn xbc_hammer(base: *mut u8, pages: u64, stop: *const u8);
    pub fn xbc_gpu_stack(top: *mut u8, value: u64);
    pub fn xbc_many(base: *mut u8, value: u32);
    pub fn xbc_block(dst: *mut u8, value: u32, count: u64, skip: u32) -> u32;
    pub fn xbc_jcc(dst: *mut u8, value: u32, count: u64) -> u32;
    pub fn xbc_lf(dst: *mut u8, value: u32, count: u64) -> u32;
    pub fn xbc_lc(dst: *mut u32, offset: u64, value: u32) -> u32;
    pub fn xbc_lc2(dst: *mut u32, unused: u64, value: u32) -> u32;
    pub static xbc_lc_offsets: [u64; 2];
    pub fn xbc_many_short(base: *mut u8, value: u32);
}
