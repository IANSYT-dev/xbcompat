//! The platform the title runs on: its imports (`xbc_abi::HostApi`), backed
//! by the tracker, and the frame timing around its submissions.

use crate::Options;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use xbc_abi::{ABI_VERSION, FAILED, HostApi, OK, Range, TITLE_ENTRY, TitleConfig, TitleMain, UNSUPPORTED};
use xbc_watch::{Mode, Snapshot, Watch, timed};

struct Frame {
    frame_ms: f64,
    submit_ms: f64,
    counts: Snapshot,
    submitted_bytes: u64,
}

struct State {
    frames: Vec<Frame>,
    last_end: Instant,
    last_counts: Snapshot,
    stale_pages: u64,
    verified_pages: u64,
    first_stale: Vec<(usize, u64)>,
    patched_by_frame: Vec<u64>,
    errors: Vec<(usize, String)>,
    error_count: u64,
    skipped: Option<String>,
}

struct Host {
    watch: &'static Watch,
    verify: bool,
    state: Mutex<State>,
}

fn host(ctx: *mut c_void) -> &'static Host {
    // SAFETY: the context is the leaked Host made by `run`.
    unsafe { &*(ctx as *const Host) }
}

fn text(t: *const u8, bytes: usize) -> String {
    // SAFETY: the title passes `bytes` of UTF-8.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(t, bytes) }).into_owned()
}

unsafe extern "C" fn alloc_graphics(ctx: *mut c_void, bytes: usize) -> *mut u8 {
    match host(ctx).watch.alloc(bytes) {
        Ok(at) => at as *mut u8,
        Err(e) => {
            eprintln!("alloc_graphics: {e}");
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn alias_graphics(ctx: *mut c_void, at: *mut u8, bytes: usize) -> *mut u8 {
    host(ctx).watch.alias(at as u64, bytes).map_or(std::ptr::null_mut(), |a| a as *mut u8)
}

unsafe extern "C" fn stream_read(ctx: *mut c_void, dst: *mut u8, bytes: usize, seed: u64) {
    host(ctx).watch.host_write(dst as u64, bytes, |to| {
        let mut x = seed | 1;
        let to = to as *mut u64;
        for k in 0..bytes / 8 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // SAFETY: the title's buffer, `bytes` long.
            unsafe { to.add(k).write_unaligned(x) };
        }
    });
}

unsafe extern "C" fn submit(ctx: *mut c_void, ranges: *const Range, count: usize) {
    let h = host(ctx);
    // SAFETY: the title passes `count` ranges.
    let ranges = unsafe { std::slice::from_raw_parts(ranges, count) };
    let mut s = h.state.lock().unwrap();
    let ((), submit_ms) = timed(|| h.watch.submit(ranges));
    let now = Instant::now();
    let counts = h.watch.snapshot();
    let frame = Frame {
        frame_ms: now.duration_since(s.last_end).as_secs_f64() * 1000.0,
        submit_ms,
        counts: counts.since(&s.last_counts),
        submitted_bytes: ranges.iter().map(|r| r.bytes as u64).sum(),
    };
    s.last_counts = counts;
    let index = s.frames.len();
    s.frames.push(frame);
    if h.verify {
        let v = h.watch.verify(ranges);
        s.verified_pages += v.pages;
        s.stale_pages += v.stale_pages;
        for at in v.first_stale {
            if s.first_stale.len() < 8 {
                s.first_stale.push((index, at));
            }
        }
    }
    let patched = h.watch.patch_stats().map_or(0, |p| p.patched);
    s.patched_by_frame.push(patched);
    // Counted from here: the verification is not the frame's cost.
    s.last_end = Instant::now();
    s.last_counts = h.watch.snapshot();
}

unsafe extern "C" fn log(_ctx: *mut c_void, t: *const u8, bytes: usize) {
    eprintln!("{}", text(t, bytes));
}

unsafe extern "C" fn fail(ctx: *mut c_void, t: *const u8, bytes: usize) {
    let mut s = host(ctx).state.lock().unwrap();
    s.error_count += 1;
    if s.errors.len() < 4 {
        let frame = s.frames.len();
        s.errors.push((frame, text(t, bytes)));
    }
}

unsafe extern "C" fn skip(ctx: *mut c_void, t: *const u8, bytes: usize) {
    host(ctx).state.lock().unwrap().skipped.get_or_insert(text(t, bytes));
}

unsafe extern "C" fn external_fill(ctx: *mut c_void, dst: *mut u8, bytes: usize, seed: u64, how: u32) -> i32 {
    crate::external::fill(host(ctx).watch, dst as u64, bytes, seed, how)
}

unsafe extern "C" fn reserve_tiled(ctx: *mut c_void, bytes: usize) -> *mut u8 {
    host(ctx).watch.reserve_tiled(bytes).map_or(std::ptr::null_mut(), |a| a as *mut u8)
}

unsafe extern "C" fn alloc_physical(ctx: *mut c_void, bytes: usize) -> u64 {
    host(ctx).watch.alloc_physical(bytes).unwrap_or(u64::MAX)
}

unsafe extern "C" fn map_tiles(ctx: *mut c_void, at: *mut u8, pool: u64, offset: usize, bytes: usize) -> i32 {
    match host(ctx).watch.map_tiles(at as u64, pool, offset, bytes) {
        Ok(()) => OK,
        Err(e) if e.contains("write watch") => UNSUPPORTED,
        Err(e) => {
            eprintln!("map_tiles: {e}");
            FAILED
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

pub fn run(o: &Options) -> Result<(), String> {
    let wide: Vec<u16> = o.title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: loading the stand-in title, our own DLL.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(format!("cannot load {}", o.title));
    }
    // SAFETY: the title's exported entry point has the ABI's signature.
    let entry: TitleMain = unsafe {
        std::mem::transmute(GetProcAddress(module, TITLE_ENTRY.as_ptr()).ok_or("the title exports no title_main")?)
    };
    let watch = Watch::init(xbc_watch::Options {
        mode: o.mode,
        guard_kb: o.guard_kb,
        relocate: o.relocate,
        line_marks: o.line_marks,
        title_only: o.title_only.then_some(module as u64),
    })?;
    if let Some(p) = watch.patcher() {
        let targets = p.prepare(module as u64).unwrap_or(0);
        eprintln!("patcher: {targets} branch targets known in the title's code");
    }
    if o.hooks {
        // SAFETY: the title is loaded and not yet running.
        let bound = unsafe { crate::hooks::install(module as u64, watch) };
        eprintln!("hooks: {}", bound.join(", "));
    }
    let h: &'static Host = Box::leak(Box::new(Host {
        watch,
        verify: o.verify && o.mode != Mode::None,
        state: Mutex::new(State {
            frames: Vec::new(),
            last_end: Instant::now(),
            last_counts: Snapshot::default(),
            stale_pages: 0,
            verified_pages: 0,
            first_stale: Vec::new(),
            patched_by_frame: Vec::new(),
            errors: Vec::new(),
            error_count: 0,
            skipped: None,
        }),
    }));
    let api = HostApi {
        version: ABI_VERSION,
        ctx: h as *const Host as *mut c_void,
        alloc_graphics,
        alias_graphics,
        stream_read,
        submit,
        log,
        fail,
        skip,
        external_fill,
        reserve_tiled,
        alloc_physical,
        map_tiles,
    };
    let mut case = [0u8; 32];
    case[..o.case.len().min(31)].copy_from_slice(&o.case.as_bytes()[..o.case.len().min(31)]);
    let config = TitleConfig { version: ABI_VERSION, workers: o.workers, frames: o.frames, seed: o.seed, alias: o.alias as u32, case };
    h.state.lock().unwrap().last_end = Instant::now();
    // SAFETY: the title's entry point, with a table that outlives it.
    let code = unsafe { entry(&api, &config) };
    if code != 0 {
        return Err(format!("the title returned {code}"));
    }
    report(o, h)
}

/// A JSON string body: no quotes or commas, which the bench's parser splits on.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '"' || c == ',' || c == '\\' { ';' } else { c }).collect()
}

fn report(o: &Options, h: &Host) -> Result<(), String> {
    let s = h.state.lock().unwrap();
    let warmup = (o.warmup as usize).min(s.frames.len().saturating_sub(1));
    let counted = &s.frames[warmup..];
    let n = counted.len().max(1) as f64;
    let mut frame: Vec<f64> = counted.iter().map(|f| f.frame_ms).collect();
    let mut submit: Vec<f64> = counted.iter().map(|f| f.submit_ms).collect();
    frame.sort_by(f64::total_cmp);
    submit.sort_by(f64::total_cmp);
    let per = |f: fn(&Snapshot) -> u64| counted.iter().map(|x| f(&x.counts) as f64).sum::<f64>() / n;
    let faults = per(|c| c.faults);
    let protects = per(|c| c.protects);
    let ww = per(|c| c.write_watch_calls);
    let breakpoints = per(|c| c.breakpoints);
    let copied_mb = per(|c| c.bytes_copied) / (1 << 20) as f64;
    let compared_mb = per(|c| c.bytes_compared) / (1 << 20) as f64;
    let submitted_mb = counted.iter().map(|f| f.submitted_bytes as f64).sum::<f64>() / n / (1 << 20) as f64;
    let warm_faults: u64 = s.frames[..warmup].iter().map(|f| f.counts.faults + f.counts.patch_faults).sum();
    let patch = h.watch.patch_stats();
    fn join<K: std::fmt::Debug>(m: &std::collections::BTreeMap<K, u64>) -> String {
        m.iter().map(|(r, c)| format!("{r:?}:{c}")).collect::<Vec<_>>().join(" ")
    }
    let refused = patch.as_ref().map(|p| join(&p.refused_sites)).unwrap_or_default();
    let strategies = patch.as_ref().map(|p| join(&p.strategies)).unwrap_or_default();
    let refused_total: u64 = patch.as_ref().map_or(0, |p| p.refused_sites.values().sum());
    let last_new_site = s.patched_by_frame.windows(2).rposition(|w| w[1] != w[0]).map_or(0, |i| i + 1);
    let first_error = s.errors.first().map(|(f, e)| format!("frame {f}: {e}")).unwrap_or_default();

    if o.json {
        let mut fields = vec![
            ("mode", format!("\"{}\"", o.mode.name())),
            ("case", format!("\"{}\"", o.case)),
            ("frames", s.frames.len().to_string()),
            ("frame_median_ms", format!("{:.3}", percentile(&frame, 0.5))),
            ("frame_p95_ms", format!("{:.3}", percentile(&frame, 0.95))),
            ("submit_median_ms", format!("{:.3}", percentile(&submit, 0.5))),
            ("faults_per_frame", format!("{faults:.1}")),
            ("protects_per_frame", format!("{protects:.1}")),
            ("write_watch_per_frame", format!("{ww:.1}")),
            ("breakpoints_per_frame", format!("{breakpoints:.1}")),
            ("copied_mb_per_frame", format!("{copied_mb:.2}")),
            ("compared_mb_per_frame", format!("{compared_mb:.2}")),
            ("submitted_mb_per_frame", format!("{submitted_mb:.1}")),
            ("stale_pages", if h.verify { s.stale_pages.to_string() } else { "\"off\"".into() }),
            ("title_errors", s.error_count.to_string()),
            ("first_error", format!("\"{}\"", clean(&first_error))),
            ("skipped", format!("\"{}\"", clean(s.skipped.as_deref().unwrap_or("")))),
        ];
        if let Some(p) = &patch {
            fields.push(("patched_sites", p.patched.to_string()));
            fields.push(("strategies", format!("\"{strategies}\"")));
            fields.push(("string_sites", p.string_sites.to_string()));
            fields.push(("refused_sites", refused_total.to_string()));
            fields.push(("refusals", format!("\"{refused}\"")));
            fields.push(("redirected_threads", p.redirected_threads.to_string()));
            fields.push(("repatched", p.repatched.to_string()));
            fields.push(("patching_ms", format!("{:.2}", p.patch_ns as f64 / 1e6)));
            fields.push(("last_new_site_frame", last_new_site.to_string()));
        }
        let body: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        println!("{{{}}}", body.join(","));
    }

    eprintln!(
        "{} / {}: {} frames counted (of {}), frame median {:.2} ms, p95 {:.2} ms; submit median {:.2} ms",
        o.case,
        o.mode.name(),
        counted.len(),
        s.frames.len(),
        percentile(&frame, 0.5),
        percentile(&frame, 0.95),
        percentile(&submit, 0.5)
    );
    eprintln!(
        "  per frame: {faults:.0} faults, {breakpoints:.0} int3, {protects:.0} VirtualProtect, {ww:.0} GetWriteWatch, {copied_mb:.1} MB copied, {compared_mb:.0} MB compared, of {submitted_mb:.0} MB submitted; warm-up faults {warm_faults}"
    );
    if let Some(p) = &patch {
        eprintln!(
            "  patched {} sites [{strategies}] ({} string), refused {refused_total} [{refused}], {} threads redirected, {} repatched, {:.1} ms patching, last new site in frame {last_new_site}",
            p.patched,
            p.string_sites,
            p.redirected_threads,
            p.repatched,
            p.patch_ns as f64 / 1e6
        );
        eprintln!("  faults left to the guards, by reason: {:?}", p.refused_faults);
        for (base, targets, st) in &p.modules {
            eprintln!("  code at {base:#x}: {targets} branch targets ({st:?})");
        }
    }
    if let Some(why) = &s.skipped {
        eprintln!("  not applicable: {why}");
    }
    for (frame, e) in &s.errors {
        eprintln!("  title error in frame {frame}: {e}");
    }
    if s.error_count > 4 {
        eprintln!("  ... {} title errors in all", s.error_count);
    }
    if h.verify {
        eprintln!("  oracle: {} of {} submitted pages stale", s.stale_pages, s.verified_pages);
        for (frame, at) in &s.first_stale {
            eprintln!("    stale in frame {frame}: page {at:#x}");
        }
    }
    if s.skipped.is_none() && (s.stale_pages != 0 || s.error_count != 0) {
        return Err("the run failed".into());
    }
    Ok(())
}
