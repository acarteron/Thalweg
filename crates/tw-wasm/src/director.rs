//! The host-driven surface: a domain DECLARED in a `.domain` text, a `.rules` pack compiled against
//! it, and ticks pushed one by one, as `tw-ffi` offers native hosts. It exists for a browser host
//! that plays the same game as a native one (the Guardians simulator next to the Unreal plugin):
//! both load the same two files and must get the same verdicts, so the browser runs the core
//! rather than a JS port of it.
//!
//! Same discipline as `tw-ffi`, whose header is the reference for every contract below: this is
//! MARSHALLING ONLY, no rule, threshold or weight lives here. The refusals are the C ABI's, for the
//! same reasons (a wrong-length array, a non-finite value, a code outside a categorical set, a
//! stamp going backwards: each would silently pin or corrupt a marker), except that a refusal
//! THROWS with its reason instead of returning false, since a JS caller reads an exception and
//! cannot read an errno.
//!
//! A panic on `wasm32-unknown-unknown` aborts: it traps out of the call as a `RuntimeError`, and
//! `catch_unwind` cannot stop it. The engine's state may then be half-written, so a director whose
//! ingest or forget trapped is POISONED, as a `tw-ffi` engine is: every later call throws. Create a
//! new one.

use tw_core::Engine;
use tw_lang::{MetaValue, parse_domain};
use tw_markers::{Config, MarkerDomain, Sample, Verdict as CoreVerdict};
use wasm_bindgen::prelude::*;

/// The largest stamp `ingest` accepts: the C ABI's bound is 2^62, but a JS number is exact only
/// up to 2^53, and a stamp that rounds is a tick landing at the wrong instant.
const TS_BOUND: f64 = 9_007_199_254_740_991.0; // Number.MAX_SAFE_INTEGER

/// A running detector: a compiled pack, the domain it was compiled against, and the state of
/// every subject seen so far. `tw_config_from_domain` and `tw_engine_create` in one constructor:
/// a browser host has no use for a config it cannot run.
#[wasm_bindgen]
pub struct Director {
    engine: Engine<MarkerDomain>,
    config: Config,
    /// Per pushed slot, the size of its value set if it is categorical, `None` if numeric.
    value_counts: Vec<Option<usize>>,
    units_per_second: f64,
    /// Set for the duration of every call that mutates the engine. Still set on entry means the
    /// previous mutation trapped half-way (see the module doc).
    busy: bool,
}

/// The verdict for one tick: the fields of `TwVerdict`, plus what the C ABI asks for by name
/// (flags, directives, provenance), since a JS object costs nothing to grow.
#[wasm_bindgen]
pub struct Verdict {
    inner: CoreVerdict,
}

#[wasm_bindgen]
impl Verdict {
    /// Weighted sum of the maintained markers, before the rule bonus.
    #[wasm_bindgen(getter)]
    pub fn base(&self) -> f64 {
        self.inner.base
    }
    /// Capped bonus contributed by the rules that fired.
    #[wasm_bindgen(getter)]
    pub fn bonus(&self) -> f64 {
        self.inner.bonus
    }
    /// Product of the dampening factors of the rules that fired (1.0 if none).
    #[wasm_bindgen(getter)]
    pub fn dampen(&self) -> f64 {
        self.inner.dampen
    }
    /// The fused, smoothed, dampened score, 0..=100.
    #[wasm_bindgen(getter)]
    pub fn score(&self) -> f64 {
        self.inner.score
    }
    /// Banding of `score`: 0 no signal .. 3 strong signal.
    #[wasm_bindgen(getter)]
    pub fn level(&self) -> u8 {
        self.inner.level
    }
    /// The drift detector fired this tick: a regime break, not a threshold.
    #[wasm_bindgen(getter)]
    pub fn drift(&self) -> bool {
        self.inner.drift
    }
    /// How many rules fired.
    #[wasm_bindgen(getter)]
    pub fn fired(&self) -> u32 {
        self.inner.fired as u32
    }
    /// The decision flags raised by the rules that fired (`then flag on regroup`).
    #[wasm_bindgen(getter)]
    pub fn flags(&self) -> Vec<String> {
        self.inner.flags.clone()
    }
    /// The names of the directives published this tick (`then set wave_delay to 12`), in pack
    /// order; a name set by several rules appears once per rule.
    #[wasm_bindgen(getter, js_name = directiveNames)]
    pub fn directive_names(&self) -> Vec<String> {
        self.inner
            .directives
            .iter()
            .map(|(n, _)| n.clone())
            .collect()
    }
    /// The number published under `name`, the rule furthest down the pack winning, or undefined.
    pub fn directive(&self, name: &str) -> Option<f64> {
        directive_of(&self.inner, name)
    }
    /// Provenance of every rule that fired: which rule, on what witness, at what instant.
    #[wasm_bindgen(getter)]
    pub fn why(&self) -> String {
        self.inner.why.clone()
    }
}

/// Last writer wins, exactly as `tw_engine_directive` and `Outcome::directive` fold it.
fn directive_of(v: &CoreVerdict, name: &str) -> Option<f64> {
    v.directives
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, x)| *x)
}

#[wasm_bindgen]
impl Director {
    /// Parses `domain` (a `.domain` text) and compiles `rules` (a `.rules` pack) against it.
    /// Throws the reason, with its line, when either fails: a pack naming a marker the domain does
    /// not declare is caught here, at load, not discovered in play.
    #[wasm_bindgen(constructor)]
    pub fn new(domain: &str, rules: &str) -> Result<Director, JsValue> {
        Self::create(domain, rules).map_err(err)
    }

    /// How many values `ingest` takes: the pushed slots (a computed marker is not pushed).
    #[wasm_bindgen(js_name = slotCount)]
    pub fn slot_count(&self) -> usize {
        self.config.pushed_count()
    }

    /// Every marker name, pushed slots first in slot order, then the computed markers.
    #[wasm_bindgen(js_name = slotNames)]
    pub fn slot_names(&self) -> Vec<String> {
        self.config.markers.iter().map(|m| m.name.clone()).collect()
    }

    /// The index of slot `name` (`p1.hull`, `kill-rate`), -1 if unknown.
    #[wasm_bindgen(js_name = slotIndex)]
    pub fn slot_index(&self, name: &str) -> i32 {
        self.config
            .domain
            .as_ref()
            .and_then(|d| d.slot_index(name))
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(-1)
    }

    /// The code of `value` in categorical slot `slot`, to push as the slot's number. -1 if the
    /// slot is unknown or numeric, or the value is not in its set. Resolve once, at load.
    #[wasm_bindgen(js_name = valueCode)]
    pub fn value_code(&self, slot: i32, value: &str) -> i32 {
        let Ok(slot) = usize::try_from(slot) else {
            return -1;
        };
        self.config
            .domain
            .as_ref()
            .and_then(|d| d.value_code(slot, value))
            .and_then(|c| i32::try_from(c).ok())
            .unwrap_or(-1)
    }

    /// Host metadata of `key` on slot `slot` (its marker's `with` clause) as one string, as
    /// `tw_config_slot_meta` renders it (`0.10` reads `0.1`, a list joins with `,`), or undefined.
    #[wasm_bindgen(js_name = slotMeta)]
    pub fn slot_meta(&self, slot: i32, key: &str) -> Option<String> {
        self.meta(Some(slot), key).map(ToString::to_string)
    }

    /// The same value item by item: a list's elements, or the scalar alone.
    #[wasm_bindgen(js_name = slotMetaItems)]
    pub fn slot_meta_items(&self, slot: i32, key: &str) -> Option<Vec<String>> {
        self.meta(Some(slot), key).map(items)
    }

    /// Domain-level host metadata (`host <key> <value>`) as one string, or undefined.
    #[wasm_bindgen(js_name = hostMeta)]
    pub fn host_meta(&self, key: &str) -> Option<String> {
        self.meta(None, key).map(ToString::to_string)
    }

    /// The same value item by item.
    #[wasm_bindgen(js_name = hostMetaItems)]
    pub fn host_meta_items(&self, key: &str) -> Option<Vec<String>> {
        self.meta(None, key).map(items)
    }

    /// How many stamp units make one second, from the pack's `timebase`: 1 by default, 1000 for
    /// milliseconds, -1 for an axis that is not time. Check it against your own clock at load.
    #[wasm_bindgen(js_name = unitsPerSecond)]
    pub fn units_per_second(&self) -> f64 {
        self.units_per_second
    }

    /// Pushes one tick for `subject`: one value per pushed slot, in slot order, stamped `ts`
    /// (an integer of the pack's timebase, not decreasing per subject). Returns the verdict, or
    /// throws why the tick was refused; a refused tick changes nothing.
    pub fn ingest(&mut self, subject: &str, ts: f64, values: &[f64]) -> Result<Verdict, JsValue> {
        self.push(subject, ts, values)
            .map(|inner| Verdict { inner })
            .map_err(err)
    }

    /// The last verdict of `subject` without ingesting, or undefined if it has none.
    pub fn verdict(&self, subject: &str) -> Result<Option<Verdict>, JsValue> {
        self.usable().map_err(err)?;
        Ok(self.engine.state(subject).map(|s| Verdict {
            inner: s.last.clone(),
        }))
    }

    /// Was `flag` raised by `subject`'s last tick?
    #[wasm_bindgen(js_name = hasFlag)]
    pub fn has_flag(&self, subject: &str, flag: &str) -> Result<bool, JsValue> {
        self.usable().map_err(err)?;
        Ok(self
            .engine
            .state(subject)
            .is_some_and(|s| s.last.flags.iter().any(|f| f == flag)))
    }

    /// The number `subject`'s last tick published under `name`, or undefined.
    pub fn directive(&self, subject: &str, name: &str) -> Result<Option<f64>, JsValue> {
        self.usable().map_err(err)?;
        Ok(self
            .engine
            .state(subject)
            .and_then(|s| directive_of(&s.last, name)))
    }

    /// The provenance of `subject`'s last tick; empty if no rule fired or the subject is unknown.
    pub fn why(&self, subject: &str) -> Result<String, JsValue> {
        self.usable().map_err(err)?;
        Ok(self
            .engine
            .state(subject)
            .map(|s| s.last.why.clone())
            .unwrap_or_default())
    }

    /// The maintained (post-smoothing) value of marker `index` for `subject`, 0 when unknown.
    pub fn marker(&self, subject: &str, index: i32) -> Result<f64, JsValue> {
        self.usable().map_err(err)?;
        let Ok(index) = usize::try_from(index) else {
            return Ok(0.0);
        };
        Ok(self
            .engine
            .state(subject)
            .map(|s| s.value(index))
            .unwrap_or(0.0))
    }

    /// Forgets everything about `subject`. Call it when the thing the name designated stops
    /// existing, or its next tenant inherits its series. Returns whether there was anything.
    pub fn forget(&mut self, subject: &str) -> Result<bool, JsValue> {
        self.usable().map_err(err)?;
        self.busy = true;
        let had = self.engine.forget(subject);
        self.busy = false;
        Ok(had)
    }

    /// True once an ingest or a forget trapped: every call but this one then throws.
    #[wasm_bindgen(getter)]
    pub fn poisoned(&self) -> bool {
        self.busy
    }
}

/// The JS-free core of the surface, so the native tests exercise exactly what the browser runs.
impl Director {
    fn create(domain: &str, rules: &str) -> Result<Director, String> {
        let spec = parse_domain(domain).map_err(|e| format!("domaine : {e}"))?;
        let config = Config::from_domain(spec);
        let value_counts = (0..config.pushed_count())
            .map(|i| config.value_count(i))
            .collect();
        let domain =
            MarkerDomain::new(config.clone(), rules).map_err(|e| format!("regles : {e}"))?;
        let units_per_second = domain.timebase().units_per_second().map_or(-1.0, f64::from);
        Ok(Director {
            engine: Engine::new(domain),
            config,
            value_counts,
            units_per_second,
            busy: false,
        })
    }

    fn usable(&self) -> Result<(), String> {
        if self.busy {
            return Err(
                "directeur empoisonne : un appel precedent a echoue en plein calcul, \
                        en creer un nouveau"
                    .into(),
            );
        }
        Ok(())
    }

    fn push(&mut self, subject: &str, ts: f64, values: &[f64]) -> Result<CoreVerdict, String> {
        self.usable()?;
        if values.len() != self.value_counts.len() {
            return Err(format!(
                "{} valeurs poussees, le domaine en attend {}",
                values.len(),
                self.value_counts.len()
            ));
        }
        for (i, (&x, n)) in values.iter().zip(&self.value_counts).enumerate() {
            if !x.is_finite() {
                return Err(format!(
                    "{} : valeur non finie",
                    self.config.markers[i].name
                ));
            }
            if let Some(n) = n
                && !(x >= 0.0 && x.fract() == 0.0 && x < *n as f64)
            {
                return Err(format!(
                    "{} : {x} n'est pas un code de son ensemble (0..{n})",
                    self.config.markers[i].name
                ));
            }
        }
        if !(ts.is_finite() && ts.fract() == 0.0 && ts.abs() <= TS_BOUND) {
            return Err(format!("horodatage {ts} : il faut un entier sur (+-2^53)"));
        }
        let ts = ts as i64;
        if let Some(prev) = self.engine.state(subject).and_then(|s| s.last_ts())
            && ts < prev
        {
            return Err(format!(
                "horodatage {ts} anterieur au precedent ({prev}) de {subject}"
            ));
        }
        self.busy = true;
        let verdict = self.engine.ingest(Sample {
            subject: subject.to_string(),
            ts,
            raw: values.to_vec(),
        });
        self.busy = false;
        verdict.ok_or_else(|| "tick refuse par le coeur".into())
    }

    fn meta(&self, slot: Option<i32>, key: &str) -> Option<&MetaValue> {
        let spec = self.config.domain.as_ref()?;
        match slot {
            None => spec.host_meta(key),
            Some(s) => spec.slot_meta(usize::try_from(s).ok()?, key),
        }
    }
}

fn items(v: &MetaValue) -> Vec<String> {
    v.items().iter().map(ToString::to_string).collect()
}

fn err(e: String) -> JsValue {
    JsValue::from_str(&e)
}

/// The proof of life `tw_selftest` gives a native host: a throwaway domain, `ticks` of a rising
/// signal, the score reached. Above 0, the whole core runs in this page.
#[wasm_bindgen]
pub fn selftest(ticks: u32) -> f64 {
    let Ok(mut d) = Director::create(
        "marker rate smoothed by 0.3 weight 1\nwindow 16\nscore smoothed by 0.5\n",
        "rule hot:\n  when rate high\n  then add 10 points\n  because \"autotest\"\n",
    ) else {
        return -1.0;
    };
    let mut score = 0.0;
    for ts in 0..ticks {
        if let Ok(v) = d.push("selftest", f64::from(ts), &[1.0]) {
            score = v.score;
        }
    }
    score
}

/// This crate's version, to log at load next to the pack it loaded.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "\
host cached-flags [regroup]
kind pilot:
  marker state is one of [absent, flying, down]
  marker hull with from pilot_hull, as raw
entity p1 is pilot
entity p2 is pilot
marker pressure smoothed by 0.5 weight 1 with from damage_taken, as normalized, full 10
";

    const RULES: &str = "\
rule squeeze:
  when pressure above 0.5
  then add 10 points
  because \"under fire\"

rule squeeze_regroup:
  when pressure above 0.5
  then flag on regroup
  because \"regroup under fire\"

rule squeeze_delay:
  when pressure above 0.5
  then set wave_delay to 12
  because \"slow the waves under fire\"
";

    fn director() -> Director {
        Director::create(DOMAIN, RULES).unwrap()
    }

    #[test]
    fn the_selftest_scores() {
        assert!(selftest(12) > 0.0);
    }

    #[test]
    fn slots_and_codes_resolve_by_name() {
        let d = director();
        assert_eq!(d.slot_count(), 5);
        assert_eq!(d.slot_names()[4], "pressure");
        assert_eq!(d.slot_index("p2.hull"), 3);
        assert_eq!(d.slot_index("nope"), -1);
        assert_eq!(d.value_code(2, "down"), 2);
        assert_eq!(d.value_code(3, "down"), -1);
        assert_eq!(d.units_per_second(), 1.0);
    }

    #[test]
    fn host_metadata_reads_back_as_the_c_abi_renders_it() {
        let d = director();
        assert_eq!(d.slot_meta(1, "from").as_deref(), Some("pilot_hull"));
        assert_eq!(d.slot_meta(3, "from").as_deref(), Some("pilot_hull"));
        assert_eq!(d.slot_meta(4, "full").as_deref(), Some("10"));
        assert_eq!(
            d.host_meta_items("cached-flags"),
            Some(vec!["regroup".into()])
        );
        assert_eq!(d.host_meta("absent"), None);
    }

    #[test]
    fn a_pack_naming_an_unknown_marker_is_refused_at_load() {
        let e = Director::create(DOMAIN, "rule r:\n  when ghost high\n  then add 1 points\n")
            .err()
            .unwrap();
        assert!(e.starts_with("regles"), "{e}");
        let e = Director::create("marker", RULES).err().unwrap();
        assert!(e.starts_with("domaine"), "{e}");
    }

    #[test]
    fn a_sustained_pressure_raises_the_score_the_flag_and_the_directive() {
        let mut d = director();
        let mut last = None;
        for ts in 0..10 {
            last = Some(
                d.push("sector", f64::from(ts), &[1.0, 1.0, 1.0, 1.0, 1.0])
                    .unwrap(),
            );
        }
        let v = last.unwrap();
        assert!(v.score > 0.0);
        assert!(v.flags.iter().any(|f| f == "regroup"));
        assert_eq!(directive_of(&v, "wave_delay"), Some(12.0));
        assert!(v.why.contains("squeeze"), "{}", v.why);
        assert!(d.engine.state("sector").is_some());
        assert!(d.engine.forget("sector"));
    }

    #[test]
    fn malformed_ticks_are_refused_and_change_nothing() {
        let mut d = director();
        assert!(
            d.push("s", 0.0, &[1.0; 4])
                .unwrap_err()
                .contains("en attend 5")
        );
        assert!(
            d.push("s", 0.0, &[1.0, f64::NAN, 1.0, 1.0, 0.0])
                .unwrap_err()
                .contains("non finie")
        );
        assert!(
            d.push("s", 0.0, &[3.0, 1.0, 1.0, 1.0, 0.0])
                .unwrap_err()
                .contains("p1.state")
        );
        assert!(d.push("s", 0.0, &[1.5, 1.0, 1.0, 1.0, 0.0]).is_err());
        assert!(d.push("s", 0.5, &[1.0, 1.0, 1.0, 1.0, 0.0]).is_err());
        assert!(d.engine.state("s").is_none());
        d.push("s", 5.0, &[1.0, 1.0, 1.0, 1.0, 0.0]).unwrap();
        assert!(
            d.push("s", 4.0, &[1.0, 1.0, 1.0, 1.0, 0.0])
                .unwrap_err()
                .contains("anterieur")
        );
        d.push("s", 5.0, &[1.0, 1.0, 1.0, 1.0, 0.0]).unwrap();
    }

    #[test]
    fn a_trapped_mutation_poisons_the_director() {
        let mut d = director();
        d.busy = true; // what a trap in the middle of ingest leaves behind
        assert!(
            d.push("s", 0.0, &[1.0; 5])
                .unwrap_err()
                .contains("empoisonne")
        );
    }
}
