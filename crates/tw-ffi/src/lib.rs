//! The C ABI surface: tw-core for hosts that are not Rust.
//!
//! `tw-wasm` puts the core in a browser; this puts it in a native process - a game engine, a C++
//! service, anything with a C compiler. Same discipline as that crate: this is MARSHALLING ONLY. No
//! rule, no threshold, no weight lives here. If a host needs a behaviour, it declares it in its
//! config or writes it in its `.rules` pack; the day a number appears in this file, the core has
//! stopped being the single source of truth.
//!
//! What makes it usable by a non-Rust host at all is [`domain`]: the domain is DECLARED (markers,
//! smoothing, drift, weights) rather than implemented, so a C++ caller brings a config and a rule
//! pack instead of a Rust trait impl. The core still owns every primitive - `Ema`, `PageHinkley`,
//! the window, the banding.
//!
//! # The three rules of the boundary
//!
//! 1. **No panic crosses.** Unwinding into C++ is undefined behaviour, so every entry point wraps
//!    its body in `catch_unwind` and returns a neutral value instead.
//! 2. **The caller never frees Rust memory.** Variable-length output (provenance, error messages)
//!    is COPIED into a caller-supplied buffer. The only owned objects are the two opaque handles,
//!    each created and destroyed by a matching pair of functions.
//! 3. **One thread.** Neither handle is `Sync`. Game thread only, like a `UObject`.
//!
//! Every function tolerates a null handle and returns a neutral value: a host whose initialisation
//! failed should degrade, not crash.

pub mod domain;

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

use tw_core::Engine;

use domain::{Config, DriftSpec, MarkerDomain, MarkerSpec, Sample, Smoothing, Verdict};

/// A domain under construction. Built up call by call, consumed by [`tw_engine_create`].
pub struct TwConfig {
    inner: Config,
}

/// A running detector: the compiled pack plus the per-subject state of every subject seen so far.
pub struct TwEngine {
    engine: Engine<MarkerDomain>,
    /// How many markers the config declared. Cached here so [`tw_engine_ingest`] can REJECT a
    /// value array of the wrong length instead of padding it with zeros - a marker silently pinned
    /// at 0 is a rule that silently never fires, which is the exact failure the pack compiler
    /// exists to make loud.
    marker_count: usize,
    /// Axis units per second, from the pack's `timebase`. Exposed so a host can check its own
    /// clock against what the pack was written for.
    units_per_second: f64,
}

/// The verdict for one tick. `#[repr(C)]`: this layout is the contract with the host.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TwVerdict {
    /// Weighted base before the rule bonus.
    pub base: f64,
    /// Capped bonus from the rules that fired.
    pub bonus: f64,
    /// Product of the dampening factors of the rules that fired (1.0 if none).
    pub dampen: f64,
    /// The fused, smoothed, dampened score, 0..=100.
    pub score: f64,
    /// Banding of `score`: 0 no signal .. 3 strong signal.
    pub level: u8,
    /// The drift detector fired on this tick (a regime break).
    pub drift: bool,
    /// How many rules fired (see `tw_engine_why` for which, and why).
    pub fired: u32,
    /// How many decision flags were raised (see `tw_engine_has_flag`).
    pub flags: u32,
}

// --- construction du domaine ----------------------------------------------------------------

/// Creates an empty config. Free it with [`tw_config_free`], or hand it to [`tw_engine_create`]
/// (which does NOT take ownership - the caller still frees it).
#[unsafe(no_mangle)]
pub extern "C" fn tw_config_new() -> *mut TwConfig {
    catch_unwind(|| {
        Box::into_raw(Box::new(TwConfig {
            inner: Config::default(),
        }))
    })
    .unwrap_or(std::ptr::null_mut())
}

/// Frees a config. Null is accepted, like `free`.
///
/// # Safety
/// `cfg` must come from [`tw_config_new`] and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_free(cfg: *mut TwConfig) {
    if cfg.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(cfg) })));
}

/// Declares a RAW marker (used as pushed). Returns its index, or -1 on failure.
///
/// Raw is for impulses - 1.0 on the tick something happened, 0.0 otherwise - and for values the
/// host derives itself. Indices are assigned in declaration order and are the order
/// [`tw_engine_ingest`] expects its values in.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_add_marker(cfg: *mut TwConfig, name: *const c_char) -> i32 {
    unsafe { add_marker(cfg, name, Smoothing::Raw, 0.0) }
}

/// Declares a SMOOTHED marker: the core keeps an `Ema` with `alpha` and the rules see the smoothed
/// value. `weight` is its share of the base score (0.0 for a marker that only feeds rules).
/// Returns its index, or -1 on failure.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_add_smoothed_marker(
    cfg: *mut TwConfig,
    name: *const c_char,
    alpha: f64,
    weight: f64,
) -> i32 {
    unsafe { add_marker(cfg, name, Smoothing::Ema { alpha }, weight) }
}

unsafe fn add_marker(
    cfg: *mut TwConfig,
    name: *const c_char,
    smoothing: Smoothing,
    weight: f64,
) -> i32 {
    if cfg.is_null() || name.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(name) = (unsafe { CStr::from_ptr(name) }).to_str() else {
            return -1;
        };
        let cfg = unsafe { &mut *cfg };
        if cfg.inner.index_of(name).is_some() {
            return -1; // un nom deux fois: le pack ne saurait plus lequel il designe
        }
        cfg.inner.markers.push(MarkerSpec {
            name: name.to_string(),
            smoothing,
            weight,
        });
        (cfg.inner.markers.len() - 1) as i32
    }))
    .unwrap_or(-1)
}

/// Points the drift detector at marker `index` with Page-Hinkley parameters `delta`/`lambda`.
/// Returns false if the index is unknown. This is the single `drift_rising` channel the DSL sees.
///
/// `restart_on_signal` says what a declared change point does to the detector's own reference.
/// Pass `true` if your rules read drift as a per-tick EVENT: the detector then re-bases on the
/// regime it just found, so one break is reported once. Pass `false` to keep the whole history as
/// the reference, which suits a reader asking "has this subject ever escalated" and keeps
/// signalling while the subject stays above its historical norm.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_track_drift(
    cfg: *mut TwConfig,
    index: i32,
    delta: f64,
    lambda: f64,
    restart_on_signal: bool,
) -> bool {
    if cfg.is_null() || index < 0 {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let cfg = unsafe { &mut *cfg };
        let idx = index as usize;
        if idx >= cfg.inner.markers.len() {
            return false;
        }
        cfg.inner.drift = Some(DriftSpec {
            marker: idx,
            delta,
            lambda,
            restart_on_signal,
        });
        true
    }))
    .unwrap_or(false)
}

/// Sets how many ticks of history the temporal operators can see. Must cover the widest window any
/// rule asks for, or those rules can never match.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_set_window(cfg: *mut TwConfig, ticks: u32) {
    if cfg.is_null() || ticks == 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        unsafe { &mut *cfg }.inner.window_cap = ticks as usize;
    }));
}

/// Sets the smoothing of the fused score itself (how fast the verdict may move). Default 0.25.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_set_score_alpha(cfg: *mut TwConfig, alpha: f64) {
    if cfg.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        unsafe { &mut *cfg }.inner.score_alpha = alpha;
    }));
}

// --- moteur ------------------------------------------------------------------------------------

/// Compiles `rules_src` against `cfg` and returns a running engine.
///
/// Returns null if the pack does not compile - typically because it names a marker the config never
/// declared, which is exactly the failure worth catching at startup rather than wondering later why
/// a rule never fires. When that happens the reason is written into `err` (a caller-supplied buffer;
/// pass null to ignore it).
///
/// The config is BORROWED: the caller still owns it and must still free it.
///
/// # Safety
/// `cfg` must be a valid config handle, `rules_src` a valid NUL-terminated C string, and `err`
/// either null or writable for `err_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_create(
    cfg: *const TwConfig,
    rules_src: *const c_char,
    err: *mut c_char,
    err_cap: usize,
) -> *mut TwEngine {
    if cfg.is_null() || rules_src.is_null() {
        unsafe { write_cstr("config ou regles absentes", err, err_cap) };
        return std::ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(src) = (unsafe { CStr::from_ptr(rules_src) }).to_str() else {
            unsafe { write_cstr("les regles ne sont pas de l'UTF-8 valide", err, err_cap) };
            return std::ptr::null_mut();
        };
        let config = unsafe { &*cfg }.inner.clone();
        let marker_count = config.markers.len();
        match MarkerDomain::new(config, src) {
            Ok(domain) => {
                let units_per_second = domain.timebase().units_per_second() as f64;
                Box::into_raw(Box::new(TwEngine {
                    engine: Engine::new(domain),
                    marker_count,
                    units_per_second,
                }))
            }
            Err(message) => {
                unsafe { write_cstr(&message, err, err_cap) };
                std::ptr::null_mut()
            }
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Destroys an engine and everything it remembers. Null is accepted.
///
/// # Safety
/// `handle` must come from [`tw_engine_create`] and must not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_destroy(handle: *mut TwEngine) {
    if handle.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(handle) })));
}

/// Pushes one tick for `subject`: `count` raw marker values, in declaration order, stamped at `ts`
/// units of host time (see [`tw_engine_units_per_second`]). Writes the verdict to `out` (which may
/// be null).
///
/// Returns false if the call was malformed: null handle or values, unreadable subject, or `count`
/// that is not exactly the number of markers the config declared. That last one is a REFUSAL, not
/// a tolerance: padding a short array with zeros would pin a marker at 0 for the whole session, and
/// a marker pinned at 0 is a rule that never fires, reported by nothing. The pack compiler already
/// refuses a name it does not know; this is the same failure at the other end of the same contract.
///
/// `ts` matters: the temporal operators' bounds are expressed on this axis, so a host that always
/// passes 0 will find that `precedes within N seconds` never matches.
///
/// # Safety
/// `handle` must be valid, `subject` a valid C string, `values` readable for `count` doubles, and
/// `out` either null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_ingest(
    handle: *mut TwEngine,
    subject: *const c_char,
    ts: i64,
    values: *const f64,
    count: usize,
    out: *mut TwVerdict,
) -> bool {
    if handle.is_null() || subject.is_null() || values.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return false;
        };
        if count != unsafe { &*handle }.marker_count {
            return false;
        }
        let raw = unsafe { std::slice::from_raw_parts(values, count) }.to_vec();
        let handle = unsafe { &mut *handle };
        let verdict = handle.engine.ingest(Sample {
            subject: subject.to_string(),
            ts,
            raw,
        });
        if let (Some(v), false) = (verdict, out.is_null()) {
            unsafe { *out = to_abi(&v) };
        }
        true
    }))
    .unwrap_or(false)
}

/// Converts the domain verdict into its ABI form.
fn to_abi(v: &Verdict) -> TwVerdict {
    TwVerdict {
        base: v.base,
        bonus: v.bonus,
        dampen: v.dampen,
        score: v.score,
        level: v.level,
        drift: v.drift,
        // `why` holds one entry per fired rule, joined by "; " - counting separators is cheaper
        // than carrying a second vector across the boundary just to report a length.
        fired: if v.why.is_empty() {
            0
        } else {
            (v.why.matches("; ").count() + 1) as u32
        },
        flags: v.flags.len() as u32,
    }
}

/// Reads back the last verdict of `subject` without ingesting. Neutral if the subject is unknown.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_verdict(
    handle: *const TwEngine,
    subject: *const c_char,
    out: *mut TwVerdict,
) -> bool {
    if handle.is_null() || subject.is_null() || out.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return false;
        };
        match unsafe { &*handle }.engine.state(subject) {
            Some(state) => {
                unsafe { *out = to_abi(&state.last) };
                true
            }
            None => false,
        }
    }))
    .unwrap_or(false)
}

/// Forgets everything the engine remembers about `subject`: its smoothing state, its drift
/// accumulator, its history window and its last verdict. Returns whether there was anything to
/// forget. Other subjects are untouched.
///
/// Call this when the thing a subject NAMED stops existing. Subject names usually come from a pool
/// the host reuses (a slot, a squad id, a session number), and without this the next tenant of a
/// name inherits the previous one's state: the same situation then scores differently depending on
/// who held the name before it, which is indistinguishable from the detector being wrong. It is
/// also what bounds memory for a host whose subject names are unbounded.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_forget(handle: *mut TwEngine, subject: *const c_char) -> bool {
    if handle.is_null() || subject.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return false;
        };
        unsafe { &mut *handle }.engine.forget(subject)
    }))
    .unwrap_or(false)
}

/// How many `ts` units make one second, as the pack's `timebase` directive declares (1 for the
/// default seconds, 1000 for milliseconds). 0 if the handle is null.
///
/// Check this against your own clock at startup. The pack writes its bounds in seconds and the host
/// stamps whatever it stamps; nothing else in this surface can notice when the two stop agreeing,
/// and the symptom is every temporal rule quietly meaning something other than what it says.
///
/// # Safety
/// `handle` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_units_per_second(handle: *const TwEngine) -> f64 {
    if handle.is_null() {
        return 0.0;
    }
    catch_unwind(AssertUnwindSafe(|| unsafe { &*handle }.units_per_second)).unwrap_or(0.0)
}

/// Was decision flag `flag` raised by `subject`'s last tick? This is how a host wires a rule to an
/// effect without the core knowing what the effect is.
///
/// # Safety
/// `handle` must be valid or null; `subject` and `flag` valid C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_has_flag(
    handle: *const TwEngine,
    subject: *const c_char,
    flag: *const c_char,
) -> bool {
    if handle.is_null() || subject.is_null() || flag.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let (Ok(subject), Ok(flag)) = (
            unsafe { CStr::from_ptr(subject) }.to_str(),
            unsafe { CStr::from_ptr(flag) }.to_str(),
        ) else {
            return false;
        };
        unsafe { &*handle }
            .engine
            .state(subject)
            .is_some_and(|s| s.last.flags.iter().any(|f| f == flag))
    }))
    .unwrap_or(false)
}

/// The number `subject`'s last tick published under `name` (a `set` effect), written to `out`.
/// Returns false - and leaves `out` untouched - when no fired rule set that name.
///
/// The quantified sibling of [`tw_engine_has_flag`], and deliberately a FUNCTION rather than a
/// field on [`TwVerdict`]: that struct is the binary contract a vendored host links against, so
/// growing it would break every already-shipped build. Asking by name costs one call and breaks
/// nothing.
///
/// When several fired rules set the same name, the one furthest down the pack wins (the core's
/// documented last-writer-wins fold).
///
/// # Safety
/// `handle` must be valid or null; `subject` and `name` valid C strings; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_directive(
    handle: *const TwEngine,
    subject: *const c_char,
    name: *const c_char,
    out: *mut f64,
) -> bool {
    if handle.is_null() || subject.is_null() || name.is_null() || out.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let (Ok(subject), Ok(name)) = (
            unsafe { CStr::from_ptr(subject) }.to_str(),
            unsafe { CStr::from_ptr(name) }.to_str(),
        ) else {
            return false;
        };
        let Some(state) = unsafe { &*handle }.engine.state(subject) else {
            return false;
        };
        // Last writer wins: scan from the end, exactly as `Outcome::directive` does.
        let Some((_, value)) = state.last.directives.iter().rev().find(|(n, _)| n == name) else {
            return false;
        };
        unsafe { *out = *value };
        true
    }))
    .unwrap_or(false)
}

/// The maintained (post-smoothing) value of marker `index` for `subject`. What the detector
/// actually thinks that marker is right now, for a debug display.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_marker(
    handle: *const TwEngine,
    subject: *const c_char,
    index: i32,
) -> f64 {
    if handle.is_null() || subject.is_null() || index < 0 {
        return 0.0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return 0.0;
        };
        unsafe { &*handle }
            .engine
            .state(subject)
            .map(|s| s.value(index as usize))
            .unwrap_or(0.0)
    }))
    .unwrap_or(0.0)
}

/// Copies the PROVENANCE of `subject`'s last tick into `buf`, NUL-terminated: which rules fired,
/// on what witness, at what instant. Returns bytes written, excluding the NUL; 0 if none fired.
///
/// This is the explainability crossing the ABI. Without it the host sees a number move and cannot
/// say why, and Thalweg is just a score.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string; `buf` writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_why(
    handle: *const TwEngine,
    subject: *const c_char,
    buf: *mut c_char,
    cap: usize,
) -> usize {
    if handle.is_null() || subject.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return 0;
        };
        match unsafe { &*handle }.engine.state(subject) {
            Some(state) => unsafe { write_cstr(&state.last.why, buf, cap) },
            None => 0,
        }
    }))
    .unwrap_or(0)
}

// --- utilitaires -------------------------------------------------------------------------------

/// The core's score-to-level banding, exposed so a host that fuses its own score can band it the
/// same way rather than inventing thresholds.
#[unsafe(no_mangle)]
pub extern "C" fn tw_level_of(score: f64) -> u8 {
    tw_core::level_of(score)
}

/// Version of this ABI, as a static C string (never freed). Log it at host startup so it is obvious
/// which binary is actually loaded.
#[unsafe(no_mangle)]
pub extern "C" fn tw_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

/// SELF TEST, with no handle and no pointer: builds a tiny domain, pushes `ticks` of a rising
/// signal, and returns the score reached. The FIRST call to make from a new host - a value > 0
/// means the whole stack works in this process: the link, the DSL, the smoothing, the fusion, the
/// banding. Returns -1.0 if anything panicked.
#[unsafe(no_mangle)]
pub extern "C" fn tw_selftest(ticks: u32) -> f64 {
    catch_unwind(|| {
        let config = Config {
            markers: vec![MarkerSpec::smoothed("rate", 0.3, 1.0)],
            drift: None,
            window_cap: 16,
            score_alpha: 0.5,
        };
        let rules = "rule hot:\n  when rate high\n  then add 10 points\n  because \"autotest\"\n";
        let Ok(domain) = MarkerDomain::new(config, rules) else {
            return -1.0;
        };
        let mut engine = Engine::new(domain);
        let mut score = 0.0;
        for ts in 0..ticks as i64 {
            if let Some(v) = engine.ingest(Sample {
                subject: "selftest".into(),
                ts,
                raw: vec![1.0],
            }) {
                score = v.score;
            }
        }
        score
    })
    .unwrap_or(-1.0)
}

/// Copies `src` into a C buffer of capacity `cap`, NUL-terminated. Returns bytes written, excluding
/// the NUL. Truncates rather than overflowing, and never splits a multi-byte character.
unsafe fn write_cstr(src: &str, buf: *mut c_char, cap: usize) -> usize {
    if buf.is_null() || cap == 0 {
        return 0;
    }
    let mut n = src.len().min(cap - 1);
    while n > 0 && !src.is_char_boundary(n) {
        n -= 1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), buf as *mut u8, n);
        *buf.add(n) = 0;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one-call proof of life a new host makes first.
    #[test]
    fn selftest_reports_a_positive_score() {
        let score = tw_selftest(12);
        assert!(score > 0.0, "l'autotest doit scorer, got {score}");
        assert!(score <= 100.0, "le score reste borne, got {score}");
    }

    /// The nominal lifecycle as C sees it: declare markers, compile a pack, push ticks, read back.
    #[test]
    fn declare_compile_ingest_read() {
        unsafe {
            let cfg = tw_config_new();
            let rate = tw_config_add_smoothed_marker(cfg, c"rate".as_ptr(), 0.3, 1.0);
            let spike = tw_config_add_marker(cfg, c"spike".as_ptr());
            assert_eq!((rate, spike), (0, 1), "les indices suivent la declaration");
            assert!(tw_config_track_drift(cfg, rate, 0.01, 0.15, true));
            tw_config_set_window(cfg, 32);

            let rules = c"rule hot:\n  when rate high\n  then add 20 points\n  because \"soutenu\"\n\nrule burst:\n  when spike high\n  then flag on alarm\n  because \"impulsion\"\n";
            let mut err = [0 as c_char; 256];
            let engine = tw_engine_create(cfg, rules.as_ptr(), err.as_mut_ptr(), err.len());
            assert!(!engine.is_null(), "le pack doit compiler");
            tw_config_free(cfg); // le moteur ne depend plus du config

            let mut verdict = TwVerdict::default();
            for ts in 0..12 {
                let values = [1.0, 0.0];
                assert!(tw_engine_ingest(
                    engine,
                    c"s1".as_ptr(),
                    ts,
                    values.as_ptr(),
                    values.len(),
                    &mut verdict
                ));
            }
            assert!(verdict.score > 0.0, "le score monte");
            assert!(verdict.fired >= 1, "au moins une regle a tire");
            assert!(
                tw_engine_marker(engine, c"s1".as_ptr(), 0) > 0.0,
                "le marqueur lisse est lisible"
            );

            // Le flag ne se leve que sur l'impulsion.
            assert!(!tw_engine_has_flag(
                engine,
                c"s1".as_ptr(),
                c"alarm".as_ptr()
            ));
            let values = [1.0, 1.0];
            tw_engine_ingest(
                engine,
                c"s1".as_ptr(),
                12,
                values.as_ptr(),
                values.len(),
                &mut verdict,
            );
            assert!(
                tw_engine_has_flag(engine, c"s1".as_ptr(), c"alarm".as_ptr()),
                "l'impulsion leve le flag"
            );

            let mut why = [0 as c_char; 256];
            let n = tw_engine_why(engine, c"s1".as_ptr(), why.as_mut_ptr(), why.len());
            let text = CStr::from_ptr(why.as_ptr()).to_str().unwrap();
            assert_eq!(n, text.len());
            assert!(
                text.contains("burst"),
                "la provenance nomme la regle: {text}"
            );

            tw_engine_destroy(engine);
        }
    }

    /// A pack naming an undeclared marker fails, and says which one - the caller must be able to
    /// fix the typo without reading Rust.
    #[test]
    fn a_bad_pack_reports_why() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_marker(cfg, c"known".as_ptr());
            let mut err = [0 as c_char; 256];
            let engine = tw_engine_create(
                cfg,
                c"rule oops:\n  when ghost high\n  then add 5 points\n  because \"x\"\n".as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(engine.is_null(), "un pack invalide ne rend pas de moteur");
            let message = CStr::from_ptr(err.as_ptr()).to_str().unwrap();
            assert!(
                message.contains("ghost"),
                "l'erreur nomme le marqueur: {message}"
            );
            tw_config_free(cfg);
        }
    }

    /// Bad calls are absorbed: the host must never fall over because of a caller mistake.
    #[test]
    fn the_boundary_absorbs_bad_calls() {
        unsafe {
            let values = [1.0];
            assert!(!tw_engine_ingest(
                std::ptr::null_mut(),
                c"s".as_ptr(),
                0,
                values.as_ptr(),
                1,
                std::ptr::null_mut()
            ));
            assert_eq!(tw_engine_marker(std::ptr::null(), c"s".as_ptr(), 0), 0.0);
            assert_eq!(
                tw_engine_why(std::ptr::null(), c"s".as_ptr(), std::ptr::null_mut(), 0),
                0
            );
            assert!(!tw_engine_has_flag(
                std::ptr::null(),
                c"s".as_ptr(),
                c"f".as_ptr()
            ));
            assert!(!tw_engine_forget(std::ptr::null_mut(), c"s".as_ptr()));
            tw_engine_destroy(std::ptr::null_mut());
            tw_config_free(std::ptr::null_mut());
            assert_eq!(
                tw_config_add_marker(std::ptr::null_mut(), c"x".as_ptr()),
                -1
            );

            // Un marqueur declare deux fois est refuse (sinon le pack ne saurait pas lequel viser).
            let cfg = tw_config_new();
            assert_eq!(tw_config_add_marker(cfg, c"dup".as_ptr()), 0);
            assert_eq!(tw_config_add_marker(cfg, c"dup".as_ptr()), -1);
            // Une derive sur un indice inconnu est refusee.
            assert!(!tw_config_track_drift(cfg, 99, 0.1, 0.1, true));
            tw_config_free(cfg);
        }
    }

    /// Forgetting a subject must actually erase its SERIES, not just its last verdict. The check
    /// that matters is the smoothed marker: an `Ema` that was warmed to ~1.0 and then forgotten has
    /// to RESEED on the next value, so a fresh tenant of the name reads what it pushed rather than
    /// what its predecessor left behind.
    #[test]
    fn forgetting_a_subject_restarts_its_series() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_smoothed_marker(cfg, c"rate".as_ptr(), 0.3, 1.0);
            let engine = tw_engine_create(
                cfg,
                c"rule hot:\n  when rate high\n  then add 10 points\n  because \"x\"\n".as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            tw_config_free(cfg);

            let hot = [1.0];
            for ts in 0..20 {
                tw_engine_ingest(
                    engine,
                    c"slot0".as_ptr(),
                    ts,
                    hot.as_ptr(),
                    1,
                    std::ptr::null_mut(),
                );
            }
            let warm = tw_engine_marker(engine, c"slot0".as_ptr(), 0);
            assert!(warm > 0.9, "le marqueur est chaud, got {warm}");

            assert!(tw_engine_forget(engine, c"slot0".as_ptr()));
            assert!(
                !tw_engine_forget(engine, c"slot0".as_ptr()),
                "oublier deux fois ne trouve plus rien"
            );
            let mut verdict = TwVerdict::default();
            assert!(
                !tw_engine_verdict(engine, c"slot0".as_ptr(), &mut verdict),
                "le sujet a disparu"
            );

            // Le nouveau locataire du meme nom repart de zero, pas de l'etat du precedent.
            let cold = [0.0];
            tw_engine_ingest(
                engine,
                c"slot0".as_ptr(),
                20,
                cold.as_ptr(),
                1,
                std::ptr::null_mut(),
            );
            assert_eq!(
                tw_engine_marker(engine, c"slot0".as_ptr(), 0),
                0.0,
                "l'Ema reseede sur la premiere valeur du nouveau locataire"
            );
            tw_engine_destroy(engine);
        }
    }

    /// A value array of the wrong length is REFUSED. Padding it would pin a marker at 0 for the
    /// whole session, and nothing downstream could tell that from a marker that is genuinely quiet.
    #[test]
    fn a_wrong_value_count_is_refused() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_smoothed_marker(cfg, c"rate".as_ptr(), 0.3, 1.0);
            tw_config_add_marker(cfg, c"spike".as_ptr());
            let engine = tw_engine_create(
                cfg,
                c"rule hot:\n  when rate high\n  then add 10 points\n  because \"x\"\n".as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            tw_config_free(cfg);

            let short = [1.0];
            let right = [1.0, 0.0];
            let long = [1.0, 0.0, 1.0];
            assert!(
                !tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    0,
                    short.as_ptr(),
                    1,
                    std::ptr::null_mut()
                ),
                "un tableau trop court est refuse"
            );
            assert!(
                !tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    0,
                    long.as_ptr(),
                    3,
                    std::ptr::null_mut()
                ),
                "un tableau trop long aussi: c'est le meme desaccord"
            );
            assert!(
                tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    0,
                    right.as_ptr(),
                    2,
                    std::ptr::null_mut()
                ),
                "le bon compte passe"
            );
            // Le sujet n'existe que par l'ingest VALIDE: les deux refus n'ont rien cree.
            let mut verdict = TwVerdict::default();
            assert!(
                tw_engine_verdict(engine, c"s".as_ptr(), &mut verdict),
                "le seul ingest accepte a bien cree le sujet"
            );
            assert!(
                !tw_engine_verdict(engine, c"jamais".as_ptr(), &mut verdict),
                "et rien d'autre n'a ete cree en chemin"
            );
            tw_engine_destroy(engine);
        }
    }

    /// The pack's time axis crosses the ABI, so a host can check it against its own clock instead
    /// of discovering the mismatch as rules that never fire.
    #[test]
    fn the_pack_reports_its_time_axis() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_marker(cfg, c"a".as_ptr());
            let rules = c"rule r:\n  when a high\n  then add 1 points\n  because \"x\"\n";
            let engine = tw_engine_create(cfg, rules.as_ptr(), std::ptr::null_mut(), 0);
            assert_eq!(
                tw_engine_units_per_second(engine),
                1.0,
                "par defaut le pack parle en secondes"
            );
            tw_engine_destroy(engine);

            let ms = c"timebase milliseconds\nrule r:\n  when a high\n  then add 1 points\n  because \"x\"\n";
            let engine = tw_engine_create(cfg, ms.as_ptr(), std::ptr::null_mut(), 0);
            assert_eq!(tw_engine_units_per_second(engine), 1000.0);
            tw_engine_destroy(engine);
            tw_config_free(cfg);

            assert_eq!(tw_engine_units_per_second(std::ptr::null()), 0.0);
        }
    }

    /// An unknown subject reads back neutral rather than inventing a verdict.
    #[test]
    fn an_unknown_subject_is_neutral() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_smoothed_marker(cfg, c"rate".as_ptr(), 0.3, 1.0);
            let engine = tw_engine_create(
                cfg,
                c"rule hot:\n  when rate high\n  then add 10 points\n  because \"x\"\n".as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            tw_config_free(cfg);
            let mut verdict = TwVerdict::default();
            assert!(!tw_engine_verdict(
                engine,
                c"jamais-vu".as_ptr(),
                &mut verdict
            ));
            assert_eq!(verdict.score, 0.0);
            tw_engine_destroy(engine);
        }
    }
}
