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
//! A config is built one of two ways. Marker by marker (`tw_config_add_marker` and friends), for a
//! host that builds its domain in code; or in one call from a `.domain` text
//! ([`tw_config_from_domain`]), which declares kinds, entities and categorical markers, applies
//! their maintenance attributes, and keeps the declaration so the pack can use entity selectors
//! (`drone(any) state is engaged`). Either way the host pushes every slot, every tick, in slot
//! order; [`tw_config_slot_index`] and [`tw_config_value_code`] resolve names and categorical codes
//! once at load. A `.domain` may also carry host metadata the core never interprets (`with` on a
//! marker, `host` lines); [`tw_config_slot_meta`] and [`tw_config_host_meta`] and their `_count`
//! and `_item` siblings read it back, so the host needs no parser of its own.
//!
//! # The three rules of the boundary
//!
//! 1. **No panic crosses.** Unwinding into C++ is undefined behaviour, so every entry point wraps
//!    its body in `catch_unwind` and returns a neutral value instead.
//! 2. **The caller never frees Rust memory.** Variable-length output (provenance, error messages)
//!    is COPIED into a caller-supplied buffer. The only owned objects are the two opaque handles,
//!    each created and destroyed by a matching pair of functions.
//! 3. **No concurrent mutation.** A handle may be used from any thread, and several threads may
//!    READ the same handle at once, but no call may run concurrently with a call that MUTATES
//!    that handle: `tw_engine_ingest`, `tw_engine_forget`, `tw_engine_destroy` for an engine, and
//!    every `tw_config_*` setter plus `tw_config_free` for a config. Distinct handles are
//!    independent. The simple way to honour it is the game thread only, like a `UObject`.
//!
//! Every function tolerates a null handle and returns a neutral value: a host whose initialisation
//! failed should degrade, not crash.
//!
//! An engine that caught a panic while MUTATING its state (`tw_engine_ingest`, `tw_engine_forget`)
//! is POISONED: the state may be half-updated, so from then on every call on it behaves as on a
//! null handle. Only `tw_engine_destroy` still does its job. A neutral answer is honest; a verdict
//! computed from a torn state is not.

/// The generic marker-driven domain this ABI drives. It lives in `tw-markers`; the re-export keeps
/// `tw_ffi::domain` working for Rust hosts that reached it here before the move.
pub use tw_markers as domain;

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};

use tw_core::Engine;

use domain::{Config, DriftSpec, MarkerDomain, MarkerSpec, Sample, Smoothing, State, Verdict};
use tw_lang::{MetaValue, parse_domain};

/// A domain under construction. Built up call by call, consumed by [`tw_engine_create`].
pub struct TwConfig {
    inner: Config,
}

/// A running detector: the compiled pack plus the per-subject state of every subject seen so far.
pub struct TwEngine {
    engine: Engine<MarkerDomain>,
    /// How many values the host pushes: the PUSHED slots (a `.domain`'s computed markers are
    /// not pushed). Cached here so [`tw_engine_ingest`] can REJECT a value array of the wrong
    /// length instead of padding it with zeros - a marker silently pinned at 0 is a rule that
    /// silently never fires, which is the exact failure the pack compiler exists to make loud.
    pushed_count: usize,
    /// Per marker, the size of its value set if it is categorical (a config built from a
    /// `.domain`), `None` if numeric. Cached so [`tw_engine_ingest`] can refuse a code outside the
    /// set: such a code matches no value, so the slot would silently read as "none of them".
    value_counts: Vec<Option<usize>>,
    /// Axis units per second, from the pack's `timebase`. Exposed so a host can check its own
    /// clock against what the pack was written for.
    units_per_second: f64,
    /// Set when a mutating call caught a panic: the per-subject state may be torn, so every later
    /// call answers as on a null handle (see the module doc).
    poisoned: bool,
}

// Proof backing the threading rule of the module doc: moving a handle across threads, or reading
// it from several at once, is sound as far as Rust is concerned.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<TwEngine>();
    send_sync::<TwConfig>();
};

/// A handle a call may use: not null, and not poisoned by an earlier panic.
///
/// # Safety
/// `handle` must be null or valid.
unsafe fn usable(handle: *const TwEngine) -> bool {
    !handle.is_null() && !unsafe { (*handle).poisoned }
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

// The layout a C host compiled against. `tw_thalweg.h` asserts the same numbers on its side, so a
// field added, removed or reordered on either side breaks a BUILD instead of silently shifting
// every field after it.
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<TwVerdict>() == 48);
    assert!(offset_of!(TwVerdict, base) == 0);
    assert!(offset_of!(TwVerdict, bonus) == 8);
    assert!(offset_of!(TwVerdict, dampen) == 16);
    assert!(offset_of!(TwVerdict, score) == 24);
    assert!(offset_of!(TwVerdict, level) == 32);
    assert!(offset_of!(TwVerdict, drift) == 33);
    assert!(offset_of!(TwVerdict, fired) == 36);
    assert!(offset_of!(TwVerdict, flags) == 40);
};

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

/// Builds a config from a `.domain` text (kinds, entities, markers; see `docs/entities.md`), in
/// place of a sequence of `tw_config_add_*` calls. Returns null on failure, with the reason (and
/// its line) written into `err`.
///
/// There is one marker per slot of the domain, in slot order: subject markers and entities in file
/// order, each entity giving one slot per marker of its kind. That is the order
/// [`tw_engine_ingest`] expects its values in, and slot `i` is marker index `i` everywhere else
/// ([`tw_engine_marker`]). Maintenance comes from the text: `smoothed by` makes a smoothed marker
/// with that alpha, otherwise it is raw; `weight` is its share of the base score (0 by default);
/// `drift` points the drift detector at that slot, restarting on signal (the core's default)
/// unless it says `no restart`. Host metadata (`with`, `host`) is kept, never interpreted, and
/// read back with [`tw_config_slot_meta`] and [`tw_config_host_meta`]. A
/// categorical marker (`is one of [...]`) is raw with weight 0, and carries a code. The window and
/// the score smoothing come from `window <ticks>` and `score smoothed by <alpha>` when the text
/// declares them, and keep their defaults (64 ticks, 0.25) otherwise; [`tw_config_set_window`] and
/// [`tw_config_set_score_alpha`] still override them.
///
/// The config keeps the declaration, so [`tw_engine_create`] compiles the pack against it: entity
/// selectors and categorical tests resolve. A config built this way refuses
/// [`tw_config_add_marker`] and [`tw_config_add_smoothed_marker`] (its markers ARE the slots).
///
/// `err` is always left NUL-terminated when it is non-null and `err_cap > 0`: empty on success.
/// Free the result with [`tw_config_free`].
///
/// # Safety
/// `text` must be null or a valid NUL-terminated C string, and `err` either null or writable for
/// `err_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_from_domain(
    text: *const c_char,
    err: *mut c_char,
    err_cap: usize,
) -> *mut TwConfig {
    unsafe { clear_cstr(err, err_cap) };
    if text.is_null() {
        unsafe { write_cstr("texte du domaine absent", err, err_cap) };
        return std::ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(text) = (unsafe { CStr::from_ptr(text) }).to_str() else {
            unsafe { write_cstr("le domaine n'est pas de l'UTF-8 valide", err, err_cap) };
            return std::ptr::null_mut();
        };
        match parse_domain(text) {
            Ok(spec) => Box::into_raw(Box::new(TwConfig {
                inner: Config::from_domain(spec),
            })),
            Err(e) => {
                unsafe { write_cstr(&e.to_string(), err, err_cap) };
                std::ptr::null_mut()
            }
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// The index of slot `name` (`d1.state`, `kill-rate`) in a config built by
/// [`tw_config_from_domain`]: its position in the value array of [`tw_engine_ingest`]. -1 if the
/// name is unknown, if the config was built marker by marker (use the index `tw_config_add_*`
/// returned), or on a null argument.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `name` null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_index(cfg: *const TwConfig, name: *const c_char) -> i32 {
    if cfg.is_null() || name.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(name) = (unsafe { CStr::from_ptr(name) }).to_str() else {
            return -1;
        };
        unsafe { &*cfg }
            .inner
            .domain
            .as_ref()
            .and_then(|d| d.slot_index(name))
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1)
    }))
    .unwrap_or(-1)
}

/// The code of `value` in categorical slot `slot` of a config built by [`tw_config_from_domain`]:
/// its index in the slot's value set, which the host pushes as a double. -1 if the slot is unknown
/// or numeric, the value is not in its set, the config has no domain, or an argument is null.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `value` null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_value_code(
    cfg: *const TwConfig,
    slot: i32,
    value: *const c_char,
) -> i32 {
    if cfg.is_null() || value.is_null() || slot < 0 {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(value) = (unsafe { CStr::from_ptr(value) }).to_str() else {
            return -1;
        };
        unsafe { &*cfg }
            .inner
            .domain
            .as_ref()
            .and_then(|d| d.value_code(slot as usize, value))
            .and_then(|c| i32::try_from(c).ok())
            .unwrap_or(-1)
    }))
    .unwrap_or(-1)
}

// --- metadonnees de l'hote ---------------------------------------------------------------------
//
// Host metadata (`with <key> <value>, ...` on a marker, `host <key> <value>` at top level) is
// stored verbatim by the parser and never interpreted by the core. Two reading modes, so a C++
// host needs no parser of its own: the whole value as one string (a scalar, the common case, in
// one call), or a list item by item (count, then index) with no splitting at all.

/// The metadata value of `key` on slot `slot`, or at domain level when `slot` is `None`, if any.
///
/// # Safety
/// `cfg` must be null or a valid config handle; `key` null or a valid NUL-terminated C string.
unsafe fn meta_of<'a>(
    cfg: *const TwConfig,
    slot: Option<i32>,
    key: *const c_char,
) -> Option<&'a MetaValue> {
    if cfg.is_null() || key.is_null() {
        return None;
    }
    let key = unsafe { CStr::from_ptr(key) }.to_str().ok()?;
    let spec = unsafe { &*cfg }.inner.domain.as_ref()?;
    match slot {
        None => spec.host_meta(key),
        Some(s) => spec.slot_meta(usize::try_from(s).ok()?, key),
    }
}

/// Copies a metadata value (`index` `None`) or one of its items into `buf`. Returns the length of
/// the WHOLE text, excluding the NUL, even when it was truncated (like `snprintf`), or -1 when the
/// value or the item is absent. `buf` is the empty string on every path that writes nothing.
///
/// # Safety
/// As [`meta_of`], and `buf` null or writable for `cap` bytes.
unsafe fn meta_text(
    cfg: *const TwConfig,
    slot: Option<i32>,
    key: *const c_char,
    index: Option<i32>,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { clear_cstr(buf, cap) };
    catch_unwind(AssertUnwindSafe(|| {
        let Some(value) = (unsafe { meta_of(cfg, slot, key) }) else {
            return -1;
        };
        let text = match index {
            None => value.to_string(),
            Some(i) => match usize::try_from(i).ok().and_then(|i| value.items().get(i)) {
                Some(item) => item.to_string(),
                None => return -1,
            },
        };
        unsafe { write_cstr(&text, buf, cap) };
        i32::try_from(text.len()).unwrap_or(i32::MAX)
    }))
    .unwrap_or(-1)
}

/// The number of items of a metadata value (1 for a word or a number), -1 when absent.
///
/// # Safety
/// As [`meta_of`].
unsafe fn meta_count(cfg: *const TwConfig, slot: Option<i32>, key: *const c_char) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        unsafe { meta_of(cfg, slot, key) }
            .map_or(-1, |v| i32::try_from(v.items().len()).unwrap_or(i32::MAX))
    }))
    .unwrap_or(-1)
}

/// How many values [`tw_engine_ingest`] takes for this config: the PUSHED slots of its `.domain`
/// (a computed marker, `marker x = ...`, is not pushed), or every marker of a config declared
/// marker by marker. -1 for a null handle. Computed markers have the indices from this count up
/// to the last index [`tw_config_slot_name`] knows, for [`tw_engine_marker`] reads.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_count(cfg: *const TwConfig) -> i32 {
    if cfg.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        i32::try_from(unsafe { &*cfg }.inner.pushed_count()).unwrap_or(i32::MAX)
    }))
    .unwrap_or(-1)
}

/// Copies the name of marker `slot` into `buf`: a pushed slot's (`bravo.state`, `pressure`) below
/// [`tw_config_slot_count`], a computed marker's from there on. Same return and buffer contract as
/// [`tw_config_slot_meta`]: the name's length excluding the NUL even when `cap` is too small, -1
/// when `slot` is out of range or `cfg` is null, `buf` always NUL-terminated when non-null with
/// `cap > 0`. Iterating from 0 until -1 lists every marker of the config.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `buf` null or writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_name(
    cfg: *const TwConfig,
    slot: i32,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { clear_cstr(buf, cap) };
    if cfg.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let markers = &unsafe { &*cfg }.inner.markers;
        let Some(m) = usize::try_from(slot).ok().and_then(|i| markers.get(i)) else {
            return -1;
        };
        unsafe { write_cstr(&m.name, buf, cap) };
        i32::try_from(m.name.len()).unwrap_or(i32::MAX)
    }))
    .unwrap_or(-1)
}

/// Copies the host metadata value of `key` on slot `slot` (its marker's `with` clause; an entity
/// slot exposes its kind marker's) into `buf`, NUL-terminated. A word as written, a number in its
/// shortest decimal form (`0.10` reads `0.1`), a list as its items joined by `,` with no space
/// (`kills,damage_dealt`; empty for `[]`).
///
/// Returns the length of the whole value excluding the NUL, EVEN WHEN `cap` was too small (like
/// `snprintf`: a result `>= cap` means truncated, retry with `result + 1` bytes), or -1 when the
/// key is absent, the slot unknown, the config has no domain, or `cfg` or `key` is null. `buf`
/// may be null with `cap` 0 to measure. Whenever `buf` is non-null and `cap > 0` it is left
/// NUL-terminated, the empty string on -1.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string;
/// `buf` null or writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_meta(
    cfg: *const TwConfig,
    slot: i32,
    key: *const c_char,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { meta_text(cfg, Some(slot), key, None, buf, cap) }
}

/// The number of items of the metadata value of `key` on slot `slot`: a list's length (0 for
/// `[]`), 1 for a word or a number. -1 as [`tw_config_slot_meta`].
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_meta_count(
    cfg: *const TwConfig,
    slot: i32,
    key: *const c_char,
) -> i32 {
    unsafe { meta_count(cfg, Some(slot), key) }
}

/// Copies item `index` (from 0) of the metadata value of `key` on slot `slot` into `buf`: a list's
/// element, or the value itself at index 0 for a word or a number. Same return and buffer contract
/// as [`tw_config_slot_meta`]; -1 also when `index` is out of range.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string;
/// `buf` null or writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_slot_meta_item(
    cfg: *const TwConfig,
    slot: i32,
    key: *const c_char,
    index: i32,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { meta_text(cfg, Some(slot), key, Some(index), buf, cap) }
}

/// [`tw_config_slot_meta`] for the domain-level host metadata (`host <key> <value>`).
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string;
/// `buf` null or writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_host_meta(
    cfg: *const TwConfig,
    key: *const c_char,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { meta_text(cfg, None, key, None, buf, cap) }
}

/// [`tw_config_slot_meta_count`] for the domain-level host metadata.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_host_meta_count(
    cfg: *const TwConfig,
    key: *const c_char,
) -> i32 {
    unsafe { meta_count(cfg, None, key) }
}

/// [`tw_config_slot_meta_item`] for the domain-level host metadata.
///
/// # Safety
/// `cfg` must be a valid config handle or null; `key` null or a valid NUL-terminated C string;
/// `buf` null or writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_host_meta_item(
    cfg: *const TwConfig,
    key: *const c_char,
    index: i32,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { meta_text(cfg, None, key, Some(index), buf, cap) }
}

/// Frees a config. Null is accepted, like `free`.
///
/// # Safety
/// `cfg` must come from [`tw_config_new`] or [`tw_config_from_domain`] and must not be used
/// afterwards.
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
/// [`tw_engine_ingest`] expects its values in. Refused (-1) on a config built by
/// [`tw_config_from_domain`], whose markers are the domain's slots.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_add_marker(cfg: *mut TwConfig, name: *const c_char) -> i32 {
    unsafe { add_marker(cfg, name, Smoothing::Raw, 0.0) }
}

/// Declares a SMOOTHED marker: the core keeps an `Ema` with `alpha` and the rules see the smoothed
/// value. `weight` is its share of the base score (0.0 for a marker that only feeds rules).
/// Returns its index, or -1 on failure, which includes `alpha` outside `(0, 1]` and a `weight`
/// that is negative or not finite: either would poison every score from the first tick on, and a config built by
/// [`tw_config_from_domain`].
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
    if !valid_alpha(alpha) || !weight.is_finite() || weight < 0.0 {
        return -1;
    }
    unsafe { add_marker(cfg, name, Smoothing::Ema { alpha }, weight) }
}

/// A smoothing factor the `Ema` can use: `(0, 1]`. 0 would freeze the average on its seed, above 1
/// it overshoots and oscillates, and NaN (which fails both comparisons) contaminates everything.
fn valid_alpha(alpha: f64) -> bool {
    alpha > 0.0 && alpha <= 1.0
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
        if cfg.inner.domain.is_some() {
            return -1; // les marqueurs d'un domaine sont ses emplacements, rien a ajouter
        }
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
/// Returns false if the index is unknown, `delta` is not a finite number `>= 0` (the per-step
/// slack; 0 is the textbook detector with no slack), or `lambda` is not a finite number `> 0` (a
/// threshold of 0 or below would fire on every tick). Also false for a categorical slot of a
/// config built by [`tw_config_from_domain`]: a code is not a magnitude. On such a config this
/// call REPLACES the drift the text declared, if any. This is the single `drift_rising` channel
/// the DSL sees.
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
    if !(delta.is_finite() && delta >= 0.0 && lambda.is_finite() && lambda > 0.0) {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let cfg = unsafe { &mut *cfg };
        let idx = index as usize;
        if idx >= cfg.inner.markers.len() || cfg.inner.value_count(idx).is_some() {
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
/// rule asks for, or those rules can never match. It replaces a window the `.domain` declared as a
/// duration (`window 96 seconds`): the last setting wins, as for every setter.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_set_window(cfg: *mut TwConfig, ticks: u32) {
    if cfg.is_null() || ticks == 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let inner = &mut unsafe { &mut *cfg }.inner;
        inner.window_cap = ticks as usize;
        inner.window_span = None;
    }));
}

/// Sets the smoothing of the fused score itself (how fast the verdict may move). Default 0.25.
/// Returns false, and keeps the previous value, if `alpha` is outside `(0, 1]` or the handle is
/// null. It replaces a half-life the `.domain` declared (`score smoothed with half-life ...`).
///
/// The return value was added after the first release (the function returned nothing). That is
/// binary compatible: a host built against the old header simply ignores it.
///
/// # Safety
/// `cfg` must be a valid config handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_config_set_score_alpha(cfg: *mut TwConfig, alpha: f64) -> bool {
    if cfg.is_null() || !valid_alpha(alpha) {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let inner = &mut unsafe { &mut *cfg }.inner;
        inner.score_alpha = alpha;
        inner.score_half_life = None;
        true
    }))
    .unwrap_or(false)
}

// --- moteur ------------------------------------------------------------------------------------

/// Compiles `rules_src` against `cfg` and returns a running engine.
///
/// Returns null if the pack does not compile - typically because it names a marker the config never
/// declared, which is exactly the failure worth catching at startup rather than wondering later why
/// a rule never fires. When that happens the reason is written into `err` (a caller-supplied buffer;
/// pass null to ignore it). `err` is always left NUL-terminated when it is non-null and `err_cap >
/// 0`: empty on success, and on a failure that has nothing to say.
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
    unsafe { clear_cstr(err, err_cap) };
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
        let pushed_count = config.pushed_count();
        let value_counts = (0..pushed_count).map(|i| config.value_count(i)).collect();
        match MarkerDomain::new(config, src) {
            Ok(domain) => {
                // -1 for an axis that is not time (`timebase units`): no second to convert to.
                let units_per_second = domain.timebase().units_per_second().map_or(-1.0, f64::from);
                Box::into_raw(Box::new(TwEngine {
                    engine: Engine::new(domain),
                    pushed_count,
                    value_counts,
                    units_per_second,
                    poisoned: false,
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
/// Returns false if the call was malformed: null or poisoned handle, null values (allowed only
/// when `count` is 0 and the config declared no marker), unreadable subject, a value that is NaN or
/// infinite, or `count` that is not exactly the number of markers the config declared. That last
/// one is a REFUSAL, not a tolerance: padding a short array with zeros would pin a marker at 0 for
/// the whole session, and a marker pinned at 0 is a rule that never fires, reported by nothing. The
/// pack compiler already refuses a name it does not know; this is the same failure at the other
/// end of the same contract. A non-finite value is refused for the same reason: one NaN absorbed
/// into an `Ema` stays there for the rest of the session. So is, for a config built from a
/// `.domain`, a categorical slot whose value is not an integral code of its value set
/// ([`tw_config_value_code`]): such a code matches no value, and the slot would silently read as
/// "none of them". A refused call changes nothing.
///
/// `ts` matters: the temporal operators' bounds are expressed on this axis, so a host that always
/// passes 0 will find that `precedes within N seconds` never matches. It is refused (false,
/// nothing changes) when it is older than the subject's previous stamp, since the engine requires
/// non-decreasing timestamps per subject and an out-of-order tick would corrupt the window, or
/// when it lies outside `[-2^62, 2^62]`, beyond which a time delta can overflow.
///
/// # Safety
/// `handle` must be valid, `subject` a valid C string, `values` readable for `count` doubles (or
/// null when `count` is 0), and `out` either null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_ingest(
    handle: *mut TwEngine,
    subject: *const c_char,
    ts: i64,
    values: *const f64,
    count: usize,
    out: *mut TwVerdict,
) -> bool {
    if !unsafe { usable(handle) } || subject.is_null() || (values.is_null() && count != 0) {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return false;
        };
        if count != unsafe { &*handle }.pushed_count {
            return false;
        }
        // `from_raw_parts` wants a non-null pointer even for an empty slice.
        let raw: &[f64] = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(values, count) }
        };
        if !admissible(raw, &unsafe { &*handle }.value_counts) {
            return false;
        }
        // The axis is bounded and ordered: a stamp beyond +-2^62 would wrap the next time delta,
        // and one older than the subject's last would land in the window out of order, where the
        // trim and every temporal operator assume sorted stamps. Both are refused, not repaired.
        if !(-TS_BOUND..=TS_BOUND).contains(&ts)
            || unsafe { &*handle }
                .engine
                .state(subject)
                .and_then(State::last_ts)
                .is_some_and(|prev| ts < prev)
        {
            return false;
        }
        let raw = raw.to_vec();
        let handle = unsafe { &mut *handle };
        let verdict = handle.engine.ingest(Sample {
            subject: subject.to_string(),
            ts,
            raw,
        });
        #[cfg(test)]
        if tests::PANIC_AFTER_INGEST.with(|p| p.replace(false)) {
            panic!("panique simulee au milieu de l'ingest");
        }
        if let (Some(v), false) = (verdict, out.is_null()) {
            unsafe { *out = to_abi(&v) };
        }
        true
    }))
    .unwrap_or_else(|_| {
        unsafe { (*handle).poisoned = true };
        false
    })
}

/// The largest timestamp magnitude `tw_engine_ingest` accepts. With every stamp within it, the
/// difference of two stamps exceeds `i64::MAX` in exactly one case (`2^62 - (-2^62)`), by one, and
/// every consumer subtracts with saturation (the window trim, `WindowSum`, the evaluator), so a
/// delta can saturate but never wrap. Without the bound a host stamping in nanoseconds since an
/// arbitrary epoch could wrap a delta into the past.
const TS_BOUND: i64 = 1 << 62;

/// Whether one tick's values can be ingested: every value finite, and every categorical slot (a
/// `Some(n)` in `value_counts`) holding an integral code in `0..n`.
fn admissible(raw: &[f64], value_counts: &[Option<usize>]) -> bool {
    raw.iter().zip(value_counts).all(|(&x, n)| {
        x.is_finite() && n.is_none_or(|n| x >= 0.0 && x.fract() == 0.0 && x < n as f64)
    })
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
        fired: v.fired as u32,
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
    if !unsafe { usable(handle) } || subject.is_null() || out.is_null() {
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
    if !unsafe { usable(handle) } || subject.is_null() {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return false;
        };
        unsafe { &mut *handle }.engine.forget(subject)
    }))
    .unwrap_or_else(|_| {
        unsafe { (*handle).poisoned = true };
        false
    })
}

/// How many `ts` units make one second, as the pack's `timebase` directive declares (1 for the
/// default seconds, 1000 for milliseconds). 0 if the handle is null or poisoned.
///
/// Check this against your own clock at startup. The pack writes its bounds in seconds and the host
/// stamps whatever it stamps; nothing else in this surface can notice when the two stop agreeing,
/// and the symptom is every temporal rule quietly meaning something other than what it says.
///
/// # Safety
/// `handle` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_units_per_second(handle: *const TwEngine) -> f64 {
    if !unsafe { usable(handle) } {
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
    if !unsafe { usable(handle) } || subject.is_null() || flag.is_null() {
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
    if !unsafe { usable(handle) } || subject.is_null() || name.is_null() || out.is_null() {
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

/// Runs `read` on `subject`'s last verdict. -1 for a null or poisoned handle, a null or non-UTF-8
/// subject, an unknown subject or a caught panic.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string or null.
unsafe fn read_last(
    handle: *const TwEngine,
    subject: *const c_char,
    read: impl FnOnce(&Verdict) -> i32,
) -> i32 {
    if !unsafe { usable(handle) } || subject.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(subject) = (unsafe { CStr::from_ptr(subject) }).to_str() else {
            return -1;
        };
        unsafe { &*handle }
            .engine
            .state(subject)
            .map_or(-1, |s| read(&s.last))
    }))
    .unwrap_or(-1)
}

/// The item `index` of `items`, or `None` for a negative or out-of-range index.
fn nth<T>(items: &[T], index: i32) -> Option<&T> {
    usize::try_from(index).ok().and_then(|i| items.get(i))
}

/// How many decision flags `subject`'s last tick raised, repeats included, in the order the rules
/// fired: the items [`tw_engine_flag_item`] reads. 0 when none was raised, -1 for an unknown
/// subject or a null or poisoned handle.
///
/// The listing sibling of [`tw_engine_has_flag`], for a host that logs or forwards every flag
/// without knowing their names in advance.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_flag_count(
    handle: *const TwEngine,
    subject: *const c_char,
) -> i32 {
    unsafe {
        read_last(handle, subject, |v| {
            i32::try_from(v.flags.len()).unwrap_or(i32::MAX)
        })
    }
}

/// Copies the name of flag `index` of `subject`'s last tick into `buf`. Same return and buffer
/// contract as [`tw_config_slot_meta`]: the name's length excluding the NUL even when `cap` is too
/// small, -1 for an index outside [`tw_engine_flag_count`] or an unknown subject, and a non-null
/// `buf` with `cap` > 0 always left NUL-terminated (the empty string on -1).
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string; `buf` writable for `cap` bytes or
/// null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_flag_item(
    handle: *const TwEngine,
    subject: *const c_char,
    index: i32,
    buf: *mut c_char,
    cap: usize,
) -> i32 {
    unsafe { clear_cstr(buf, cap) };
    unsafe {
        read_last(handle, subject, |v| match nth(&v.flags, index) {
            Some(flag) => {
                write_cstr(flag, buf, cap);
                i32::try_from(flag.len()).unwrap_or(i32::MAX)
            }
            None => -1,
        })
    }
}

/// How many directives `subject`'s last tick published (`then set NAME to N`), in the order the
/// rules fired, one per fired `set` even when two set the same name: the items
/// [`tw_engine_directive_item`] reads. 0 when none was published, -1 for an unknown subject or a
/// null or poisoned handle.
///
/// [`tw_engine_directive`] keeps the last writer of a name; this listing lets a host fold the
/// values its own way (a product, a sum, a maximum).
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_directive_count(
    handle: *const TwEngine,
    subject: *const c_char,
) -> i32 {
    unsafe {
        read_last(handle, subject, |v| {
            i32::try_from(v.directives.len()).unwrap_or(i32::MAX)
        })
    }
}

/// Copies the name of directive `index` of `subject`'s last tick into `buf`, and writes its value
/// to `value` when `value` is not null. Same return and buffer contract as
/// [`tw_engine_flag_item`]; on -1, `value` is left untouched.
///
/// # Safety
/// `handle` must be valid or null; `subject` a valid C string; `buf` writable for `cap` bytes or
/// null; `value` writable or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tw_engine_directive_item(
    handle: *const TwEngine,
    subject: *const c_char,
    index: i32,
    buf: *mut c_char,
    cap: usize,
    value: *mut f64,
) -> i32 {
    unsafe { clear_cstr(buf, cap) };
    unsafe {
        read_last(handle, subject, |v| match nth(&v.directives, index) {
            Some((name, number)) => {
                write_cstr(name, buf, cap);
                if !value.is_null() {
                    *value = *number;
                }
                i32::try_from(name.len()).unwrap_or(i32::MAX)
            }
            None => -1,
        })
    }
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
    if !unsafe { usable(handle) } || subject.is_null() || index < 0 {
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
/// Whenever `buf` is non-null and `cap > 0` it is left NUL-terminated, on EVERY path: an unknown
/// subject, a null or poisoned handle and an absorbed panic all leave the empty string, so a host
/// that prints `buf` without checking the return never reads uninitialised memory.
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
    unsafe { clear_cstr(buf, cap) };
    if !unsafe { usable(handle) } || subject.is_null() {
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
/// same way rather than inventing thresholds. Wrapped like every other entry point, although the
/// banding cannot panic today (a NaN is level 0): the rule is "no panic crosses", not "no panic
/// crosses from the functions we think can panic".
#[unsafe(no_mangle)]
pub extern "C" fn tw_level_of(score: f64) -> u8 {
    catch_unwind(|| tw_core::level_of(score)).unwrap_or(0)
}

/// Version of this ABI, as a static C string (never freed). Log it at host startup so it is obvious
/// which binary is actually loaded. The only entry point without a `catch_unwind`: it returns the
/// address of a string baked into the binary and runs no code that can panic.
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
            score_half_life: None,
            window_span: None,
            domain: None,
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

/// Makes a caller's buffer the empty string, so that no exit path of the call leaves it
/// uninitialised. A no-op for a null buffer or a zero capacity, exactly like [`write_cstr`].
unsafe fn clear_cstr(buf: *mut c_char, cap: usize) {
    if !buf.is_null() && cap > 0 {
        unsafe { *buf = 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tw_lang::AxisLength;

    thread_local! {
        /// Makes the next `tw_engine_ingest` on this thread panic AFTER the core has updated the
        /// subject's state, the torn case poisoning exists for. No real input reaches a panic, so
        /// the test has to plant one.
        pub(super) static PANIC_AFTER_INGEST: Cell<bool> = const { Cell::new(false) };
    }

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

            // An axis that is not time has no second to convert to: -1, apart from the 0 of a
            // null handle.
            let units =
                c"timebase units\nrule r:\n  when a high\n  then add 1 points\n  because \"x\"\n";
            let engine = tw_engine_create(cfg, units.as_ptr(), std::ptr::null_mut(), 0);
            assert_eq!(tw_engine_units_per_second(engine), -1.0);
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

    /// A two-marker engine (smoothed `rate`, raw `spike`) for the boundary tests below.
    unsafe fn two_marker_engine(rules: &CStr) -> *mut TwEngine {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_smoothed_marker(cfg, c"rate".as_ptr(), 0.3, 1.0);
            tw_config_add_marker(cfg, c"spike".as_ptr());
            let engine = tw_engine_create(cfg, rules.as_ptr(), std::ptr::null_mut(), 0);
            tw_config_free(cfg);
            assert!(!engine.is_null(), "le pack de test doit compiler");
            engine
        }
    }

    const HOT: &CStr = c"rule hot:\n  when rate high\n  then add 10 points\n  because \"x\"\n";

    /// A NaN or an infinity is REFUSED, and the refusal changes nothing: absorbed into an `Ema`, a
    /// single NaN would stay there for the rest of the session.
    #[test]
    fn a_non_finite_value_is_refused() {
        unsafe {
            let engine = two_marker_engine(HOT);
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                let values = [bad, 0.0];
                assert!(
                    !tw_engine_ingest(
                        engine,
                        c"s".as_ptr(),
                        0,
                        values.as_ptr(),
                        2,
                        std::ptr::null_mut()
                    ),
                    "{bad} doit etre refuse"
                );
            }
            let mut verdict = TwVerdict::default();
            assert!(
                !tw_engine_verdict(engine, c"s".as_ptr(), &mut verdict),
                "un ingest refuse ne cree pas le sujet"
            );
            tw_engine_destroy(engine);
        }
    }

    /// A stamp older than the subject's last, or beyond the bound, is refused and changes nothing:
    /// the window assumes sorted stamps, and a delta between two extreme stamps would overflow.
    /// Another subject is not affected, and an equal stamp is accepted.
    #[test]
    fn an_out_of_order_or_extreme_timestamp_is_refused() {
        unsafe {
            let engine = two_marker_engine(HOT);
            let values = [0.0, 0.0];
            let push = |subject: &CStr, ts: i64| {
                tw_engine_ingest(
                    engine,
                    subject.as_ptr(),
                    ts,
                    values.as_ptr(),
                    2,
                    std::ptr::null_mut(),
                )
            };
            assert!(push(c"s", 10));
            assert!(!push(c"s", 9), "un pas en arriere est refuse");
            assert!(push(c"s", 10), "le meme instant est accepte");
            assert!(push(c"t", 0), "un autre sujet a son propre axe");
            assert!(!push(c"u", i64::MIN), "hors borne");
            assert!(!push(c"u", i64::MAX), "hors borne");
            assert!(push(c"u", TS_BOUND), "la borne est incluse");
            let mut verdict = TwVerdict::default();
            assert!(tw_engine_verdict(engine, c"s".as_ptr(), &mut verdict));
            tw_engine_destroy(engine);
        }
    }

    /// A config with no marker has nothing to push: `values` may then be null, and only then.
    #[test]
    fn a_markerless_config_accepts_null_values() {
        unsafe {
            let cfg = tw_config_new();
            let rules = c"rule r:\n  when drift rising\n  then flag on x\n  because \"y\"\n";
            let engine = tw_engine_create(cfg, rules.as_ptr(), std::ptr::null_mut(), 0);
            tw_config_free(cfg);
            assert!(!engine.is_null(), "un pack sans marqueur compile");
            assert!(tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null_mut()
            ));
            tw_engine_destroy(engine);

            let engine = two_marker_engine(HOT);
            assert!(
                !tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    0,
                    std::ptr::null(),
                    2,
                    std::ptr::null_mut()
                ),
                "des valeurs nulles avec un compte non nul restent refusees"
            );
            tw_engine_destroy(engine);
        }
    }

    /// Parameters that would poison every score (NaN, a frozen or overshooting alpha, a drift
    /// threshold that fires on every tick) are refused at declaration, where the host can see it.
    #[test]
    fn invalid_parameters_are_refused() {
        unsafe {
            let cfg = tw_config_new();
            for alpha in [f64::NAN, 0.0, -0.1, 1.5, f64::INFINITY] {
                assert_eq!(
                    tw_config_add_smoothed_marker(cfg, c"a".as_ptr(), alpha, 1.0),
                    -1,
                    "alpha {alpha} doit etre refuse"
                );
            }
            for weight in [f64::NAN, f64::INFINITY, -1.0] {
                assert_eq!(
                    tw_config_add_smoothed_marker(cfg, c"a".as_ptr(), 0.5, weight),
                    -1,
                    "weight {weight} doit etre refuse"
                );
            }
            assert_eq!(
                tw_config_add_smoothed_marker(cfg, c"a".as_ptr(), 1.0, 1.0),
                0,
                "alpha 1 est valide, et les refus n'ont consomme aucun indice"
            );

            for (delta, lambda) in [
                (f64::NAN, 0.1),
                (-0.01, 0.1),
                (f64::INFINITY, 0.1),
                (0.01, 0.0),
                (0.01, -1.0),
                (0.01, f64::NAN),
                (0.01, f64::INFINITY),
            ] {
                assert!(
                    !tw_config_track_drift(cfg, 0, delta, lambda, true),
                    "delta {delta}, lambda {lambda} doit etre refuse"
                );
            }
            assert!(
                tw_config_track_drift(cfg, 0, 0.0, 0.1, true),
                "delta 0 est le detecteur sans tolerance, il est valide"
            );

            for alpha in [f64::NAN, 0.0, -1.0, 2.0] {
                assert!(
                    !tw_config_set_score_alpha(cfg, alpha),
                    "score_alpha {alpha} doit etre refuse"
                );
            }
            assert_eq!((*cfg).inner.score_alpha, 0.25, "le refus garde la valeur");
            assert!(tw_config_set_score_alpha(cfg, 0.5));
            assert_eq!((*cfg).inner.score_alpha, 0.5);
            assert!(!tw_config_set_score_alpha(std::ptr::null_mut(), 0.5));
            tw_config_free(cfg);
        }
    }

    /// The out-buffers are NUL-terminated on EVERY path, including the ones that have nothing to
    /// say: a C host printing them without checking the return must not read garbage.
    #[test]
    fn out_buffers_are_always_terminated() {
        unsafe {
            let engine = two_marker_engine(HOT);
            let mut buf = [0x7f as c_char; 32];
            let cap = buf.len();

            assert_eq!(
                tw_engine_why(engine, c"jamais-vu".as_ptr(), buf.as_mut_ptr(), cap),
                0
            );
            assert_eq!(buf[0], 0, "sujet inconnu: chaine vide");

            buf[0] = 0x7f;
            tw_engine_why(std::ptr::null(), c"s".as_ptr(), buf.as_mut_ptr(), cap);
            assert_eq!(buf[0], 0, "handle nul: chaine vide");

            buf[0] = 0x7f;
            tw_engine_why(engine, std::ptr::null(), buf.as_mut_ptr(), cap);
            assert_eq!(buf[0], 0, "sujet nul: chaine vide");

            // Success of tw_engine_create leaves `err` empty too, not whatever the host had there.
            let cfg = tw_config_new();
            tw_config_add_marker(cfg, c"rate".as_ptr());
            let mut err = [0x7f as c_char; 32];
            let ok = tw_engine_create(cfg, HOT.as_ptr(), err.as_mut_ptr(), err.len());
            assert!(!ok.is_null());
            assert_eq!(err[0], 0, "succes: erreur vide");
            tw_engine_destroy(ok);
            tw_config_free(cfg);
            tw_engine_destroy(engine);
        }
    }

    /// Truncation keeps room for the NUL and says how much it wrote.
    #[test]
    fn why_truncates_to_capacity() {
        unsafe {
            let engine = two_marker_engine(HOT);
            let values = [1.0, 0.0];
            tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                0,
                values.as_ptr(),
                2,
                std::ptr::null_mut(),
            );
            let mut full = [0 as c_char; 256];
            let whole = tw_engine_why(engine, c"s".as_ptr(), full.as_mut_ptr(), full.len());
            assert!(whole > 8, "la provenance depasse la petite capacite");

            let mut tiny = [0x7f as c_char; 8];
            let n = tw_engine_why(engine, c"s".as_ptr(), tiny.as_mut_ptr(), tiny.len());
            assert_eq!(n, tiny.len() - 1);
            assert_eq!(tiny[tiny.len() - 1], 0, "le nul est a sa place");
            assert_eq!(CStr::from_ptr(tiny.as_ptr()).to_bytes().len(), n);
            tw_engine_destroy(engine);
        }
    }

    /// `fired` is the number of rules that fired, not a count of separators in the rendering meant
    /// for humans: a witness containing "; " must not inflate it.
    #[test]
    fn fired_counts_rules_not_separators() {
        let v = Verdict {
            fired: 1,
            why: "r[a; b @ 3s]".into(),
            ..Verdict::default()
        };
        assert_eq!(to_abi(&v).fired, 1);

        unsafe {
            let engine = two_marker_engine(
                c"rule hot:\n  when rate high\n  then add 10 points\n  because \"x\"\n\nrule burst:\n  when spike high\n  then flag on alarm\n  because \"y\"\n",
            );
            let values = [1.0, 1.0];
            let mut verdict = TwVerdict::default();
            tw_engine_ingest(engine, c"s".as_ptr(), 0, values.as_ptr(), 2, &mut verdict);
            assert_eq!(verdict.fired, 2, "les deux regles ont tire");
            tw_engine_destroy(engine);
        }
    }

    /// A panic caught mid-ingest may leave the subject's state torn. The engine is then poisoned:
    /// every later call answers as on a null handle, and destroy still frees it.
    #[test]
    fn a_caught_panic_poisons_the_engine() {
        unsafe {
            let engine = two_marker_engine(HOT);
            let values = [1.0, 0.0];
            assert!(tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                0,
                values.as_ptr(),
                2,
                std::ptr::null_mut()
            ));

            PANIC_AFTER_INGEST.with(|p| p.set(true));
            assert!(
                !tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    1,
                    values.as_ptr(),
                    2,
                    std::ptr::null_mut()
                ),
                "la panique est absorbee"
            );

            assert!(
                !tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    2,
                    values.as_ptr(),
                    2,
                    std::ptr::null_mut()
                ),
                "un moteur empoisonne refuse l'ingest"
            );
            let mut verdict = TwVerdict::default();
            assert!(!tw_engine_verdict(engine, c"s".as_ptr(), &mut verdict));
            assert_eq!(tw_engine_marker(engine, c"s".as_ptr(), 0), 0.0);
            assert!(!tw_engine_has_flag(
                engine,
                c"s".as_ptr(),
                c"alarm".as_ptr()
            ));
            let mut out = -1.0;
            assert!(!tw_engine_directive(
                engine,
                c"s".as_ptr(),
                c"x".as_ptr(),
                &mut out
            ));
            assert_eq!(tw_engine_flag_count(engine, c"s".as_ptr()), -1);
            assert_eq!(tw_engine_directive_count(engine, c"s".as_ptr()), -1);
            let mut buf = [0x7f as c_char; 16];
            assert_eq!(
                tw_engine_why(engine, c"s".as_ptr(), buf.as_mut_ptr(), buf.len()),
                0
            );
            assert_eq!(buf[0], 0);
            assert_eq!(tw_engine_units_per_second(engine), 0.0);
            assert!(!tw_engine_forget(engine, c"s".as_ptr()));
            tw_engine_destroy(engine);
        }
    }

    // --- configuration depuis un .domain ---------------------------------------------------------

    /// The listings give every flag and every directive of the last tick, in firing order, a
    /// repeated name once per rule that set it; the boundaries answer -1 and leave the outputs
    /// alone.
    #[test]
    fn flags_and_directives_are_listed_in_firing_order() {
        unsafe {
            let engine = two_marker_engine(
                c"rule hot:\n  when rate high\n  then set pace to 0.8\n  because \"a\"\n\n\
                  rule burst:\n  when spike high\n  then flag on alarm\n  because \"b\"\n\n\
                  rule both:\n  when spike high\n  then set pace to 1.5\n  because \"c\"\n",
            );
            let s = c"s".as_ptr();
            assert_eq!(tw_engine_flag_count(engine, s), -1, "sujet inconnu");
            assert_eq!(tw_engine_directive_count(engine, s), -1, "sujet inconnu");

            let values = [1.0, 1.0];
            for ts in 0..20 {
                tw_engine_ingest(engine, s, ts, values.as_ptr(), 2, std::ptr::null_mut());
            }
            assert_eq!(tw_engine_flag_count(engine, s), 1);
            let mut buf = [0x7f as c_char; 16];
            assert_eq!(
                tw_engine_flag_item(engine, s, 0, buf.as_mut_ptr(), buf.len()),
                5
            );
            assert_eq!(CStr::from_ptr(buf.as_ptr()), c"alarm");

            assert_eq!(tw_engine_directive_count(engine, s), 2);
            let mut product = 1.0;
            for i in 0..2 {
                let mut value = 0.0;
                assert_eq!(
                    tw_engine_directive_item(engine, s, i, buf.as_mut_ptr(), buf.len(), &mut value),
                    4
                );
                assert_eq!(CStr::from_ptr(buf.as_ptr()), c"pace");
                product *= value;
            }
            assert_eq!(
                product,
                0.8 * 1.5,
                "les deux valeurs, pas seulement la derniere"
            );
            let mut last = 0.0;
            assert!(tw_engine_directive(engine, s, c"pace".as_ptr(), &mut last));
            assert_eq!(last, 1.5, "la lecture par nom garde le dernier ecrivain");

            // Trop court: la longueur entiere, une chaine tronquee et terminee.
            let mut small = [0x7f as c_char; 3];
            assert_eq!(
                tw_engine_flag_item(engine, s, 0, small.as_mut_ptr(), small.len()),
                5
            );
            assert_eq!(CStr::from_ptr(small.as_ptr()), c"al");
            let mut untouched = -1.0;
            for bad in [-1, 2] {
                assert_eq!(
                    tw_engine_directive_item(
                        engine,
                        s,
                        bad,
                        buf.as_mut_ptr(),
                        buf.len(),
                        &mut untouched
                    ),
                    -1
                );
                assert_eq!(buf[0], 0, "la chaine vide sur -1");
            }
            assert_eq!(untouched, -1.0, "la valeur reste intacte sur -1");
            assert_eq!(
                tw_engine_flag_item(engine, s, 1, buf.as_mut_ptr(), buf.len()),
                -1
            );
            assert_eq!(
                tw_engine_directive_item(
                    engine,
                    s,
                    0,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut()
                ),
                4,
                "la longueur sans tampon ni valeur"
            );
            assert_eq!(tw_engine_flag_count(std::ptr::null(), s), -1);
            assert_eq!(tw_engine_directive_count(engine, std::ptr::null()), -1);

            // Un tick calme vide les listes du sujet, sans le faire oublier.
            let calm = [0.0, 0.0];
            for ts in 20..60 {
                tw_engine_ingest(engine, s, ts, calm.as_ptr(), 2, std::ptr::null_mut());
            }
            assert_eq!(tw_engine_flag_count(engine, s), 0);
            assert_eq!(tw_engine_directive_count(engine, s), 0);
            tw_engine_destroy(engine);
        }
    }

    // --- configuration depuis un .domain ---------------------------------------------------------

    /// Three drones (a categorical state, a smoothed hull), one of them the leader, and a
    /// subject-level pressure watched by the drift detector. Slots: 0 alpha.state, 1 alpha.hull,
    /// 2 bravo.state, 3 bravo.hull, 4 charlie.state, 5 charlie.hull, 6 pressure.
    const SQUAD: &CStr = c"kind drone:
  marker state is one of [patrolling, engaged, destroyed]
  marker hull smoothed by 0.5 weight 0.25

entity alpha is drone with role command
entity bravo is drone
entity charlie is drone

marker pressure smoothed by 0.3 weight 0.25, drift 0.01 0.15
";

    const SQUAD_RULES: &CStr = c"rule contact:
  when drone(any) state is engaged
  then add 10 points
  because \"un drone est engage\"

rule leader_down:
  when becomes drone(role command) state is destroyed
  then flag on regroup
  because \"le chef est tombe\"

rule wing_lost:
  when becomes drone(any) state is destroyed
  then flag on wing_lost
  because \"un drone est perdu\"
";

    unsafe fn squad_config() -> *mut TwConfig {
        unsafe {
            let mut err = [0x7f as c_char; 256];
            let cfg = tw_config_from_domain(SQUAD.as_ptr(), err.as_mut_ptr(), err.len());
            assert!(!cfg.is_null(), "le domaine doit se lire");
            assert_eq!(err[0], 0, "succes: erreur vide");
            cfg
        }
    }

    unsafe fn why_of(engine: *const TwEngine, subject: &CStr) -> String {
        unsafe {
            let mut buf = [0 as c_char; 512];
            tw_engine_why(engine, subject.as_ptr(), buf.as_mut_ptr(), buf.len());
            CStr::from_ptr(buf.as_ptr()).to_str().unwrap().to_string()
        }
    }

    /// The domain's slots become the markers, in slot order, maintained as the text says.
    #[test]
    fn a_domain_config_mirrors_the_slots() {
        unsafe {
            let cfg = squad_config();
            let inner = &(*cfg).inner;
            let names: Vec<&str> = inner.markers.iter().map(|m| m.name.as_str()).collect();
            assert_eq!(
                names,
                [
                    "alpha.state",
                    "alpha.hull",
                    "bravo.state",
                    "bravo.hull",
                    "charlie.state",
                    "charlie.hull",
                    "pressure"
                ]
            );
            assert_eq!(
                inner.markers[0].smoothing,
                Smoothing::Raw,
                "categoriel: brut"
            );
            assert_eq!(inner.markers[0].weight, 0.0, "categoriel: poids nul");
            assert_eq!(inner.markers[1].smoothing, Smoothing::Ema { alpha: 0.5 });
            assert_eq!(inner.markers[1].weight, 0.25);
            assert_eq!(inner.markers[6].smoothing, Smoothing::Ema { alpha: 0.3 });
            let drift = inner.drift.expect("la derive est declaree");
            assert_eq!(drift.marker, 6);
            assert_eq!((drift.delta, drift.lambda), (0.01, 0.15));
            assert!(drift.restart_on_signal, "la politique par defaut du coeur");

            // Un marqueur numerique sans `smoothed by` est brut, avec son poids.
            let raw = tw_config_from_domain(
                c"marker hits weight 0.5\n".as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            let hits = &(*raw).inner;
            assert_eq!(hits.markers[0].smoothing, Smoothing::Raw);
            assert_eq!(hits.markers[0].weight, 0.5);
            assert!(hits.drift.is_none());
            tw_config_free(raw);
            tw_config_free(cfg);
        }
    }

    /// Names and codes resolve once, at load; anything unknown is -1.
    #[test]
    fn slots_and_codes_resolve_by_name() {
        unsafe {
            let cfg = squad_config();
            assert_eq!(tw_config_slot_index(cfg, c"alpha.state".as_ptr()), 0);
            assert_eq!(tw_config_slot_index(cfg, c"charlie.hull".as_ptr()), 5);
            assert_eq!(tw_config_slot_index(cfg, c"pressure".as_ptr()), 6);
            assert_eq!(tw_config_slot_index(cfg, c"delta.state".as_ptr()), -1);
            assert_eq!(
                tw_config_slot_index(cfg, c"state".as_ptr()),
                -1,
                "un marqueur de type seul n'est pas un emplacement"
            );
            assert_eq!(tw_config_value_code(cfg, 2, c"patrolling".as_ptr()), 0);
            assert_eq!(tw_config_value_code(cfg, 2, c"destroyed".as_ptr()), 2);
            assert_eq!(tw_config_value_code(cfg, 2, c"fleeing".as_ptr()), -1);
            assert_eq!(
                tw_config_value_code(cfg, 3, c"engaged".as_ptr()),
                -1,
                "emplacement numerique"
            );
            assert_eq!(tw_config_value_code(cfg, 7, c"engaged".as_ptr()), -1);
            assert_eq!(tw_config_value_code(cfg, -1, c"engaged".as_ptr()), -1);

            // NULL partout: -1, jamais de crash.
            assert_eq!(
                tw_config_slot_index(std::ptr::null(), c"pressure".as_ptr()),
                -1
            );
            assert_eq!(tw_config_slot_index(cfg, std::ptr::null()), -1);
            assert_eq!(
                tw_config_value_code(std::ptr::null(), 0, c"engaged".as_ptr()),
                -1
            );
            assert_eq!(tw_config_value_code(cfg, 0, std::ptr::null()), -1);
            tw_config_free(cfg);

            // Un config construit a la main n'a pas de domaine.
            let hand = tw_config_new();
            tw_config_add_marker(hand, c"rate".as_ptr());
            assert_eq!(tw_config_slot_index(hand, c"rate".as_ptr()), -1);
            assert_eq!(tw_config_value_code(hand, 0, c"x".as_ptr()), -1);
            tw_config_free(hand);
        }
    }

    /// A bad text gives NULL and a message with its line; the buffer is terminated on every path.
    #[test]
    fn a_bad_domain_reports_why() {
        unsafe {
            let mut err = [0x7f as c_char; 256];
            let cfg = tw_config_from_domain(
                c"kind drone:\n  marker state is one of [a, b]\n\nentity d1 is tank\n".as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(cfg.is_null());
            let message = CStr::from_ptr(err.as_ptr()).to_str().unwrap();
            assert!(
                message.contains("tank") && message.contains("line 4"),
                "l'erreur nomme le type et la ligne: {message}"
            );

            err[0] = 0x7f;
            assert!(tw_config_from_domain(std::ptr::null(), err.as_mut_ptr(), err.len()).is_null());
            assert_ne!(err[0], 0x7f, "texte NULL: message ecrit");
            assert!(!CStr::from_ptr(err.as_ptr()).to_bytes().is_empty());

            let mut tiny = [0x7f as c_char; 6];
            assert!(
                tw_config_from_domain(c"kind".as_ptr(), tiny.as_mut_ptr(), tiny.len()).is_null()
            );
            assert_eq!(tiny[5], 0, "tronque et termine");
            assert!(tw_config_from_domain(c"kind".as_ptr(), std::ptr::null_mut(), 0).is_null());
            assert!(tw_config_from_domain(c"kind".as_ptr(), err.as_mut_ptr(), 0).is_null());

            let bad_utf8 = [0xffu8, 0];
            assert!(
                tw_config_from_domain(bad_utf8.as_ptr() as *const c_char, err.as_mut_ptr(), 32)
                    .is_null()
            );
            assert!(
                CStr::from_ptr(err.as_ptr())
                    .to_str()
                    .unwrap()
                    .contains("UTF-8")
            );
        }
    }

    /// `window` and `score smoothed by` in the text configure the engine with no setter call; the
    /// setters still override them, and a bad setting is a domain error with its line.
    #[test]
    fn a_domain_sets_its_window_and_score_smoothing() {
        unsafe {
            let mut err = [0 as c_char; 256];
            let cfg = tw_config_from_domain(
                c"marker load weight 1\nwindow 12\nscore smoothed by 0.6\n".as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(!cfg.is_null());
            assert_eq!(
                ((*cfg).inner.window_cap, (*cfg).inner.score_alpha),
                (12, 0.6)
            );
            tw_config_set_window(cfg, 40);
            assert!(tw_config_set_score_alpha(cfg, 0.3));
            assert_eq!(
                ((*cfg).inner.window_cap, (*cfg).inner.score_alpha),
                (40, 0.3)
            );
            tw_config_free(cfg);

            let cfg = tw_config_from_domain(
                c"marker load\n\nwindow 0\n".as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(cfg.is_null());
            let message = CStr::from_ptr(err.as_ptr()).to_str().unwrap();
            assert!(
                message.contains("window") && message.contains("line 3"),
                "{message}"
            );
        }
    }

    /// The duration forms reach a C host through `tw_config_from_domain` with no new function: a
    /// half-life marker, a window span and a score half-life. The per-tick setters replace them,
    /// the last setting winning as for every setter.
    #[test]
    fn a_domain_declares_durations_and_the_setters_replace_them() {
        unsafe {
            let mut err = [0 as c_char; 256];
            let cfg = tw_config_from_domain(
                c"marker load smoothed with half-life 2 seconds weight 1\n\
                  window 30 seconds\nscore smoothed with half-life 500 milliseconds\n"
                    .as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(!cfg.is_null());
            let inner = &(*cfg).inner;
            assert_eq!(
                inner.markers[0].smoothing,
                Smoothing::HalfLife {
                    half_life: AxisLength::Seconds(2.0)
                }
            );
            assert_eq!(
                (inner.window_span, inner.window_cap, inner.score_half_life),
                (
                    Some(AxisLength::Seconds(30.0)),
                    tw_markers::SPAN_TICK_CAP,
                    Some(AxisLength::Seconds(0.5))
                )
            );
            tw_config_set_window(cfg, 40);
            assert!(tw_config_set_score_alpha(cfg, 0.3));
            let inner = &(*cfg).inner;
            assert_eq!(
                (inner.window_span, inner.window_cap),
                (None, 40),
                "the tick window replaces the span"
            );
            assert_eq!((inner.score_half_life, inner.score_alpha), (None, 0.3));
            tw_config_free(cfg);
        }
    }

    /// A domain config's markers are its slots: adding one, or pointing drift at a categorical
    /// slot, is refused; a numeric slot may take the drift and the usual setters still apply.
    #[test]
    fn a_domain_config_keeps_its_slots() {
        unsafe {
            let cfg = squad_config();
            assert_eq!(tw_config_add_marker(cfg, c"extra".as_ptr()), -1);
            assert_eq!(
                tw_config_add_smoothed_marker(cfg, c"extra".as_ptr(), 0.3, 1.0),
                -1
            );
            let inner = &(*cfg).inner;
            assert_eq!(inner.markers.len(), 7);
            assert!(
                !tw_config_track_drift(cfg, 0, 0.01, 0.15, true),
                "categoriel"
            );
            assert!(
                tw_config_track_drift(cfg, 1, 0.01, 0.15, false),
                "numerique"
            );
            assert_eq!((*cfg).inner.drift.unwrap().marker, 1);
            tw_config_set_window(cfg, 16);
            assert!(tw_config_set_score_alpha(cfg, 0.5));
            let engine = tw_engine_create(cfg, SQUAD_RULES.as_ptr(), std::ptr::null_mut(), 0);
            assert!(!engine.is_null());
            tw_engine_destroy(engine);
            tw_config_free(cfg);
        }
    }

    /// Selectors and categorical tests compile through the ABI against the domain, fire on the
    /// pushed codes, and the provenance names the entity and the value.
    #[test]
    fn selectors_work_through_the_abi() {
        unsafe {
            let cfg = squad_config();
            let mut err = [0 as c_char; 256];
            let engine = tw_engine_create(cfg, SQUAD_RULES.as_ptr(), err.as_mut_ptr(), err.len());
            assert!(
                !engine.is_null(),
                "{}",
                CStr::from_ptr(err.as_ptr()).to_str().unwrap()
            );
            let bravo = tw_config_slot_index(cfg, c"bravo.state".as_ptr()) as usize;
            let alpha = tw_config_slot_index(cfg, c"alpha.state".as_ptr()) as usize;
            let engaged = tw_config_value_code(cfg, bravo as i32, c"engaged".as_ptr()) as f64;
            let destroyed = tw_config_value_code(cfg, alpha as i32, c"destroyed".as_ptr()) as f64;
            tw_config_free(cfg);

            let mut values = [0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.2];
            let mut v = TwVerdict::default();
            assert!(tw_engine_ingest(
                engine,
                c"squad".as_ptr(),
                0,
                values.as_ptr(),
                7,
                &mut v
            ));
            assert_eq!(v.fired, 0, "tout le monde patrouille");

            values[bravo] = engaged;
            assert!(tw_engine_ingest(
                engine,
                c"squad".as_ptr(),
                1,
                values.as_ptr(),
                7,
                &mut v
            ));
            assert_eq!(v.fired, 1);
            assert_eq!(v.bonus, 10.0);
            let why = why_of(engine, c"squad");
            assert!(
                why.contains("contact") && why.contains("matched bravo.state"),
                "la provenance nomme l'entite: {why}"
            );
            assert!(why.contains("engaged"), "et la valeur, pas son code: {why}");

            values[alpha] = destroyed;
            assert!(tw_engine_ingest(
                engine,
                c"squad".as_ptr(),
                2,
                values.as_ptr(),
                7,
                &mut v
            ));
            assert!(tw_engine_has_flag(
                engine,
                c"squad".as_ptr(),
                c"regroup".as_ptr()
            ));
            assert!(tw_engine_has_flag(
                engine,
                c"squad".as_ptr(),
                c"wing_lost".as_ptr()
            ));
            assert_eq!(v.flags, 2);
            let why = why_of(engine, c"squad");
            assert!(
                why.contains("alpha.state is destroyed"),
                "la provenance nomme l'entite tombee: {why}"
            );

            // Un front ne tire qu'une fois.
            assert!(tw_engine_ingest(
                engine,
                c"squad".as_ptr(),
                3,
                values.as_ptr(),
                7,
                &mut v
            ));
            assert!(!tw_engine_has_flag(
                engine,
                c"squad".as_ptr(),
                c"regroup".as_ptr()
            ));
            assert_eq!(
                tw_engine_marker(engine, c"squad".as_ptr(), alpha as i32),
                destroyed,
                "un emplacement categoriel se relit comme son code"
            );
            tw_engine_destroy(engine);
        }
    }

    /// A categorical slot takes an integral code of its value set, nothing else; the refusal
    /// changes nothing, like a NaN's. Numeric slots of the same tick are not constrained.
    #[test]
    fn an_invalid_code_is_refused_at_ingest() {
        unsafe {
            let cfg = squad_config();
            let engine = tw_engine_create(cfg, SQUAD_RULES.as_ptr(), std::ptr::null_mut(), 0);
            tw_config_free(cfg);
            for bad in [3.0, -1.0, 0.5, 2.0000001, 1e9, f64::NAN] {
                let values = [bad, 1.0, 0.0, 1.0, 0.0, 1.0, 0.2];
                assert!(
                    !tw_engine_ingest(
                        engine,
                        c"s".as_ptr(),
                        0,
                        values.as_ptr(),
                        7,
                        std::ptr::null_mut()
                    ),
                    "le code {bad} doit etre refuse"
                );
            }
            let mut verdict = TwVerdict::default();
            assert!(
                !tw_engine_verdict(engine, c"s".as_ptr(), &mut verdict),
                "un ingest refuse ne cree pas le sujet"
            );
            let values = [2.0, 7.5, 0.0, -3.0, 1.0, 1.0, 0.2];
            assert!(
                tw_engine_ingest(
                    engine,
                    c"s".as_ptr(),
                    0,
                    values.as_ptr(),
                    7,
                    std::ptr::null_mut()
                ),
                "codes valides, numeriques libres"
            );
            tw_engine_destroy(engine);
        }
    }

    /// A hand-built config has no domain: a selector in its pack fails with the core's message.
    #[test]
    fn a_hand_built_config_cannot_use_selectors() {
        unsafe {
            let cfg = tw_config_new();
            tw_config_add_marker(cfg, c"d1.state".as_ptr());
            let mut err = [0 as c_char; 256];
            let engine = tw_engine_create(
                cfg,
                c"rule r:\n  when drone(any) state high\n  then add 1 points\n  because \"x\"\n"
                    .as_ptr(),
                err.as_mut_ptr(),
                err.len(),
            );
            assert!(engine.is_null());
            let message = CStr::from_ptr(err.as_ptr()).to_str().unwrap();
            assert!(
                message.contains("needs a domain"),
                "le message du coeur: {message}"
            );
            tw_config_free(cfg);
        }
    }

    // --- metadonnees de l'hote ---------------------------------------------------------------------

    /// Slots: 0 kill-rate, 1 assault, 2 p1.hull, 3 p2.hull.
    const HOSTED: &CStr = c"host cached-flags [regroup, withdraw, flank]
host cached-directives []
host retry 2

marker kill-rate smoothed by 0.10 weight 0.75 with from damage_per_player, as rate,
                 window 4, full max_hits_per_second
marker assault smoothed by 0.5, drift 0.02 1.0 no restart with from [kills, damage_dealt], as impulse

kind pilot:
  marker hull with from [hull_min], as raw
entity p1 is pilot
entity p2 is pilot
";

    unsafe fn hosted_config() -> *mut TwConfig {
        unsafe {
            let mut err = [0 as c_char; 256];
            let cfg = tw_config_from_domain(HOSTED.as_ptr(), err.as_mut_ptr(), err.len());
            assert!(
                !cfg.is_null(),
                "{}",
                CStr::from_ptr(err.as_ptr()).to_str().unwrap()
            );
            cfg
        }
    }

    /// The whole value as text, `None` for -1; checks the return is the text's length.
    unsafe fn slot_meta(cfg: *const TwConfig, slot: i32, key: &CStr) -> Option<String> {
        unsafe {
            let mut buf = [0x7f as c_char; 128];
            let n = tw_config_slot_meta(cfg, slot, key.as_ptr(), buf.as_mut_ptr(), buf.len());
            let text = CStr::from_ptr(buf.as_ptr()).to_str().unwrap().to_string();
            if n < 0 {
                assert_eq!(text, "", "absent: chaine vide");
                return None;
            }
            assert_eq!(n as usize, text.len());
            Some(text)
        }
    }

    unsafe fn slot_item(cfg: *const TwConfig, slot: i32, key: &CStr, index: i32) -> Option<String> {
        unsafe {
            let mut buf = [0x7f as c_char; 128];
            let n = tw_config_slot_meta_item(
                cfg,
                slot,
                key.as_ptr(),
                index,
                buf.as_mut_ptr(),
                buf.len(),
            );
            let text = CStr::from_ptr(buf.as_ptr()).to_str().unwrap().to_string();
            (n >= 0).then(|| {
                assert_eq!(n as usize, text.len());
                text
            })
        }
    }

    unsafe fn host_item(cfg: *const TwConfig, key: &CStr, index: i32) -> Option<String> {
        unsafe {
            let mut buf = [0x7f as c_char; 128];
            let n = tw_config_host_meta_item(cfg, key.as_ptr(), index, buf.as_mut_ptr(), buf.len());
            let text = CStr::from_ptr(buf.as_ptr()).to_str().unwrap().to_string();
            (n >= 0).then_some(text)
        }
    }

    /// A slot's metadata reads as one string or item by item; an entity slot exposes its kind
    /// marker's; the domain-level lines read the same way.
    #[test]
    fn host_metadata_reads_through_the_abi() {
        unsafe {
            let cfg = hosted_config();
            let kill = tw_config_slot_index(cfg, c"kill-rate".as_ptr());
            assert_eq!(
                slot_meta(cfg, kill, c"from").as_deref(),
                Some("damage_per_player")
            );
            assert_eq!(slot_meta(cfg, kill, c"as").as_deref(), Some("rate"));
            assert_eq!(slot_meta(cfg, kill, c"window").as_deref(), Some("4"));
            assert_eq!(
                slot_meta(cfg, kill, c"full").as_deref(),
                Some("max_hits_per_second")
            );
            assert_eq!(slot_meta(cfg, kill, c"smooth"), None);
            assert_eq!(tw_config_slot_meta_count(cfg, kill, c"as".as_ptr()), 1);
            assert_eq!(slot_item(cfg, kill, c"as", 0).as_deref(), Some("rate"));
            assert_eq!(slot_item(cfg, kill, c"as", 1), None);

            let assault = tw_config_slot_index(cfg, c"assault".as_ptr());
            assert_eq!(
                slot_meta(cfg, assault, c"from").as_deref(),
                Some("kills,damage_dealt")
            );
            assert_eq!(tw_config_slot_meta_count(cfg, assault, c"from".as_ptr()), 2);
            assert_eq!(
                slot_item(cfg, assault, c"from", 0).as_deref(),
                Some("kills")
            );
            assert_eq!(
                slot_item(cfg, assault, c"from", 1).as_deref(),
                Some("damage_dealt")
            );
            assert_eq!(slot_item(cfg, assault, c"from", 2), None);
            assert_eq!(slot_item(cfg, assault, c"from", -1), None);
            // `no restart` reaches the detector; the metadata does not.
            let drift = (*cfg).inner.drift.expect("la derive est declaree");
            assert_eq!(drift.marker, assault as usize);
            assert!(!drift.restart_on_signal);

            for name in [c"p1.hull", c"p2.hull"] {
                let hull = tw_config_slot_index(cfg, name.as_ptr());
                assert_eq!(slot_meta(cfg, hull, c"from").as_deref(), Some("hull_min"));
                assert_eq!(tw_config_slot_meta_count(cfg, hull, c"from".as_ptr()), 1);
                assert_eq!(slot_meta(cfg, hull, c"as").as_deref(), Some("raw"));
            }

            assert_eq!(tw_config_host_meta_count(cfg, c"cached-flags".as_ptr()), 3);
            let flags: Vec<String> = (0..3)
                .map(|i| host_item(cfg, c"cached-flags", i).unwrap())
                .collect();
            assert_eq!(flags, ["regroup", "withdraw", "flank"]);
            assert_eq!(host_item(cfg, c"cached-flags", 3), None);
            assert_eq!(
                tw_config_host_meta_count(cfg, c"cached-directives".as_ptr()),
                0
            );
            assert_eq!(host_item(cfg, c"cached-directives", 0), None);
            let mut buf = [0x7f as c_char; 32];
            assert_eq!(
                tw_config_host_meta(cfg, c"cached-directives".as_ptr(), buf.as_mut_ptr(), 32),
                0,
                "une liste vide est presente, de longueur 0"
            );
            assert_eq!(buf[0], 0);
            assert_eq!(
                tw_config_host_meta(cfg, c"retry".as_ptr(), buf.as_mut_ptr(), 32),
                1
            );
            assert_eq!(CStr::from_ptr(buf.as_ptr()).to_str().unwrap(), "2");
            assert_eq!(tw_config_host_meta_count(cfg, c"absent".as_ptr()), -1);

            // The engine compiles and runs as without metadata.
            let rules =
                c"rule r:\n  when kill-rate high\n  then flag on regroup\n  because \"x\"\n";
            let engine = tw_engine_create(cfg, rules.as_ptr(), std::ptr::null_mut(), 0);
            assert!(!engine.is_null());
            tw_engine_destroy(engine);
            tw_config_free(cfg);
        }
    }

    /// NULL, unknown slots, a config without a domain and a short buffer: -1 or a truncated,
    /// terminated copy whose return still gives the full length.
    #[test]
    fn host_metadata_absorbs_bad_calls_and_truncates() {
        unsafe {
            let cfg = hosted_config();
            let mut buf = [0x7f as c_char; 8];
            let cap = buf.len();
            let null = std::ptr::null::<TwConfig>();

            assert_eq!(
                tw_config_slot_meta(null, 0, c"as".as_ptr(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(buf[0], 0, "config NULL: chaine vide");
            buf[0] = 0x7f;
            assert_eq!(
                tw_config_slot_meta(cfg, 0, std::ptr::null(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(buf[0], 0, "cle NULL: chaine vide");
            assert_eq!(
                tw_config_slot_meta(cfg, -1, c"as".as_ptr(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(
                tw_config_slot_meta(cfg, 4, c"as".as_ptr(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(tw_config_slot_meta_count(null, 0, c"as".as_ptr()), -1);
            assert_eq!(tw_config_slot_meta_count(cfg, 0, std::ptr::null()), -1);
            assert_eq!(tw_config_slot_meta_count(cfg, 9, c"as".as_ptr()), -1);
            assert_eq!(
                tw_config_slot_meta_item(null, 0, c"as".as_ptr(), 0, buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(
                tw_config_host_meta(null, c"retry".as_ptr(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(
                tw_config_host_meta(cfg, std::ptr::null(), buf.as_mut_ptr(), cap),
                -1
            );
            assert_eq!(tw_config_host_meta_count(null, c"retry".as_ptr()), -1);
            assert_eq!(
                tw_config_host_meta_item(cfg, std::ptr::null(), 0, buf.as_mut_ptr(), cap),
                -1
            );
            let bad_utf8 = [0xffu8, 0];
            assert_eq!(
                tw_config_host_meta_count(cfg, bad_utf8.as_ptr() as *const c_char),
                -1
            );

            // Truncated like snprintf: the return is the full length, the buffer terminated.
            let mut tiny = [0x7f as c_char; 8];
            let n = tw_config_slot_meta(cfg, 0, c"from".as_ptr(), tiny.as_mut_ptr(), tiny.len());
            assert_eq!(n as usize, "damage_per_player".len());
            assert_eq!(CStr::from_ptr(tiny.as_ptr()).to_str().unwrap(), "damage_");
            // Measure with no buffer, then read.
            let n = tw_config_host_meta(cfg, c"cached-flags".as_ptr(), std::ptr::null_mut(), 0);
            assert_eq!(n as usize, "regroup,withdraw,flank".len());
            let mut zero = [0x7f as c_char; 1];
            assert_eq!(
                tw_config_host_meta(cfg, c"cached-flags".as_ptr(), zero.as_mut_ptr(), 0),
                n
            );
            assert_eq!(zero[0], 0x7f, "capacite 0: rien n'est ecrit");
            tw_config_free(cfg);

            // A hand-built config has no domain, so no metadata.
            let hand = tw_config_new();
            tw_config_add_marker(hand, c"rate".as_ptr());
            assert_eq!(tw_config_slot_meta_count(hand, 0, c"as".as_ptr()), -1);
            assert_eq!(tw_config_host_meta_count(hand, c"retry".as_ptr()), -1);
            tw_config_free(hand);
        }
    }

    /// Metadata lives on the config: an engine poisoned by a panic leaves it readable.
    #[test]
    fn host_metadata_survives_a_poisoned_engine() {
        unsafe {
            let cfg = hosted_config();
            let rules =
                c"rule r:\n  when kill-rate high\n  then flag on regroup\n  because \"x\"\n";
            let engine = tw_engine_create(cfg, rules.as_ptr(), std::ptr::null_mut(), 0);
            let values = [0.5, 1.0, 0.2, 0.3];
            PANIC_AFTER_INGEST.with(|p| p.set(true));
            assert!(!tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                0,
                values.as_ptr(),
                4,
                std::ptr::null_mut()
            ));
            assert!(!tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                1,
                values.as_ptr(),
                4,
                std::ptr::null_mut()
            ));
            assert_eq!(slot_meta(cfg, 0, c"as").as_deref(), Some("rate"));
            assert_eq!(
                host_item(cfg, c"cached-flags", 0).as_deref(),
                Some("regroup")
            );
            tw_engine_destroy(engine);
            tw_config_free(cfg);
        }
    }

    /// A domain engine poisons like any other, and the config lookups never touch an engine.
    #[test]
    fn a_domain_engine_poisons_like_any_other() {
        unsafe {
            let cfg = squad_config();
            let engine = tw_engine_create(cfg, SQUAD_RULES.as_ptr(), std::ptr::null_mut(), 0);
            let values = [1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.2];
            PANIC_AFTER_INGEST.with(|p| p.set(true));
            assert!(!tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                0,
                values.as_ptr(),
                7,
                std::ptr::null_mut()
            ));
            assert!(!tw_engine_ingest(
                engine,
                c"s".as_ptr(),
                1,
                values.as_ptr(),
                7,
                std::ptr::null_mut()
            ));
            assert_eq!(why_of(engine, c"s"), "");
            assert_eq!(
                tw_config_slot_index(cfg, c"bravo.state".as_ptr()),
                2,
                "le config reste lisible"
            );
            tw_engine_destroy(engine);
            tw_config_free(cfg);
        }
    }
}
