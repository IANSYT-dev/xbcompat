# Later

## What is left on `int3`

`xbc survey` gives each remaining `int3` site a reason, and `--shapes N`
prints anonymised instruction shapes of each reason's sites. Done so far,
reason by reason (counts from the Windows DLLs):

- **Branch target or `ret` within 5 bytes after the store**: block-start
  jumps (`Strategy::BlockStart`) put the jump at the start of the store's
  basic block and move the block. The walk back takes conditional branches
  (they only leave the span) and goes only as far as 5 bytes need; it stops
  at a `call` (other threads return to the instruction after it). No span may
  cover an earlier patch's bytes, whose trampoline jumps back into them.
- **Indirect jump not read**: most were tail calls through a vtable slot or
  function pointer after an epilog. An indirect jump with REX.W is taken as
  leaving the function: the Windows x64 ABI requires it of a jump that ends
  an epilog, and compilers leave it off jumps within a function.
- **No `.pdata`**: MSVC gives leaf functions (no stack use) no unwind entry.
  `Text::leaf_proven` bounds a leaf piece by `int3` padding and known targets
  and treats it as proven when the whole stretch without `.pdata` around it
  decodes with no indirect jump but tail calls (torture case `leaf_piece`).
  ntdll 98 -> 14, ucrtbase 68 -> 2, d3d12core 37 -> 0; refusals are labelled
  "a leaf beside an unread jump".
- **`NoScratch`**: high-byte stores (`add [rdx+rdi+13h], ah`) left with three
  legacy registers; `rbp` is now the last scratch register.

What is left, and is now labelled apart:

- **Store is a branch target**: a block of one short store between two
  targets, often a flags `or` on an object. Most of the rest (msvcp140: 390
  of 398). VIctory-7900XTX found flag `or`s on objects among its hottest write
  faults, so these may matter at run time.
- **Store right after a call**: the return address. Many of these store
  through a register set by `lea reg, [rsp+disp]` before the call, i.e. to
  the stack: counted by the survey, never patched at run time.
- Zero bytes in `.text` decode as `add [rax], al`; the survey counts them as
  stores, but they are only patched if executed.

What could take the rest, not done:

- Store right after a call: move the call into the trampoline (5 bytes, no
  target inside) and leave `int3` on the store for threads already in the
  callee. The return address is then in the trampoline: fine for unwinding
  (chained unwind data), not for a C++ handler, whose state map is keyed by
  the return address, so only where the function has no language handler.
- Store that is a branch target: every branch into it redirected, which is
  copying the function (below).
- Unread jumps that are MSVC tables whose base comes through a `mov` or a
  load the reaching analysis does not follow; bytecode dispatch
  (`jmp [table + (op >> 24)*8]`).

Static analysis has reached diminishing returns: whether what is left
matters is a run-time question, for per-site `int3` hit counters (below).

## Fitting beside VIctory-7900XTX (read 2026-11-26: the ~200 commits since the 25th, 09:50 UTC)

Where they are: ~53 ms a frame in a city street (goal: 30 fps without ray
tracing), one i9-12900K + 7900 XTX. Their wall is the thread that prepares
submissions (48 of 55 ms: refreshes of host copies 10, card steps 7, waiting
for descriptor records 6, asking the write watch 5, copies on the card 4,
title bytes under shader writes 4); the card is busy ~41 ms, the next wall.
Direction: "porting, not emulating": patching the renderer
(`VICTORY_PORT_CONSTANTS`: the 174 MB constants heap read by the card in place;
`VICTORY_PORT_DESCRIPTORS`: six hand-found descriptor stores patched to mark
their slots), plus guard tricks (`GUARD_REST`, `OPEN_ONE_VIEW`,
`STORE_BESIDE`/`COPY_BESIDE`: faulting stores and the title's memcpy done
through a second view) and look-first stubs (`VICTORY_WRITE_SITES`). They
measured VirtualProtect at 5 us, serialised across threads in the title's
process.

Not a duplicate: their patches are a few hand-picked sites by image offset
(build 1.0.2.1); this is every store. Port 2 is this idea for one heap; they
then found ~250 records a frame written by memcpy that the six sites missed.
What this would take off their frame: the write watch asking (5 ms), the
guards' faults, and some of the refresh (10 ms, by 64-byte lines instead of
4 KiB parts); after that the card (~41 ms) is the wall.

To fix or agree before it goes in there:

1. ~~**`clzero` on Intel.**~~ Done: the trampoline zeroes the line with eight
   plain stores on every CPU (it ran `clzero` itself, #UD on Intel, where
   their emulator measured 25,000 exceptions a second for these loops).
   `difftest --only clzero` checks it against the real instruction on AMD;
   on a CPU without it the instance is skipped.
2. **Their stubs jump back to the instruction after each site**, which our
   scan does not know as a target: a relocation or block-start span over it
   would break their return. Take the instruction after any jump that leaves
   the image as a target.
3. **Order.** Theirs check the original bytes and leave a changed site alone,
   so if ours patch first, theirs are silently off (port 2 falls back to its
   write-watch pass). If theirs patch first, the stores in their stubs are
   outside the image (caught at fault time as generated code).
4. **memcpy, memmove and memset are imports there, served by host code**, a
   third of the faulting by time. The patcher never sees them: their
   replacements must mark our maps (as `host_write` does). In the fixture
   memcpy is inside the image, so nothing here tests this.
5. **Memory the card reads in place** (`PORT_CONSTANTS`) needs no tracking:
   leave it out of the slot tables. How they back it was not checked.

## Per-site int3 hit counters

Count executions per int3 site and report the hottest (with `symbol()`), so
a run says whether any int3 left is worth more work. Do this before copying
whole functions.

## Copying whole functions (only if the counters show a hot site nothing else takes)

Copy the function with barriers built in and jump to the copy from its
entry; the original stays intact, so threads inside it, return addresses
and jumps into its middle keep working. One to three weeks, because of:

- C++ exception tables (FH3/FH4 IP-to-state maps) keyed by offsets that move
  in the copy: rewrite them per clone, or never clone such functions;
- jump tables still pointing into the original (a `switch` leaves the copy);
- a new store found in a copy: copy again, keep old copies forever;
- code that checks its own return address against module ranges;
- the entry still needs 5 bytes nothing jumps into;
- testing: a "copy every function" mode run through the frame and torture
  cases, since `difftest` only runs single instructions.

Same caveat for any moved code (relocation, block start): a thread context
saved and restored from outside (`saved_context`) could land inside it.
