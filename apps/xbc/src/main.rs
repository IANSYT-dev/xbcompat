//! `xbc`: runs the stand-in title under one tracker, or many.
//!
//! ```text
//! xbc run     [--mode M] [--case C] [--frames N] [--warmup N] [--workers N] [--seed S]
//!             [--guard-kb 64|4] [--relocate] [--page-marks] [--title-only] [--no-hooks] [--no-alias]
//!             [--no-verify] [--title PATH] [--json]
//! xbc bench   [--frames N] [--warmup N] [--workers N] [--modes a,b,...] [--guard-kb 64|4]
//! xbc torture [--cases a,b,...] [--modes a,b,...] [--frames N] [--timeout S]
//! xbc cases
//! ```
//!
//! `run` loads the title DLL into this process, as VIctory's loader maps a
//! title, gives it graphics memory from the tracker and times each frame:
//! from the end of the previous submission to the end of this one, so the
//! title's own work, its faults and the submission's copies are in it. The
//! oracle (`--no-verify` turns it off) then compares every submitted page
//! with the GPU's copy; that comparison is not timed.
//!
//! `bench` and `torture` run each mode in a process of its own (patching
//! rewrites code, so modes cannot share one). `torture` runs every case
//! (see `xbc cases`) under every mode and prints which survived; a mode
//! called `patch-reloc` is `patch --relocate`, and a case whose result
//! depends on the host's import hooks also runs as `case (raw)`, without.

mod difftest;
mod disasm;
mod external;
mod hooks;
mod host;

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use xbc_watch::Mode;

pub struct Options {
    pub mode: Mode,
    pub case: String,
    pub frames: u32,
    pub warmup: u32,
    pub workers: u32,
    pub seed: u64,
    pub guard_kb: u32,
    pub relocate: bool,
    pub line_marks: bool,
    pub title_only: bool,
    pub hooks: bool,
    pub alias: bool,
    pub verify: bool,
    pub title: String,
    pub json: bool,
    pub modes: Vec<String>,
    pub cases: Vec<String>,
    pub frames_given: bool,
    pub timeout: u64,
}

/// A torture case: its name, frames, whether the import hooks change its
/// outcome, and what it does.
pub struct Case {
    pub name: &'static str,
    pub frames: u32,
    pub hooks_matter: bool,
    pub what: &'static str,
}

pub const CASES: &[Case] = &[
    Case { name: "frame", frames: 120, hooks_matter: false, what: "the realistic frame: struct stores, memcpy, atomics, AVX, rep movs, streaming, aliases" },
    Case { name: "jump_table", frames: 40, hooks_matter: false, what: "a switch's jump table lands on the instruction right after a short store" },
    Case { name: "computed_jump", frames: 40, hooks_matter: false, what: "an indirect jump to (function start + an offset loaded at run time) lands right after a short store" },
    Case { name: "manual_return", frames: 40, hooks_matter: false, what: "push of a label's address + jmp: the callee's ret lands right after a short store" },
    Case { name: "exception_resume", frames: 40, hooks_matter: false, what: "the title's own exception handler resumes at a label right after a short store" },
    Case { name: "tail_store", frames: 40, hooks_matter: false, what: "short stores right before ret, packed between nop sleds: no room, no padding" },
    Case { name: "bit_ops", frames: 40, hooks_matter: false, what: "bts/btr/btc [mem], reg with bit offsets that reach other pages (and negative ones)" },
    Case { name: "exotic_stores", frames: 40, hooks_matter: false, what: "xsave, fxsave, fnstenv, fstp m80, movbe, cmpxchg16b, setcc, shld, vmaskmovps, AVX-512 masked/compress/scatter, clzero, maskmovdqu, pop [mem], a 15-byte store" },
    Case { name: "gs_store", frames: 40, hooks_matter: false, what: "stores through gs: (the TEB's base plus an offset that reaches graphics memory)" },
    Case { name: "jit", frames: 60, hooks_matter: false, what: "code generated at run time next to graphics memory (RIP-relative stores into it), regenerated every 10 frames" },
    Case { name: "red_zone", frames: 40, hooks_matter: false, what: "a value kept below rsp across a store into graphics memory" },
    Case { name: "self_check", frames: 40, hooks_matter: false, what: "the title checksums its own storing function every frame" },
    Case { name: "saved_context", frames: 60, hooks_matter: false, what: "a watchdog saves a worker's context and later restores it (rewinds the thread)" },
    Case { name: "stack_walk", frames: 60, hooks_matter: false, what: "a watchdog suspends workers mid-store and walks their stacks with RtlVirtualUnwind" },
    Case { name: "string_edge", frames: 40, hooks_matter: false, what: "rep movsb backwards and overlapping, replicating forward copies, rep stosw down, rcx = 0, across an alias" },
    Case { name: "hammer", frames: 60, hooks_matter: false, what: "threads keep writing next to the submitted pages, in the same guard blocks, while submissions run" },
    Case { name: "block_start", frames: 60, hooks_matter: false, what: "a hot store followed by a branch target, patched at its block's start while other threads run the block" },
    Case { name: "leaf_piece", frames: 60, hooks_matter: false, what: "leaves without unwind data between int3 padding: one moved while threads run it, one a computed jump lands inside" },
    Case { name: "stack_in_gpu", frames: 20, hooks_matter: false, what: "a thread runs with its stack in graphics memory" },
    Case { name: "alias_multi", frames: 40, hooks_matter: false, what: "three views of the same pages, written through two in one frame, submitted through the third" },
    Case { name: "remap", frames: 40, hooks_matter: false, what: "tiles remapped between physical pages every frame (content changes with no write), marks carried across" },
    Case { name: "external_section", frames: 30, hooks_matter: false, what: "another process writes the memory through its own mapping of the section" },
    Case { name: "external_wpm", frames: 30, hooks_matter: false, what: "another process writes the memory with WriteProcessMemory" },
    Case { name: "self_wpm", frames: 30, hooks_matter: true, what: "the title writes its own graphics memory with WriteProcessMemory" },
    Case { name: "file_read", frames: 30, hooks_matter: true, what: "ReadFile straight into graphics memory: buffered, unbuffered (DMA), overlapped" },
    Case { name: "syscall_out", frames: 30, hooks_matter: true, what: "results written into graphics memory by Query*CycleTime (a user-mode store in kernelbase) and NtQueryInformationThread (the kernel itself; not hooked)" },
    Case { name: "decommit", frames: 30, hooks_matter: false, what: "pages decommitted and committed again (zeroed with no write)" },
    Case { name: "title_writewatch", frames: 30, hooks_matter: true, what: "the title uses write watch on graphics memory itself" },
    Case { name: "title_protect", frames: 30, hooks_matter: true, what: "the title guards its own graphics memory (VirtualProtect + its own exception handler)" },
    Case { name: "system_code", frames: 40, hooks_matter: false, what: "Windows' own code stores into graphics memory for the title (RtlFillMemory, lstrcpyn, MultiByteToWideChar, QueryPerformanceCounter)" },
    Case { name: "many_sites", frames: 40, hooks_matter: false, what: "4,608 distinct store instructions, 512 of them short with no padding near" },
    Case { name: "huge_sparse", frames: 12, hooks_matter: false, what: "2 GiB submitted every frame, 32 pages written" },
    Case { name: "fault_storm", frames: 30, hooks_matter: false, what: "one byte written in each 64 KiB of 1 GiB every frame" },
];

fn default_title() -> String {
    let exe = std::env::current_exe().unwrap();
    exe.with_file_name("fakegame.dll").to_string_lossy().into_owned()
}

const TORTURE_MODES: &str = "full,compare,guards,writewatch,patch,patch-reloc";

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        mode: Mode::Guards,
        case: "frame".into(),
        frames: 300,
        warmup: 30,
        workers: 5,
        seed: 1,
        guard_kb: 64,
        relocate: false,
        line_marks: true,
        title_only: false,
        hooks: true,
        alias: true,
        verify: true,
        title: default_title(),
        json: false,
        modes: Vec::new(),
        cases: Vec::new(),
        frames_given: false,
        timeout: 180,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--mode" => o.mode = Mode::parse(&value()?).ok_or("unknown mode")?,
            "--case" => o.case = value()?,
            "--frames" => {
                o.frames = value()?.parse().map_err(|_| "--frames")?;
                o.frames_given = true;
            }
            "--warmup" => o.warmup = value()?.parse().map_err(|_| "--warmup")?,
            "--workers" => o.workers = value()?.parse().map_err(|_| "--workers")?,
            "--seed" => o.seed = value()?.parse().map_err(|_| "--seed")?,
            "--guard-kb" => o.guard_kb = value()?.parse().map_err(|_| "--guard-kb")?,
            "--timeout" => o.timeout = value()?.parse().map_err(|_| "--timeout")?,
            "--title" => o.title = value()?,
            "--modes" => o.modes = value()?.split(',').map(str::to_string).collect(),
            "--cases" => o.cases = value()?.split(',').map(str::to_string).collect(),
            "--relocate" => o.relocate = true,
            "--page-marks" => o.line_marks = false,
            "--title-only" => o.title_only = true,
            "--no-hooks" => o.hooks = false,
            "--no-alias" => o.alias = false,
            "--no-verify" => o.verify = false,
            "--json" => o.json = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = match args.split_first() {
        Some((c, rest)) => (c.as_str(), rest),
        None => ("help", &[][..]),
    };
    let result = match command {
        "run" => parse(rest).and_then(|o| host::run(&o)),
        "bench" => parse(rest).and_then(|o| bench(&o, rest)),
        "torture" => parse(rest).and_then(|o| torture(&o)),
        "external-writer" => external::serve(),
        "survey" => survey(rest),
        "difftest" => difftest::run(rest, &default_title()),
        "disasm" => match rest {
            [spec, more @ ..] if spec.contains('+') => disasm::run_at(spec, more.first().and_then(|b| b.parse().ok()).unwrap_or(64)),
            [symbol, more @ ..] => disasm::run(&default_title(), symbol, more.first().and_then(|b| b.parse().ok()).unwrap_or(4096)),
            _ => Err("usage: xbc disasm SYMBOL [BYTES]".into()),
        },
        "cases" => {
            for c in CASES {
                println!("{:18} {}", c.name, c.what);
            }
            Ok(())
        }
        _ => {
            eprintln!("usage: xbc run|bench|torture|cases [options]   (see the top of apps/xbc/src/main.rs)");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("xbc: {e}");
        std::process::exit(1);
    }
}

/// `xbc survey [DLL...]`: where every store instruction of each image would
/// end up. Defaults to the title and the Windows DLLs games call most.
fn survey(args: &[String]) -> Result<(), String> {
    use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
    let mut shapes = 0usize;
    let mut names = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--shapes" {
            shapes = it.next().and_then(|v| v.parse().ok()).ok_or("--shapes N")?;
        } else {
            names.push(a.clone());
        }
    }
    let mut report = String::new();
    let defaults = [default_title(), "ntdll.dll".into(), "kernelbase.dll".into(), "ucrtbase.dll".into(), "d3d12core.dll".into(), "dxgi.dll".into(), "xaudio2_9.dll".into(), "msvcp140.dll".into()];
    let names: Vec<String> = if names.is_empty() { defaults.to_vec() } else { names };
    println!("| image | stores (not stack) | direct | island | relocate | block start | int3 | refused | int3: why |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---|");
    for name in names {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: mapped for reading only; no entry point runs.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) };
        if module.is_null() {
            println!("| {name} | not found | | | | | | |");
            continue;
        }
        // SAFETY: a loaded image.
        let Some(text) = (unsafe { xbc_patch::text::Text::read(module as u64) }) else { continue };
        let s = xbc_patch::survey(&text);
        let n = |k: xbc_patch::Strategy| s.strategies.get(&k).copied().unwrap_or(0);
        let stores: u64 = s.strategies.values().sum::<u64>() + s.refused.values().sum::<u64>();
        let pct = |v: u64| if stores == 0 { 0.0 } else { 100.0 * v as f64 / stores as f64 };
        let why: Vec<String> = s.int3_why.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        let refused: u64 = s.refused.values().sum();
        let file = name.rsplit(['\\', '/']).next().unwrap_or(&name).to_string();
        println!(
            "| {file} | {stores} | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {} |",
            pct(n(xbc_patch::Strategy::Direct)),
            pct(n(xbc_patch::Strategy::Island)),
            pct(n(xbc_patch::Strategy::Relocate)),
            pct(n(xbc_patch::Strategy::BlockStart)),
            pct(n(xbc_patch::Strategy::Int3)),
            pct(refused),
            why.join("; ")
        );
        if !s.refused.is_empty() {
            eprintln!("{file}: refused {:?}", s.refused);
        }
        for (kind, found) in &s.shapes {
            if shapes == 0 {
                break;
            }
            let mut found: Vec<(&String, &u64)> = found.iter().collect();
            found.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let total: u64 = found.iter().map(|f| f.1).sum();
            report.push_str(&format!("\n### {file}: {kind} ({total} sites, {} shapes; the {} most common)\n", found.len(), shapes.min(found.len())));
            for (shape, n) in found.iter().take(shapes) {
                report.push_str(&format!("\n{n} sites:\n```\n{shape}```\n"));
            }
        }
        let mut handlers: Vec<(&u64, &usize)> = text.unknown_handlers.iter().collect();
        handlers.sort_by(|a, b| b.1.cmp(a.1));
        for (at, n) in handlers.iter().take(4) {
            eprintln!("{file}: handler {} for {n} functions", handler_name(module as u64, **at));
        }
    }
    if shapes > 0 {
        println!("\n## Shapes{report}");
    }
    Ok(())
}

/// A handler's import name, if its code is a `jmp [rip+x]` through the
/// image's import table.
fn handler_name(module: u64, at: u64) -> String {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};
    // SAFETY: code of a loaded image.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, 16) };
    let i = Decoder::with_ip(64, bytes, at, DecoderOptions::NONE).decode();
    let slot = if i.mnemonic() == Mnemonic::Jmp && i.op_kind(0) == OpKind::Memory && i.is_ip_rel_memory_operand() {
        i.ip_rel_memory_address()
    } else {
        return format!("+{:#x} (local code)", at - module);
    };
    let u32_at = |a: u64| unsafe { (a as *const u32).read_unaligned() };
    let nt = module + u64::from(u32_at(module + 0x3C));
    let imports = u64::from(u32_at(nt + 24 + 112 + 8));
    let mut desc = module + imports;
    while imports != 0 && u32_at(desc + 12) != 0 {
        let (names, iat) = (u64::from(u32_at(desc)), u64::from(u32_at(desc + 16)));
        let mut k = 0;
        loop {
            // SAFETY: the image's import tables.
            let entry = unsafe { ((module + names + k * 8) as *const u64).read() };
            if entry == 0 {
                break;
            }
            if module + iat + k * 8 == slot && entry >> 63 == 0 {
                // SAFETY: an IMAGE_IMPORT_BY_NAME.
                let name = unsafe { std::ffi::CStr::from_ptr((module + entry + 2) as *const i8) };
                let dll = unsafe { std::ffi::CStr::from_ptr((module + u64::from(u32_at(desc + 12))) as *const i8) };
                return format!("{}!{}", dll.to_string_lossy(), name.to_string_lossy());
            }
            k += 1;
        }
        desc += 20;
    }
    format!("+{:#x} (jump through {slot:#x})", at - module)
}

/// One run's result line, as `run --json` prints it.
#[derive(Default)]
struct Row {
    fields: std::collections::BTreeMap<String, String>,
}

impl Row {
    fn parse(line: &str) -> Row {
        let mut row = Row::default();
        let body = line.trim().trim_start_matches('{').trim_end_matches('}');
        for part in body.split(",\"") {
            let mut kv = part.splitn(2, ':');
            let (Some(k), Some(v)) = (kv.next(), kv.next()) else { continue };
            row.fields.insert(k.trim_matches('"').to_string(), v.trim_matches('"').to_string());
        }
        row
    }
    fn f(&self, k: &str) -> f64 {
        self.fields.get(k).and_then(|v| v.parse().ok()).unwrap_or(f64::NAN)
    }
    fn s(&self, k: &str) -> &str {
        self.fields.get(k).map_or("", |v| v.as_str())
    }
}

/// How one subprocess run ended.
enum Outcome {
    Done { row: Row, success: bool, stderr: String },
    Crashed { code: i32, stderr: String },
    Hung,
}

fn run_child(args: &[String], timeout: u64) -> Result<Outcome, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(&exe).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let began = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(s);
        }
        if began.elapsed() > Duration::from_secs(timeout) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (stdout, stderr) = (out_reader.join().unwrap_or_default(), err_reader.join().unwrap_or_default());
    let Some(status) = status else { return Ok(Outcome::Hung) };
    let line = stdout.lines().find(|l| l.starts_with('{'));
    Ok(match line {
        Some(l) => Outcome::Done { row: Row::parse(l), success: status.success(), stderr },
        None => Outcome::Crashed { code: status.code().unwrap_or(-1), stderr },
    })
}

fn bench(o: &Options, args: &[String]) -> Result<(), String> {
    // Pass on everything but --modes.
    let mut passed = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--modes" {
            it.next();
        } else {
            passed.push(a.clone());
        }
    }
    let modes: Vec<Mode> =
        if o.modes.is_empty() { Mode::ALL.to_vec() } else { o.modes.iter().filter_map(|m| Mode::parse(m)).collect() };
    let mut rows = Vec::new();
    for &mode in &modes {
        eprintln!("bench: {} ...", mode.name());
        let mut args = vec!["run".to_string(), "--mode".into(), mode.name().into(), "--json".into()];
        args.extend(passed.iter().cloned());
        match run_child(&args, o.timeout)? {
            Outcome::Done { row, success, stderr } => {
                if !success {
                    eprintln!("bench: {} failed:\n{stderr}", mode.name());
                }
                rows.push((mode, row));
            }
            Outcome::Crashed { code, stderr } => {
                eprintln!("bench: {} crashed ({code:#x}):\n{stderr}", mode.name());
                rows.push((mode, Row::default()));
            }
            Outcome::Hung => rows.push((mode, Row::default())),
        }
    }
    let base = rows.iter().find(|(m, _)| *m == Mode::None).map(|(_, r)| r.f("frame_median_ms"));
    println!(
        "\n{} frames ({} warm-up not counted), {} workers + main + streamer, guard unit {} KiB\n",
        o.frames, o.warmup, o.workers, o.guard_kb
    );
    println!(
        "| mode | frame median ms | p95 ms | over `none` ms | submit ms | faults/frame | int3/frame | VirtualProtect/frame | copied MB/frame | stale pages | patched sites |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    for (mode, r) in &rows {
        let over = base.map_or(f64::NAN, |b| r.f("frame_median_ms") - b);
        println!(
            "| {} | {:.2} | {:.2} | {:+.2} | {:.2} | {:.0} | {:.0} | {:.0} | {:.1} | {} | {} |",
            mode.name(),
            r.f("frame_median_ms"),
            r.f("frame_p95_ms"),
            over,
            r.f("submit_median_ms"),
            r.f("faults_per_frame"),
            r.f("breakpoints_per_frame"),
            r.f("protects_per_frame"),
            r.f("copied_mb_per_frame"),
            if *mode == Mode::None { "n/a".to_string() } else { r.s("stale_pages").to_string() },
            if *mode == Mode::Patch { format!("{} [{}]", r.s("patched_sites"), r.s("strategies")) } else { "".into() },
        );
    }
    Ok(())
}

/// A torture column: a mode and the flags that make it.
fn mode_args(column: &str) -> Option<Vec<String>> {
    let (mode, extra): (&str, &[&str]) = match column {
        "patch-reloc" => ("patch", &["--relocate"]),
        "patch-pages" => ("patch", &["--page-marks"]),
        "guards-4k" => ("guards", &["--guard-kb", "4"]),
        m => (m, &[]),
    };
    Mode::parse(mode)?;
    let mut v = vec!["--mode".to_string(), mode.to_string()];
    v.extend(extra.iter().map(|s| s.to_string()));
    Some(v)
}

fn cell(outcome: &Outcome) -> (String, String) {
    match outcome {
        Outcome::Hung => ("HANG".into(), String::new()),
        Outcome::Crashed { code, stderr } => {
            let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            (format!("CRASH {:#x}", *code as u32), last)
        }
        Outcome::Done { row, .. } => {
            if !row.s("skipped").is_empty() {
                return ("n/a".into(), row.s("skipped").to_string());
            }
            let stale = row.f("stale_pages");
            let errors = row.f("title_errors");
            let mut parts = Vec::new();
            if errors > 0.0 {
                parts.push(format!("ERR {errors}"));
            }
            if stale > 0.0 {
                parts.push(format!("STALE {stale}"));
            }
            if parts.is_empty() { ("ok".into(), String::new()) } else { (parts.join(", "), row.s("first_error").to_string()) }
        }
    }
}

fn torture(o: &Options) -> Result<(), String> {
    let columns: Vec<String> = if o.modes.is_empty() { TORTURE_MODES.split(',').map(str::to_string).collect() } else { o.modes.clone() };
    for c in &columns {
        mode_args(c).ok_or(format!("unknown mode {c}"))?;
    }
    let cases: Vec<&Case> =
        if o.cases.is_empty() { CASES.iter().collect() } else { o.cases.iter().filter_map(|n| CASES.iter().find(|c| c.name == n)).collect() };
    // (row label, case, hooks)
    let mut rows = Vec::new();
    for c in &cases {
        rows.push((c.name.to_string(), *c, true));
        if c.hooks_matter {
            rows.push((format!("{} (raw)", c.name), *c, false));
        }
    }
    let mut results: Vec<Vec<Outcome>> = Vec::new();
    for (label, case, hooks) in &rows {
        let mut line = Vec::new();
        for column in &columns {
            let frames = if o.frames_given { o.frames } else { case.frames };
            let mut args = vec!["run".to_string(), "--json".into(), "--case".into(), case.name.into(), "--frames".into(), frames.to_string()];
            args.extend(["--warmup".into(), (frames / 4).max(1).to_string(), "--workers".into(), o.workers.to_string()]);
            args.extend(mode_args(column).unwrap());
            if !hooks {
                args.push("--no-hooks".into());
            }
            let began = Instant::now();
            let outcome = run_child(&args, o.timeout)?;
            let (text, why) = cell(&outcome);
            eprintln!("{label:24} {column:12} {text:16} {:6.1}s {why}", began.elapsed().as_secs_f64());
            line.push(outcome);
        }
        results.push(line);
    }
    println!("\n## Correctness\n");
    println!("| case | {} |", columns.join(" | "));
    println!("|---|{}|", columns.iter().map(|_| "---").collect::<Vec<_>>().join("|"));
    for ((label, _, _), line) in rows.iter().zip(&results) {
        let cells: Vec<String> = line.iter().map(|r| cell(r).0).collect();
        println!("| {label} | {} |", cells.join(" | "));
    }
    println!("\n## Cost (frame median ms; faults + int3 per frame)\n");
    println!("| case | {} |", columns.join(" | "));
    println!("|---|{}|", columns.iter().map(|_| "---:").collect::<Vec<_>>().join("|"));
    for ((label, _, _), line) in rows.iter().zip(&results) {
        let cells: Vec<String> = line
            .iter()
            .map(|r| match r {
                Outcome::Done { row, .. } if row.s("skipped").is_empty() => {
                    let traps = row.f("faults_per_frame") + row.f("breakpoints_per_frame");
                    format!("{:.2} ({:.0})", row.f("frame_median_ms"), traps)
                }
                _ => "".into(),
            })
            .collect();
        println!("| {label} | {} |", cells.join(" | "));
    }
    println!("\n## Why, where something failed\n");
    for ((label, _, _), line) in rows.iter().zip(&results) {
        for (column, r) in columns.iter().zip(line) {
            let (text, why) = cell(r);
            if text != "ok" && !why.is_empty() {
                println!("- {label} / {column}: {text}: {why}");
            }
        }
    }
    Ok(())
}
