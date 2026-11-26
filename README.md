# xbcompat: write barriers for console graphics memory

A prototype and benchmark for one question from the Xbox Series compatibility
layers (VIctory and its forks): can the page-fault guards that find which
graphics memory a title changed be replaced by **write barriers patched into
the title's own code** while it runs? The code is shaped to move into
[VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)

On the console, CPU and GPU share one memory. On a PC the layer keeps a GPU
copy and must find what the title changed each frame. VIctory makes 64 KiB
blocks read-only; the first write faults, the handler reopens the block and
marks it. `xbc` keeps that, and on the first fault at an instruction
rewrites that instruction so it goes to a trampoline. The trampoline does
the same store through a second, never-guarded view of the same memory and
marks a dirty byte. After that the instruction never faults again, and its
pages stay guarded against code not yet patched.

No game files are used or needed. The "title" is
`tests/fixtures/fakegame`, our own DLL, built apart from the host. It has a
realistic frame (struct stores, scattered descriptor updates, CRT `memcpy`,
packet streams with `lock xadd`/`cmpxchg`, stores straddling pages, AVX and
non-temporal stores, `rep movsb`/`rep stosq`, an aliased mapping,
DirectStorage-like platform writes, code paths that run only every 97 or 499
frames) and 31 torture cases built to break a tracker. The host never sees
that code; it only learns of it through faults.

## Results

### The realistic frame

`xbc bench --frames 300 --warmup 30`: Ryzen 5 7600 (6 cores), 64 GB,
Windows 10, 5 workers + main + streaming thread, 334 MB submitted per frame.

| mode | frame median ms | over `none` ms | faults/frame | int3/frame | copied MB/frame | stale pages |
|---|---:|---:|---:|---:|---:|---:|
| none | 0.63 | +0.00 | 0 | 0 | 0.0 | n/a |
| full | 20.41 | +19.78 | 0 | 0 | 333.2 | 0 |
| compare | 16.43 | +15.80 | 0 | 0 | 28.9 | 0 |
| guards | 14.24 | +13.61 | 1406 | 0 | 81.2 | 0 |
| writewatch¹ | 4.97 | +4.33 | 0 | 0 | 28.8 | 0 |
| patch `--page-marks` | 4.04 | +3.41 | 0 | 416 | 28.8 | 0 |
| patch `--relocate` | 3.99 | +3.36 | 0 | 0 | 28.8 | 0 |
| **patch** (line marks) | **3.58** | **+2.95** | **0** | 416 | **18.2** | 0 |

¹ Without the aliased mapping: write watch only works on private memory.
The line-mark row is from a later run of the same workload; against
`--page-marks` in that run (same build, two runs each) it was 3.58 against
4.37 ms.

`patch` reached its 162 sites as 140 `Direct`, 10 `Island`, 4 proven
`Relocate` and 8 `Int3`; patching cost 24 ms in all. Barriers track 4 KiB
pages, so the scattered descriptor writes copy 28.8 MB instead of guards'
81 MB; guards at 4 KiB (`--guard-kb 4`) copy the same 28.8 MB with 8,452
faults per frame and run slower.

### Line marks

A barrier knows the exact bytes a store writes, so a store of up to 64
bytes marks the 64-byte lines it wrote, then a per-page summary; a
submission swaps the summary, then the lines, then copies only the lines it
took. The scattered 32-byte descriptor writes stop costing a 4 KiB copy each:
28.8 MB copied per frame became 18.2 MB, and the frame 4.37 ms became
3.58 ms, for under 0.1 ms more barrier work. (The estimate before building it
was about 1 ms; it saved 0.8.) `--page-marks` turns it off.

The order matters and is checked, not just tested: `crates/xbc-watch/src/protocol.rs`
enumerates every interleaving of two barrier writers, a guard-path writer and
a submitter under x86's memory model (store buffers, locked swaps) and checks
that no write is lost, and that two wrong orders (summary before lines; lines
cleared after the copy) are caught. `xbc-patch`'s layout tests check
exhaustively that first and last byte marks cover every store of up to 64
bytes (lines) and 4 KiB (pages) at every offset of a window.

### Indirect jumps

A patch that covers only the store's own bytes cannot be entered in the
middle, whatever jumps where. So the patcher prefers, in order: a `jmp rel32`
over a store of 5+ bytes; a `jmp rel8` to an "island" of `int3` padding
within 127 bytes; relocating the following instructions **only where the scan
proves nothing can branch into them** (the function's every indirect jump is
a jump table it read, or a tail call; no exception handler; no known target in
the span); otherwise a one-byte `int3` the breakpoint handler redirects.
`--relocate` adds relocation that trusts only the global target list (direct
branches, taken code addresses, `.reloc` pointers, recovered jump tables).

With `int3` as the default for every short store with no island, the
realistic frame went from 4 ms to 26 ms (114,000 traps per frame). The proof
brought it back to 4.04 ms with 416, and a better scan to **0**: the frame now
runs 3.36 ms with line marks, no faults and no traps.

What the scan learned to prove, found by asking it (`XBC_DEBUG=1`) why each
remaining `int3` site was one:

- **Jump tables whose base is loaded far from the jump**: the C runtime's
  `memcpy` loads the image base once at its top. The scan now builds the
  function's control-flow graph and follows every path back from the jump
  (reaching definitions), with the edges of tables already read. Optimistic
  while some of the function's jumps are unread, then checked again against
  the final graph; a function with a jump left unread stays unproven.
- **Exception handlers, read rather than refused**: MSVC's C++ FH3; FH4,
  whose compressed tables are decoded to every catch's continuation (the
  format of `ehdata4_export.h` in the MSVC runtime headers; spot-checked:
  the continuations decoded land on instructions right after an
  unconditional `jmp`, reachable only through the catch); SEH, whose
  `__except` resume points join the targets; and `/GS`'s
  `__GSHandlerCheck`, which never resumes. Handlers are identified by import
  or export name, by the cookie check's 8-instruction body, or (a heuristic)
  as a wrapper by the one named handler their code calls, as the
  `__GSHandlerCheck_EH4` family does.

`xbc survey` runs the same decision, statically, over every store instruction
of an image (stack stores excluded):

| image | stores | direct | island | relocate | int3 | int3 mostly because |
|---|---:|---:|---:|---:|---:|---|
| fakegame.dll | 10,171 | 62.5% | 7.6% | 22.0% | 7.9% | hand-written assembly with no `.pdata` |
| ntdll.dll | 19,867 | 29.0% | 40.6% | 25.5% | 4.9% | a branch target or `ret` in the 5 bytes |
| kernelbase.dll | 18,611 | 22.8% | 47.4% | 24.7% | 5.0% | the same |
| ucrtbase.dll | 12,196 | 31.4% | 43.1% | 19.6% | 5.9% | the same |
| d3d12core.dll | 23,904 | 29.8% | 41.1% | 26.6% | 2.5% | the same |
| dxgi.dll | 11,206 | 35.9% | 42.4% | 19.3% | 2.4% | the same |
| xaudio2_9.dll | 11,326 | 62.1% | 20.0% | 15.9% | 2.0% | the same |
| msvcp140.dll | 10,094 | 22.6% | 26.0% | 45.4% | 5.9% | the same |

Before the handler and flow analysis, int3 was 8.7-28.2% of these. Most of
what was left had a branch target or `ret` within the 5 bytes after the
store; a **block-start** strategy now puts the jump at the start of the
store's basic block instead (nothing enters a block but there) and moves the
block, store included, in proven functions. That takes these DLLs to 0.6-2.5%
int3 (msvcp140 4.7%), and the realistic frame to no int3 site at all. No span
may cover bytes an earlier patch wrote, whose trampoline jumps back into
them.

`xbc survey` also labels why each remaining `int3` site is one, and
`--shapes N` prints anonymised instruction shapes of them (what is left and
what could take it: docs/todo.md). These are
static counts (every store, not weighted by how often it runs); Microsoft's
DLLs are here because they are MSVC output, the closest thing at hand to a
console title's code.

### Torture

31 contrived cases, each under every mode, each in its own process:
[docs/torture.md](docs/torture.md) explains them, and
[docs/torture-results.md](docs/torture-results.md) is the full matrix. In short:

- **Write watch could not handle**: memory mapped twice, remapped tiles, a
  section another process writes (none of these exist for it), pages
  decommitted and recommitted (**STALE**: zeroed with no write reported), a
  title that uses write watch itself (**STALE** without the host's hook).
- **Guards and patching could not handle**: a stack in graphics memory
  (**CRASH**: the fault cannot be delivered), a kernel call writing its
  output there (**ERR**), another process's writes through its own mapping
  (**STALE**), another process's `WriteProcessMemory` (**ERR**). Write watch
  saw the last one, and unbuffered (DMA) reads.
- **Only patching could not handle**: code that checksums itself (**ERR**).
  With `--relocate`, also a computed jump into a span and a thread rewound to
  a saved context (both **CRASH**); the default strategies survive both.
- Things that needed fixing to pass, found by the cases: bit-string stores
  with register offsets (the barrier now finds the word written), a `rep movs`
  run with the direction flag set (the helper called Rust with DF=1), overlap
  judged between two views of the same bytes, a title walking its own stacks
  (trampolines now carry unwind data chained to the site's function; without
  it the title's walker crashed), a title using page protection and its own
  exception handler on graphics memory (hooks record its protection and order
  its handler after ours).
- The thread redirect (a thread stopped inside a span being relocated) has
  a run that hits it: `XBC_NO_REWIND=1 xbc run --mode patch --relocate
  --case saved_context`, 2 of 6 runs, each correct.
- `saved_context` also found a race only `int3` sites have: a thread rewound
  while it traps on one gets the breakpoint delivered with the rewound
  registers, at an address with no `int3`. The handler now resumes such a
  breakpoint one byte on (where Windows backed RIP up from); it crashed 4
  runs in 6 before, 0 in 10 after.

### Differential testing

`xbc difftest` takes every store form the classifier accepts in the title
and those DLLs (307 forms among 117,342 stores), up to 6 real instances of
each, re-encodes each next to a test arena and runs it twice from the same
random state: as the original instruction, and as the trampoline the patcher
builds for it. The CPU is the oracle. All general registers, the flags, the
vector state (x87, SSE, AVX, AVX-512), the memory the store reaches and the
fault, if any, must match, and every byte the store changed must be covered
by a mark. 1,254 instances, 29,688 paired runs (764 where the original
faulted), with line marks and with page marks: no difference. It found three
bugs on its first runs that no torture case had shown, because a site the
patcher cannot encode falls back to the guards, which are still correct, only
slow: 16- and 32-bit `bts`/`btr`/`btc` offsets (the barrier sign-extended the
wrong register width), stores of `ah`/`bh`/`ch`/`dh` (no REX prefix allowed,
so no r8-r15 scratch), and `mov [moffs64], acc` (no register form of the
address). `--only MNEMONIC` tests one instruction's forms (`--only clzero`: the
trampoline zeroes the line with plain stores, since `clzero` is AMD's alone
and raises #UD on Intel; checked against the real instruction here).
`--per-form 100000` tests every instance instead of a sample
(explorer.exe: 66,740 instances in 25 s, no difference). `--sabotage marks|flags|skip` breaks the trampolines on purpose:
282, 179 and 299 forms fail, so the comparison catches each kind of mistake.

## What this does not show

- **The real title.** How much of its storing code the barriers cover, and
  how much ends on `int3`, is the number to measure next; `xbc` reports
  strategies and refusals for that.
- **GPU → CPU writes.** Barriers track CPU stores only.
- One CPU, synthetic workloads.

## Build and run

Windows x64, Rust (1.97 used), MSVC build tools. A CPU with BMI2 (the
barriers use `shlx`/`shrx`/`sarx`, which do not change flags) and XSAVE.

```powershell
cargo build --release
target\release\xbc.exe run --mode patch --frames 600 --warmup 30
target\release\xbc.exe bench --frames 300 --warmup 30
target\release\xbc.exe torture            # every case, every mode (about 10 minutes)
target\release\xbc.exe cases              # what each case does
target\release\xbc.exe survey             # every store of the title and some Windows DLLs: where it would end up
target\release\xbc.exe difftest           # every store form, original against trampoline, on this CPU
target\release\xbc.exe disasm memcpy      # a function of the title (or MODULE.dll+0xOFFSET)
cargo test --workspace
```

`run` options: `--mode none|full|compare|guards|writewatch|patch`,
`--case NAME`, `--frames N`, `--warmup N`, `--workers N`, `--seed S`,
`--guard-kb 64|4`, `--relocate`, `--page-marks`, `--title-only` (patch only the title's
image, not Windows' code), `--no-hooks`, `--no-alias`, `--no-verify`,
`--json`. `XBC_DEBUG=1` logs refused sites; `XBC_NO_UNWIND=1` leaves
trampolines without unwind data.

## Layout

The structure follows VIctory's, and the intended base is [VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX): the
tracker beside the write tracking in its `victory-gpu` crate, the patcher
beside the few code patches its `victory-loader` already makes. See
[docs/architecture.md](docs/architecture.md), and docs/todo.md for what has
to be agreed with that fork's own patches first.

| Path | Role |
|------|------|
| `crates/xbc-abi` | the title's imports (`HostApi`) |
| `crates/xbc-watch` | arena, dirty map, guards, write watch, tiles, submit, oracle (≈ `victory-gpu/src/watch.rs`) |
| `crates/xbc-patch` | store classification, strategies, code scan, trampolines, unwind data, thread freezing, string ops |
| `apps/xbc` | host: loads the title, binds imports (`hooks.rs`), the external writer, `run`, `bench`, `torture` |
| `tests/fixtures/fakegame` | the stand-in title: the realistic frame and the torture cases (≈ VIctory's `tests/fixtures/hle-probe`) |

Licensed GPL-3.0-or-later, as VIctory and VIctory-7900XTX are, so the code
can move there.
