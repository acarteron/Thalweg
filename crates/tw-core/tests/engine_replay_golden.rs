//! The replay gate for the substrate itself. `determinism_golden.rs` pins the DSL evaluator only;
//! its generated corpus leaves `drift_rising` false, and it never goes through [`Engine`],
//! [`fuse`], [`PageHinkley`] or [`Ema`]. Yet the claim is that the backtest IS this engine in
//! replay mode. This file pins that path: a small test [`Domain`] composing the three primitives
//! is driven through [`Engine`] over a deterministic multi-account stream, and every emitted
//! assessment (score, level, base, bonus, fired rules, drift signal) is digested bit for bit
//! (`f64::to_bits`) against a committed reference.
//!
//! Determinism of the INPUT is by construction: a fixed-seed splitmix generator, a fixed account
//! list, a fixed interleaving, flushes in a fixed order. Nothing iterates a `HashMap`.
//!
//! If a divergence is INTENTIONAL, re-run with `TW_BLESS=1`, review the diff, commit it.

mod golden;

use tw_core::{Domain, Ema, Engine, Event, PageHinkley, Rule, RulePack, fuse};

// ---- deterministic input ------------------------------------------------------------------------

/// splitmix64, fixed seed: the only source of "noise" in this file.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn f01(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Ev {
    account: String,
    t: i64,
    /// Primary signal, fed to the drift detector and to the fusion.
    x: f64,
    /// Secondary signal, fused only.
    y: f64,
}

impl Event for Ev {
    fn account(&self) -> &str {
        &self.account
    }
    fn timestamp(&self) -> i64 {
        self.t
    }
}

/// `(name, drift step?)`. The `keep` accounts use the keep-the-mean drift policy, the others the
/// default restart, so both post-signal policies are in the digest.
const ACCOUNTS: &[(&str, bool)] = &[
    ("flat-a", false),
    ("step-b", true),
    ("flat-keep-c", false),
    ("step-keep-d", true),
    ("step-e", true),
];

/// Seconds per bucket: the domain folds events into buckets and assesses each one on close.
const BUCKET: i64 = 10;
/// Events per account.
const TICKS: i64 = 600;
/// Tick at which the stepping accounts move to a higher regime.
const STEP_AT: i64 = 300;
/// Tick at which `step-e` is forgotten; the name is then reused by a fresh series.
const FORGET_AT: i64 = 450;

/// The whole stream, interleaved round-robin across accounts. Per-account timestamps are strictly
/// increasing; events for different accounts share timestamps.
fn stream() -> Vec<Ev> {
    let mut rng = Rng(0x7A1_17E6);
    let mut out = Vec::new();
    for t in 0..TICKS {
        for (i, &(name, step)) in ACCOUNTS.iter().enumerate() {
            let level = if step && t >= STEP_AT { 0.75 } else { 0.25 };
            let x = (level + (rng.f01() - 0.5) * 0.3).clamp(0.0, 1.0);
            let y = (0.2 + 0.1 * i as f64 + (rng.f01() - 0.5) * 0.4).clamp(0.0, 1.0);
            out.push(Ev {
                account: name.to_string(),
                t,
                x,
                y,
            });
        }
    }
    out
}

// ---- the test domain ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    X,
    Y,
    Drift,
}

#[derive(Default)]
struct State {
    /// Created on the first event, because the drift policy depends on the account name and
    /// `Default` cannot see it.
    ph: Option<PageHinkley>,
    ema: Ema,
    bucket: Option<i64>,
    sum_x: f64,
    sum_y: f64,
    n: u32,
    assessed: u32,
}

struct Assessment {
    bucket: i64,
    score: f64,
    level: u8,
    base: f64,
    bonus: f64,
    triggers: Vec<&'static str>,
    drift: bool,
    last_signal_day: Option<i64>,
}

impl Assessment {
    fn line(&self, account: &str) -> String {
        format!(
            "{account}\t{}\t{:016x}\t{}\t{:016x}\t{:016x}\t{}\t{}\t{:?}",
            self.bucket,
            self.score.to_bits(),
            self.level,
            self.base.to_bits(),
            self.bonus.to_bits(),
            self.triggers.join(","),
            self.drift,
            self.last_signal_day,
        )
    }
}

struct Replay {
    rules: RulePack<Key>,
}

impl Replay {
    fn new() -> Self {
        Replay {
            rules: RulePack {
                bonus_cap: 20.0,
                rules: vec![
                    Rule {
                        id: "x_high",
                        key: Key::X,
                        threshold: 0.6,
                        bonus: 10.0,
                        reason: "x above 0.6",
                    },
                    Rule {
                        id: "y_high",
                        key: Key::Y,
                        threshold: 0.55,
                        bonus: 6.0,
                        reason: "y above 0.55",
                    },
                    Rule {
                        id: "drift",
                        key: Key::Drift,
                        threshold: 1.0,
                        bonus: 15.0,
                        reason: "x regime break",
                    },
                ],
            },
        }
    }

    fn weight(k: Key) -> f64 {
        match k {
            Key::X => 0.5,
            Key::Y => 0.3,
            Key::Drift => 0.2,
        }
    }

    /// Closes the pending bucket, if any: drift on the bucket mean of `x`, then fusion.
    fn close(&self, st: &mut State) -> Option<Assessment> {
        let bucket = st.bucket?;
        if st.n == 0 {
            return None;
        }
        let mx = st.sum_x / st.n as f64;
        let my = st.sum_y / st.n as f64;
        let ph = st.ph.as_mut().expect("detector created on first event");
        let drift = ph.update(mx, bucket);
        let last_signal_day = ph.last_signal_at();
        let values = [
            (Key::X, mx),
            (Key::Y, my),
            (Key::Drift, if drift { 1.0 } else { 0.0 }),
        ];
        let f = fuse(&values, Self::weight, &self.rules, &mut st.ema, 0.3);
        st.sum_x = 0.0;
        st.sum_y = 0.0;
        st.n = 0;
        st.assessed += 1;
        Some(Assessment {
            bucket,
            score: f.score,
            level: f.level,
            base: f.base,
            bonus: f.bonus,
            triggers: f.triggers.iter().map(|t| t.id).collect(),
            drift,
            last_signal_day,
        })
    }
}

impl Domain for Replay {
    type Event = Ev;
    type State = State;
    type Assessment = Assessment;

    fn new_state(&self) -> State {
        State::default()
    }

    fn ingest(&self, st: &mut State, ev: &Ev) -> Option<Assessment> {
        if st.ph.is_none() {
            let restart = !ev.account.contains("keep");
            st.ph = Some(PageHinkley::with_restart(0.02, 0.3, restart));
        }
        let bucket = ev.t.div_euclid(BUCKET);
        let out = match st.bucket {
            Some(b) if b != bucket => self.close(st),
            _ => None,
        };
        st.bucket = Some(bucket);
        st.sum_x += ev.x;
        st.sum_y += ev.y;
        st.n += 1;
        out
    }

    fn flush(&self, st: &mut State) -> Option<Assessment> {
        let out = self.close(st);
        st.bucket = None;
        out
    }
}

// ---- replay and digest --------------------------------------------------------------------------

fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// Per-account results of one full replay, in `ACCOUNTS` order.
struct AccountDigest {
    name: &'static str,
    assessments: usize,
    drift_signals: usize,
    max_level: u8,
    digest: u64,
}

/// Everything recorded per account during a replay, indexed like `ACCOUNTS`.
struct Log {
    lines: Vec<Vec<String>>,
    assessments: Vec<usize>,
    drift: Vec<usize>,
    max_level: Vec<u8>,
}

impl Log {
    fn new() -> Self {
        let n = ACCOUNTS.len();
        Log {
            lines: vec![Vec::new(); n],
            assessments: vec![0; n],
            drift: vec![0; n],
            max_level: vec![0; n],
        }
    }

    fn index(name: &str) -> usize {
        ACCOUNTS.iter().position(|&(n, _)| n == name).unwrap()
    }

    fn record(&mut self, name: &str, a: Option<Assessment>) {
        let Some(a) = a else { return };
        let i = Self::index(name);
        self.assessments[i] += 1;
        self.drift[i] += a.drift as usize;
        self.max_level[i] = self.max_level[i].max(a.level);
        self.lines[i].push(a.line(name));
    }

    fn mark(&mut self, name: &str, what: &str) {
        self.lines[Self::index(name)].push(what.to_string());
    }
}

fn replay() -> Vec<AccountDigest> {
    let mut engine = Engine::new(Replay::new());
    let mut log = Log::new();

    let mut forgotten = false;
    for ev in stream() {
        if !forgotten && ev.t == FORGET_AT {
            // Name reuse: flush the tenant, drop its state, and let the name start afresh.
            log.record("step-e", engine.flush("step-e"));
            assert!(engine.forget("step-e"), "step-e had state to forget");
            log.mark("step-e", "forget");
            forgotten = true;
        }
        let name = ev.account.clone();
        log.record(&name, engine.ingest(ev));
    }
    for &(name, _) in ACCOUNTS {
        log.record(name, engine.flush(name));
    }

    ACCOUNTS
        .iter()
        .enumerate()
        .map(|(i, &(name, _))| {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for l in &log.lines[i] {
                fnv(&mut h, l.as_bytes());
                fnv(&mut h, b"\n");
            }
            AccountDigest {
                name,
                assessments: log.assessments[i],
                drift_signals: log.drift[i],
                max_level: log.max_level[i],
                digest: h,
            }
        })
        .collect()
}

fn serialize(ds: &[AccountDigest]) -> String {
    let mut s = String::from("# account\tassessments\tdrift_signals\tmax_level\tdigest\n");
    for d in ds {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            d.name, d.assessments, d.drift_signals, d.max_level, d.digest
        ));
    }
    s
}

#[test]
fn replay_is_deterministic_across_reruns() {
    assert_eq!(serialize(&replay()), serialize(&replay()));
}

/// The gate is only worth something if the paths it claims to cover actually run: drift must
/// FIRE on the stepping accounts (unlike the DSL corpus, where it is pinned false), every account
/// must be assessed, and the forget must have produced a second series under the reused name.
#[test]
fn replay_exercises_drift_and_fusion() {
    let ds = replay();
    for d in &ds {
        assert!(d.assessments > 0, "{} was never assessed", d.name);
    }
    for name in ["step-b", "step-keep-d", "step-e"] {
        let d = ds.iter().find(|d| d.name == name).unwrap();
        assert!(d.drift_signals > 0, "{name}: the step must fire drift");
    }
    let step_b = ds.iter().find(|d| d.name == "step-b").unwrap();
    assert!(
        step_b.max_level >= 1,
        "the step must lift the fused score into a band"
    );
    let flat_a = ds.iter().find(|d| d.name == "flat-a").unwrap();
    // 60 buckets, all assessed exactly once: 59 on bucket close, the last on flush.
    assert_eq!(flat_a.assessments, (TICKS / BUCKET) as usize);
    let step_e = ds.iter().find(|d| d.name == "step-e").unwrap();
    assert_eq!(
        step_e.assessments,
        (TICKS / BUCKET) as usize,
        "forget at a bucket boundary loses no bucket"
    );
}

#[test]
fn replay_matches_reference_digest() {
    golden::check_or_bless(
        &golden::testdata("engine_replay_digests.txt"),
        &serialize(&replay()),
        "Engine replay digest",
    );
}
