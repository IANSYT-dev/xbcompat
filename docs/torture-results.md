
## Correctness

| case | full | compare | guards | writewatch | patch | patch-pages | patch-reloc |
|---|---|---|---|---|---|---|---|
| frame | ok | ok | ok | ok | ok | ok | ok |
| jump_table | ok | ok | ok | ok | ok | ok | ok |
| computed_jump | ok | ok | ok | ok | ok | ok | CRASH 0xc000001d |
| manual_return | ok | ok | ok | ok | ok | ok | ok |
| exception_resume | ok | ok | ok | ok | ok | ok | ok |
| tail_store | ok | ok | ok | ok | ok | ok | ok |
| bit_ops | ok | ok | ok | ok | ok | ok | ok |
| exotic_stores | ok | ok | ok | ok | ok | ok | ok |
| gs_store | ok | ok | ok | ok | ok | ok | ok |
| jit | ok | ok | ok | ok | ok | ok | ok |
| red_zone | ok | ok | ok | ok | ok | ok | ok |
| self_check | ok | ok | ok | ok | ERR 40 | ERR 40 | ERR 40 |
| saved_context | ok | ok | ok | ok | ok | ok | CRASH 0xc0000005 |
| stack_walk | ok | ok | ok | ok | ok | ok | ok |
| string_edge | ok | ok | ok | ok | ok | ok | ok |
| hammer | ok | ok | ok | ok | ok | ok | ok |
| stack_in_gpu | ok | ok | CRASH 0xc0000005 | ok | CRASH 0xc0000005 | CRASH 0xc0000005 | CRASH 0xc0000005 |
| alias_multi | ok | ok | ok | n/a | ok | ok | ok |
| remap | ok | ok | ok | n/a | ok | ok | ok |
| external_section | ok | ok | STALE 5760 | n/a | STALE 5760 | STALE 5760 | STALE 5760 |
| external_wpm | ok | ok | ERR 30 | ok | ERR 30 | ERR 30 | ERR 30 |
| self_wpm | ok | ok | ok | ok | ok | ok | ok |
| self_wpm (raw) | ok | ok | ERR 30 | ok | ERR 30 | ERR 30 | ERR 30 |
| file_read | ok | ok | ok | ok | ok | ok | ok |
| file_read (raw) | ok | ok | ERR 180 | ok | ERR 180 | ERR 180 | ERR 180 |
| syscall_out | ok | ok | ERR 30 | ok | ERR 30 | ERR 30 | ERR 30 |
| syscall_out (raw) | ok | ok | ERR 30 | ok | ERR 30 | ERR 30 | ERR 30 |
| decommit | n/a | n/a | n/a | STALE 30 | n/a | n/a | n/a |
| title_writewatch | n/a | n/a | n/a | ok | n/a | n/a | n/a |
| title_writewatch (raw) | n/a | n/a | n/a | STALE 2754 | n/a | n/a | n/a |
| title_protect | ok | ok | ok | ok | ok | ok | ok |
| title_protect (raw) | ok | ok | STALE 4317 | ok | STALE 4317 | STALE 4317 | STALE 4317 |
| system_code | ok | ok | ok | ok | ok | ok | ok |
| many_sites | ok | ok | ok | ok | ok | ok | ok |
| huge_sparse | ok | ok | ok | ok | ok | ok | ok |
| fault_storm | ok | ok | ok | ok | ok | ok | ok |

## Cost (frame median ms; faults + int3 per frame)

| case | full | compare | guards | writewatch | patch | patch-pages | patch-reloc |
|---|---:|---:|---:|---:|---:|---:|---:|
| frame | 20.67 (0) | 16.93 (0) | 15.26 (1406) | 5.30 (0) | 3.64 (418) | 4.31 (418) | 3.34 (0) |
| jump_table | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.01 (7) | 0.01 (7) | 0.01 (7) |
| computed_jump | 0.00 (0) | 0.00 (0) | 0.00 (1) | 0.00 (0) | 0.00 (3) | 0.00 (3) |  |
| manual_return | 0.00 (0) | 0.00 (0) | 0.00 (1) | 0.00 (0) | 0.00 (4) | 0.00 (4) | 0.00 (2) |
| exception_resume | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.01 (3) | 0.01 (3) | 0.00 (1) |
| tail_store | 0.00 (0) | 0.00 (0) | 0.00 (1) | 0.00 (0) | 0.01 (4) | 0.00 (4) | 0.00 (2) |
| bit_ops | 0.07 (0) | 0.12 (0) | 0.02 (4) | 0.01 (0) | 0.01 (4) | 0.01 (4) | 0.01 (1) |
| exotic_stores | 0.01 (0) | 0.01 (0) | 0.04 (3) | 0.04 (0) | 0.80 (513) | 0.79 (513) | 0.03 (1) |
| gs_store | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.00 (4) | 0.00 (4) | 0.00 (0) |
| jit | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.00 (1) | 0.00 (1) | 0.00 (1) |
| red_zone | 0.00 (0) | 0.00 (0) | 0.00 (1) | 0.00 (0) | 0.00 (0) | 0.00 (0) | 0.00 (0) |
| self_check | 0.00 (0) | 0.00 (0) | 0.00 (1) | 0.00 (0) | 0.00 (1) | 0.00 (1) | 0.00 (0) |
| saved_context | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.00 (3) | 0.00 (2) |  |
| stack_walk | 2.72 (0) | 2.84 (0) | 2.73 (3) | 2.66 (0) | 2.66 (0) | 2.57 (0) | 2.82 (0) |
| string_edge | 0.01 (0) | 0.01 (0) | 0.02 (1) | 0.01 (0) | 0.02 (6) | 0.03 (6) | 0.01 (0) |
| hammer | 0.22 (0) | 0.21 (0) | 1.23 (114) | 1.27 (0) | 2.09 (8376) | 2.16 (8853) | 0.08 (0) |
| stack_in_gpu | 0.00 (0) | 0.01 (0) |  | 0.00 (0) |  |  |  |
| alias_multi | 0.04 (0) | 0.06 (0) | 0.02 (3) |  | 0.01 (1) | 0.01 (1) | 0.01 (0) |
| remap | 0.03 (0) | 0.05 (0) | 0.02 (2) |  | 0.08 (64) | 0.07 (64) | 0.01 (0) |
| external_section | 0.07 (0) | 0.08 (0) | 0.04 (0) |  | 0.05 (0) | 0.04 (0) | 0.04 (0) |
| external_wpm | 0.07 (0) | 0.09 (0) | 0.04 (0) | 0.06 (0) | 0.04 (0) | 0.04 (0) | 0.04 (0) |
| self_wpm | 0.02 (0) | 0.04 (0) | 0.01 (0) | 0.00 (0) | 0.00 (0) | 0.00 (0) | 0.00 (0) |
| self_wpm (raw) | 0.03 (0) | 0.04 (0) | 0.01 (0) | 0.01 (0) | 0.00 (0) | 0.00 (0) | 0.00 (0) |
| file_read | 0.49 (0) | 0.50 (0) | 0.53 (0) | 0.52 (0) | 0.49 (0) | 0.51 (0) | 0.49 (0) |
| file_read (raw) | 0.48 (0) | 0.49 (0) | 0.01 (0) | 0.68 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) |
| syscall_out | 0.01 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) |
| syscall_out (raw) | 0.01 (0) | 0.02 (0) | 0.01 (1) | 0.01 (0) | 0.01 (0) | 0.01 (0) | 0.01 (0) |
| decommit |  |  |  | 0.00 (0) |  |  |  |
| title_writewatch |  |  |  | 0.01 (0) |  |  |  |
| title_writewatch (raw) |  |  |  | 0.01 (0) |  |  |  |
| title_protect | 0.05 (0) | 0.09 (0) | 0.21 (10) | 0.04 (0) | 0.25 (10) | 0.27 (10) | 0.23 (10) |
| title_protect (raw) | 0.05 (0) | 0.07 (0) | 0.03 (0) | 0.05 (0) | 0.04 (0) | 0.04 (0) | 0.04 (0) |
| system_code | 0.00 (0) | 0.00 (0) | 0.01 (1) | 0.00 (0) | 0.00 (0) | 0.00 (0) | 0.00 (0) |
| many_sites | 0.06 (0) | 0.06 (0) | 0.50 (48) | 0.38 (0) | 0.53 (512) | 0.59 (512) | 0.10 (0) |
| huge_sparse | 141.37 (0) | 89.48 (0) | 0.39 (32) | 1.57 (0) | 0.20 (0) | 0.14 (0) | 0.18 (0) |
| fault_storm | 61.53 (0) | 48.87 (0) | 145.31 (16384) | 17.15 (0) | 1.41 (0) | 8.04 (0) | 1.41 (0) |

## Why, where something failed

- computed_jump / patch-reloc: CRASH 0xc000001d: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- self_check / patch: ERR 40: frame 0: the title's own code changed
- self_check / patch-pages: ERR 40: frame 0: the title's own code changed
- self_check / patch-reloc: ERR 40: frame 0: the title's own code changed
- saved_context / patch-reloc: CRASH 0xc0000005: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- stack_in_gpu / guards: CRASH 0xc0000005: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- stack_in_gpu / patch: CRASH 0xc0000005: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- stack_in_gpu / patch-pages: CRASH 0xc0000005: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- stack_in_gpu / patch-reloc: CRASH 0xc0000005: hooks: QueryThreadCycleTime, VirtualProtect, GetWriteWatch, AddVectoredExceptionHandler, ReadFile, WriteProcessMemory
- alias_multi / writewatch: n/a: the host cannot map memory twice
- remap / writewatch: n/a: the host cannot map tiles
- external_section / writewatch: n/a: this memory has no section another process could map
- external_wpm / guards: ERR 30: frame 0: the other process could not write
- external_wpm / patch: ERR 30: frame 0: the other process could not write
- external_wpm / patch-pages: ERR 30: frame 0: the other process could not write
- external_wpm / patch-reloc: ERR 30: frame 0: the other process could not write
- self_wpm (raw) / guards: ERR 30: frame 0: WriteProcessMemory to itself failed (998)
- self_wpm (raw) / patch: ERR 30: frame 0: WriteProcessMemory to itself failed (998)
- self_wpm (raw) / patch-pages: ERR 30: frame 0: WriteProcessMemory to itself failed (998)
- self_wpm (raw) / patch-reloc: ERR 30: frame 0: WriteProcessMemory to itself failed (998)
- file_read (raw) / guards: ERR 180: frame 0: buffered ReadFile into graphics memory failed (998)
- file_read (raw) / patch: ERR 180: frame 0: buffered ReadFile into graphics memory failed (998)
- file_read (raw) / patch-pages: ERR 180: frame 0: buffered ReadFile into graphics memory failed (998)
- file_read (raw) / patch-reloc: ERR 180: frame 0: buffered ReadFile into graphics memory failed (998)
- syscall_out / guards: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out / patch: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out / patch-pages: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out / patch-reloc: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out (raw) / guards: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out (raw) / patch: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out (raw) / patch-pages: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- syscall_out (raw) / patch-reloc: ERR 30: frame 0: NtQueryInformationThread into graphics memory failed (0xc0000005)
- decommit / full: n/a: graphics memory here is a mapped section: it cannot be decommitted
- decommit / compare: n/a: graphics memory here is a mapped section: it cannot be decommitted
- decommit / guards: n/a: graphics memory here is a mapped section: it cannot be decommitted
- decommit / patch: n/a: graphics memory here is a mapped section: it cannot be decommitted
- decommit / patch-pages: n/a: graphics memory here is a mapped section: it cannot be decommitted
- decommit / patch-reloc: n/a: graphics memory here is a mapped section: it cannot be decommitted
- title_writewatch / full: n/a: graphics memory here is not write-watched
- title_writewatch / compare: n/a: graphics memory here is not write-watched
- title_writewatch / guards: n/a: graphics memory here is not write-watched
- title_writewatch / patch: n/a: graphics memory here is not write-watched
- title_writewatch / patch-pages: n/a: graphics memory here is not write-watched
- title_writewatch / patch-reloc: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / full: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / compare: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / guards: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / patch: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / patch-pages: n/a: graphics memory here is not write-watched
- title_writewatch (raw) / patch-reloc: n/a: graphics memory here is not write-watched
