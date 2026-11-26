# Torture cases

`xbc torture` runs every case (`xbc cases`) under every mode in a process of
its own, and `docs/torture-results.md` is one full run (Ryzen 5 7600,
Windows 10). Each case is built to break one assumption; most of them a real
title may never make. A cell is `ok`, `STALE n` (the GPU's copy missed n
page-writes, by the oracle), `ERR n` (the title saw something wrong: a value,
a failed API, a broken stack walk), `CRASH`, or `n/a` (the memory kind the
case needs does not exist in that mode). `patch-pages` is `patch --page-marks`. `(raw)` rows run without the
host's import hooks. `patch-reloc` is `patch --relocate`.

## Where write watch cannot go

| Case | writewatch | guards / patch | Why |
|------|-----------|----------------|-----|
| `alias_multi` | n/a | ok | write watch is private memory only: no second view |
| `remap` | n/a | ok | no physical pages to remap; the GPU copy by physical page makes remapping free for the others |
| `external_section` | n/a | **STALE** | another process writing a shared section: only `full`/`compare` see it |
| `decommit` | **STALE** | n/a | pages decommitted and committed again change (to zeros) with no write; write watch does not report them |
| `title_writewatch (raw)` | **STALE** | n/a | the title's own `GetWriteWatch(RESET)` takes the host's answer; the hook (a copy for the title) fixes it |

## Where the guards cannot go

| Case | guards / patch | writewatch | Why |
|------|----------------|-----------|-----|
| `stack_in_gpu` | **CRASH** | ok | a guard fault on the stack cannot be delivered (Windows writes the exception frame there) |
| `syscall_out` | **ERR** | ok | `NtQueryInformationThread` writes the buffer from the kernel, which fails on a guard; only a hook for that call fixes it |
| `external_wpm` | **ERR** | ok | another process's `WriteProcessMemory` fails on a guarded page (it does not unprotect it) |
| `self_wpm (raw)`, `file_read (raw)` | **ERR** | ok | the same for the title's own `WriteProcessMemory` and `ReadFile`; the hooks fix both |
| `title_protect (raw)` | **STALE** | ok | the title's own exception handler runs first and opens the guards' pages; the hooks (its handler after ours, its protection recorded) fix it |

Write watch saw writes from another process's `WriteProcessMemory` and
unbuffered (DMA) file reads.

## Where only patching fails

| Case | patch | patch-reloc | Why |
|------|-------|-------------|-----|
| `self_check` | **ERR** | **ERR** | the title checksums its own code; every strategy changes bytes |
| `computed_jump` | ok | **CRASH** | a jump to (function + offset from data) lands inside a relocated span; no scan sees it |
| `saved_context` | ok | **CRASH** | a watchdog rewinds a thread to a context saved inside what was then relocated |
| `leaf_piece` | ok | **CRASH** | a computed jump into a leaf without `.pdata`: `patch` sees the jump in the stretch and leaves the leaf on `int3` (and moves a clean leaf beside it while threads run it) |

Cases that would break a naive patcher and that this one survives:
`jump_table`, `manual_return`, `exception_resume` (their targets are found:
the jump table is read, the labels' addresses are taken), `tail_store`
(`int3`), `bit_ops` (the barrier finds the word a bit offset selects), `exotic_stores`
(`xsave`, `fxsave`, x87 stores, `cmpxchg16b`, `movbe`, masked, compressed
AVX-512 stores, `clzero`, `maskmovdqu`, a 15-byte store; the scatter and `pop [mem]`
stay on the guards), `gs_store`, `jit` (RIP-relative stores, code rewritten
every 10 frames and patched again), `red_zone`, `stack_walk` (with the
trampolines' unwind data; without it, `XBC_NO_UNWIND=1`, the title's walker
crashes the process), `string_edge` (two bugs found here: the helper ran with
the title's direction flag set, and judged overlap between two views of the
same bytes), `hammer`, `system_code` (stores in ntdll and kernelbase patched too),
`block_start` (a hot store followed by a branch target, patched at its block's
start while three threads run the block on ordinary memory).

The thread redirect (a thread stopped inside a span being relocated, moved to
its copy) is exercised by `XBC_NO_REWIND=1 xbc run --mode patch --relocate --case
saved_context`: it happened in 2 of 6 runs, each correct.

## Cost

From the same run (frame median ms, with faults + int3 per frame):

| Case | guards | writewatch | patch | patch-reloc |
|------|--------|-----------|-------|-------------|
| `frame` (realistic) | 14.31 (1404) | 5.03 | 4.00 (418) | 3.99 (0) |
| `huge_sparse` (2 GiB submitted, 32 pages written) | 0.40 (32) | 1.71 | 0.13 | 0.13 |
| `fault_storm` (1 byte per 64 KiB of 1 GiB) | 144.33 (16384) | 17.14 | 7.55 | 7.55 |
| `hammer` (asm loop with no `.pdata`) | 1.38 (104) | 1.51 | 2.23 (9169 int3) | 0.23 |
| `many_sites` (512 short stores, no padding) | 0.40 (48) | 0.32 | 0.54 (512 int3) | 0.14 |

Where `patch` is slower than `patch-reloc`, the difference is `int3` sites:
short stores in code the scan cannot prove safe to relocate (hand-written
assembly without `.pdata`, functions with unrecovered indirect jumps). That
is the price of not crashing in `computed_jump` and `saved_context`.
