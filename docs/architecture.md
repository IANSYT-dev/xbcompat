# Architecture

```
 tests/fixtures/fakegame (the "title", a DLL)       apps/xbc (the host)
 ───────────────────────────────────────────        ────────────────────────────────────
 its own code writes graphics memory ──────────►   xbc-watch: guards / write watch / barriers
   │ imports: xbc_abi::HostApi                        │  dirty map (1 byte per 4 KiB page)
   │   alloc_graphics, alias_graphics, tiles,         │  shadow (the GPU's copy, by physical page)
   │   stream_read, external_fill, submit             ▼
   │ imports from Windows, some bound to       ──► submit: take dirty pages, copy, (verify)
   │ the host (apps/xbc/src/hooks.rs)                 │ on a guard fault, patch mode asks
   └──────────────────────────────────────────────►   ▼
                                                   xbc-patch: classify the store, pick a
                                                   strategy, build a trampoline, write the site
```

## Crates

The intended base is [VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX);
the counterparts below are its crates.

| Crate | Role | Counterpart in VIctory-7900XTX |
|-------|------|---------------------|
| `xbc-abi` | the title's imports from the host, `#[repr(C)]` | the console APIs `victory-hle` binds |
| `xbc-watch` | graphics memory, change tracking, the shadow, the oracle | `victory-gpu/src/watch.rs`, `shadow.rs` |
| `xbc-patch` | write barriers patched into code | (new; would sit beside `victory-loader`, whose `console_insn.rs`, `write_sites.rs` and `descriptor_sites.rs` already patch a few sites) |
| `apps/xbc` | loads the title, binds imports, times frames, `run`, `bench`, `torture` | `apps/victory`, `victory-hle` |
| `tests/fixtures/fakegame` | a stand-in title: the realistic frame and 30 torture cases | `tests/fixtures/hle-probe` |

## Memory

Graphics memory lives in one 64 GiB slot of address space, `0x6000_0000_0000`
(slot `0x600` = address >> 36). In patch mode every view is mapped again at
the same offset in the next slot, `0x6010_0000_0000`: the writer view, never
guarded. Each allocation is a pagefile-backed section, so the title can
alias it (map it twice), or map physical pools tile by tile into a
reservation and remap them (tiled resources). Write-watch mode uses private
memory instead (`MEM_WRITE_WATCH` works on nothing else): no aliases, no
tiles, no sections another process could map.

The shadow, the GPU's copy, is indexed by physical block. Remapping a tile
needs no copy (the GPU's page tables would move too); only a dirty mark that
lived on the unmapped view has to survive, moved to another view of the same
page or kept as an orphan until the page is mapped again.

The dirty map has one byte per 4 KiB page of the slot. Guards mark a whole
unit on a fault (64 KiB by default, `--guard-kb 4`); write watch marks what
`GetWriteWatch` lists; barriers mark the pages they store to; platform writes
(`host_write`) mark what they write. A submission swaps each dirty byte of its
pages to 0 (a full fence), closes the guard units it took pages from, then
copies. Writers store before they mark; that order, and closing before
copying, keep a write from slipping between the check and the copy.

## Line marks

The page map means "copy the whole page". With line marks (patch mode by
default), a barrier store of up to 64 bytes marks its 64-byte lines in a
1 GiB-per-slot line map (committed, touched only where marked) and then the
page's byte in a summary map. A submission, per page: swap the page byte;
swap the summary byte; if set, swap the page's 64 line bytes (8 u64 swaps)
into a 64-bit mask; copy the whole page, or each run of set lines. Guards,
write watch, platform writes, string stores and stores over 64 bytes mark
whole pages. A remap moves any mark of the unmapped view as a whole-page
mark. `protocol.rs` checks the order (store, line, summary against summary,
line, copy) over every interleaving under TSO.

## The barrier

```text
lea rsp, [rsp-128]           ; skip a red zone
push a, b, c, d              ; scratch: registers the store does not use
lea a, [the store's operand] ; (+ gs base, or RIP-relative absolute, or rax/rdi)
c = a >> 36 ; b = DELTA[c]   ; the slot's per-block delta table
d = (a << 28) >> 44          ; the block
b = b[d]                     ; 0, or writer view - title view
<the store, at [a + b]>
c = a >> 36 ; b = DIRTY[c]   ; the slot's dirty map (or a junk map)
b[(a << 28) >> 40] = 1       ; first byte's page, then last byte's
; with line marks and a store of up to 64 bytes, instead:
;   LINES[slot][(a << 28) >> 34] = 1   first and last byte's line
;   SUMMARY[slot][(a << 28) >> 40] = 1 first and last byte's page
pop d, c, b, a ; lea rsp, [rsp+128]
jmp [rip+0] ; dq back        ; not `jmp rel32`: Windows would unwind that as a tail call
```

Only `lea`, `mov`, `shlx`/`shrx`/`sarx`: no flags change, no branch. A store
from the same instruction to ordinary memory gets delta 0 and marks the junk
map. Deltas are per 64 KiB block so a block the title made read-only itself
gets delta 0 and its store faults as the title expects.

Special cases the classifier knows (`classify.rs`): `bts`/`btr`/`btc` with a
register bit offset (the word written can be ±256 MiB from the operand;
`sarx` finds it), `clzero` and `maskmovdqu` (address in rax / rdi), `gs:`
stores (TEB base from `gs:[0x30]`), RIP-relative stores (JIT code next to
graphics memory), stores up to 4 KiB (`xsave`, `fxsave`). `movs`/`stos`
call a host helper that saves everything with `xsave`, clears the direction
flag for itself, and emulates the instruction (element by element when the
ends overlap, judged in the writer view). Refused: VSIB scatters, `fs:`,
`push`/`pop [mem]` and other stack instructions, 32-bit addressing.

## How a site reaches its trampoline

| Strategy | Overwrites | Safe because |
|----------|------------|--------------|
| `Direct` | the store (≥ 5 bytes): `jmp rel32` | only the store's own bytes change |
| `Island` | the store: `jmp rel8` to 5 bytes of `int3` padding between functions | only the store's bytes and padding change |
| `Relocate` | the store and what follows, moved into the trampoline | the scan proves the function has no way into those bytes |
| `BlockStart` | the start of the store's basic block: the block up to the store (and a `ret` after it) is moved | nothing enters a block but at its start; proven functions only |
| `RelocateUnproven` | the same, on the global target list alone (`--relocate`) | luck: a computed jump defeats it |
| `Int3` | the store's first byte | only that byte; the breakpoint handler redirects |

`Relocate` is proven (`Text::relocation_proven`) when the store's function
is in `.pdata`, every indirect jump in it is a jump table the scan read
(targets known) or a jump through a pointer in data (a tail call), and it has
no language exception handler (a catch continuation could resume it
anywhere); and no known branch target is in the span. The scan's targets:
direct branches, code addresses the code takes (`lea`, RIP-relative operands,
64-bit immediates), absolute pointers into code from `.reloc`, recovered
jump tables, function starts.

Two analyses widen what is proven. Jump tables whose base register is
loaded far from the jump are read by following the function's control flow
back from the jump (reaching definitions over direct branches, fall-through
and the edges of tables already read; optimistic while some jumps are
unread, then checked again until the readings agree with the flow they were
read in). Exception handlers are identified (by import or export name, a local
`__GSHandlerCheck` by its 8-instruction body, a `/GS` wrapper by the named
handler it calls) and read: FH3 and `/GS` cookie checks never resume a
function elsewhere; FH4's compressed tables are decoded (`fh4_continuations`,
after `ehdata4_export.h`) and each catch's continuation becomes a target, as
do SEH's `__except` resume points; anything unrecognised leaves the function
unproven. `xbc survey` reports where every store of an
image would end up and why.

Writing a site: every other thread is suspended (`NtGetNextThread`; a Toolhelp
snapshot cost 25-33 ms per patch), threads stopped on a moved instruction
are moved to its copy, island then site bytes are written, threads resume. A
thread that faulted on a moved instruction before the patch is redirected
when it gets the patcher's lock. If the bytes at a patched site change (JIT
code rewritten), the next fault there patches it again.

## Differential testing

`apps/xbc/src/difftest.rs` runs an instruction and its trampoline from the
same random state on this CPU. A generated runner saves the host's
callee-saved and vector state, loads the test's (XRSTOR, `popfq`, every
general register), and jumps to either; both return to a stub after the
instruction that saves everything back (XSAVE included). A vectored handler
turns a fault into a result. The arena is a section mapped twice in the
title and writer slots, with its own barrier tables, so trampolines built
by `emit::trampoline` run exactly as in a title.

## Unwind data

Each trampoline gets function table entries (a callback per trampoline
area) for every range where its stack differs: what it pushed, then chained
to the site function's own entry. A stack walk from inside a trampoline
then continues as if at the site. Without it (`XBC_NO_UNWIND=1`), the
`stack_walk` case's own unwinder reads a barrier's pushed register as a
return address and the process dies.

## Import hooks

`apps/xbc/src/hooks.rs` rewrites the title's import table entries for:
`ReadFile` (buffer in graphics memory → a platform write: guards opened,
writer view in patch mode, pages marked for write watch), `QueryThreadCycleTime`,
`WriteProcessMemory` to itself, `GetWriteWatch`/`ResetWriteWatch` (the title
gets a copy of the answer instead of taking the host's), `VirtualProtect`
(recorded per page; the guards keep the real protection, and the title's own
read-only pages fault to the title), `AddVectoredExceptionHandler` (the
title's handler goes after the guards'). `--no-hooks` turns them off; the
torture runs those cases both ways.

## What is not handled

- A thread context saved and restored from outside (a debugger, a
  rewinding watchdog) can land inside a relocated span. The default
  strategies survive it (`saved_context`); `RelocateUnproven` does not, and
  proven relocation would not either.
- Code that checks its own bytes sees every patch (`self_check`).
- Writers outside the process: another process's mapping of the section
  (`external_section`) is seen by nothing but compare and full copies.
- Kernel writes into guarded memory fail unless that call is hooked
  (`syscall_out`'s `NtQueryInformationThread`).
- A stack in graphics memory: a guard fault there cannot be delivered
  (`stack_in_gpu`).
- VSIB scatters stay on the guards.
- GPU writes the CPU reads back are out of scope.
