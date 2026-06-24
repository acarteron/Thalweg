# Rules DSL

A small declarative language for the combination layer of Thalweg. It does not compute over
time and it is not a second engine: it is a front end that parses to an AST and reduces onto
the existing `RulePack<K>` plus a tiny tree-walker in `tw-core`. It ships in WASM with the
core, so the visualization tool can parse and evaluate a rule live in the browser.

This is the Maloya lineage, kept deliberately minimal. Resist growing it into a full CEP
language: if a rule needs to reason over raw event order/absence, that is a separate, later
extension (sequence/window/absence operators), not this layer.

## What it is and is not

- It references MARKERS by name. Markers are the per-tick outputs of a domain's indicators
  (`rapid-losses`, `drift`, `amount-anomaly`, ...). The DSL never recomputes them.
- All temporal logic (rolling windows, baselines, slope, Page-Hinkley) stays in the domain
  indicator layer, in Rust. The DSL only combines already-computed scalars.
- It is domain-agnostic. Gambling and fraud use the SAME grammar, parser, evaluator and AST.
  Only marker names, the time unit, and the optional channel/alert blocks differ. See
  `rules/gambling.rules` and `rules/fraud.rules`.

## Grammar (EBNF)

```
program    = { group | rule | channel | alert } ;
group      = "group" ident "=" "[" ident { "," ident } "]" ;
rule       = "rule" ident ":" "when" condition "then" effect "because" string ;
channel    = "channel" ident ":" "weights" "{" weight { "," weight } "}"
                                 "actionable" "when" condition ;
weight     = ident number ;
alert      = "alert" "=" ident { "or" ident } [ "present separately" ] ;

condition  = disj ;
disj       = conj { "or" conj } ;
conj       = term { "and" term } ;
term       = [ "not" ] atom [ window ] ;
atom       = predicate | "(" condition ")" ;

window     = "over the last" number unit
           | "sustained over" number "days" ;        (* sugar: maps to Days *)
unit       = "events" | "days" | "hours" | "minutes" ;

predicate  = marker comparator
           | "any of" ident "is high"
           | "all of" ident "are high"
           | "none of" ident "is high"
           | "drift rising"
           | ident "above population quantile" number ;
comparator = "high" | "strong" | "above" number ;
effect     = "add" number "points" | "dampen by" number | "flag on" ident ;
```

`high` means value >= 0.35 (the explanation threshold); `strong` means >= 0.70. The two
window forms parse to the same node; `sustained over N days` is gambling-friendly sugar for
`over the last N days`.

## AST (Rust, in `tw-core::dsl::ast`)

Domain-agnostic; markers and groups are names, resolved later against the domain registry.

```rust
pub struct Program {
    pub groups:   Vec<Group>,
    pub rules:    Vec<Rule>,
    pub channels: Vec<Channel>,
    pub alert:    Option<Alert>,
}
pub struct Group   { pub name: String, pub members: Vec<String> }
pub struct Rule    { pub id: String, pub when: Condition, pub then: Effect, pub because: String }
pub struct Channel { pub id: String, pub weights: Vec<(String, f64)>, pub actionable: Condition }
pub struct Alert   { pub channels: Vec<String>, pub present_separately: bool }

pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    Windowed { inner: Box<Condition>, span: Span },   // "... over the last N <unit>"
    Pred(Predicate),
}
pub enum Span { Events(u32), Days(u32), Seconds(u32) } // hours/minutes lower to Seconds

pub enum Predicate {
    Marker { marker: String, cmp: Comparator },
    AnyHigh(String),
    AllHigh(String),
    NoneHigh(String),
    DriftRising,
    AbovePopQuantile { marker: String, q: f64 },
}
pub enum Comparator { High, Strong, Above(f64) }       // High=>=0.35, Strong=>=0.70
pub enum Effect { Add(f64), Dampen(f64), Flag(String) }
```

The one generalization from the gambling-only sketch is `Windowed { span }` replacing a
`days`-only node. `span` is what makes the same language fit a per-day domain (gambling) and
a per-transaction domain (fraud): the domain declares its tick, the DSL only expresses it.

## Evaluation context

The evaluator reads only already-computed values through this trait; each method names a
mechanism the engine already has.

```rust
pub trait EvalCtx {
    fn marker(&self, marker_idx: usize) -> f64;            // today's / this event's indicator
    fn drift_rising(&self) -> bool;                         // Page-Hinkley state
    fn quantile(&self, marker_idx: usize, q: f64) -> f64;   // calibrated table (unlabelled data)
    fn window(&self) -> &[Snapshot];                        // recent ticks, for Windowed
    fn tick_seconds(&self, snap: &Snapshot) -> i64;         // for Days/Seconds spans
}
```

`Windowed { inner, span }` re-evaluates `inner` over the snapshots covered by `span` and
requires it to hold across them (consecutive ticks for `Events`/`Days`, within the duration
for `Seconds`). This reuses the existing sustained mechanism. `DriftRising` reads the
detector. `AbovePopQuantile` reads the loaded table.

## Effect composition (defined order, per tick)

1. Sum all fired `Add` bonuses, capped at the pack `bonus_cap`.
2. `raw = min(100, base * 100 + bonus)` where `base` is the weighted marker sum.
3. Multiply `raw` by the product of all fired `Dampen` factors.
4. EMA-smooth, then band via `level_of`.
5. `Flag` does not touch the score; it routes the subject to a channel/label.

This order is load-bearing: a `level-only` dampener must apply AFTER the bonus, matching the
current hard-coded corroboration gate.

## Resolution rules (compile time)

- Every marker and group name resolves to an index against the domain's indicator registry.
  An unknown name is a COMPILE ERROR, not a silent miss.
- A channel's weights must sum to 1.0 (validate, error otherwise).
- `hours`/`minutes` lower to `Seconds`.

## Domain boundary (NOT in the DSL)

- Level-to-action/message mapping (gambling: graduated prevention, never an all-clear at
  level 0; fraud: approve / step-up / review / decline, all-clear allowed) lives in the
  domain message config.
- Quantile tables are calibrated offline on unlabelled data and loaded at config time.
- Whether to use channels at all: gambling splits drift vs exposure; fraud omits them.

## Compilation target

- A rule whose condition is a single `Pred(Marker { cmp: Above(t) })` with an `Add(n)` effect
  IS an entry in the existing `RulePack<K>` (`{id, indicator, threshold, bonus, reason}`).
  These compile onto the current fast path unchanged.
- Everything else (booleans, `Not`, `Windowed`, group aggregators, `AbovePopQuantile`,
  `Dampen`, `Flag`) compiles to a `CompiledRule { when, then, because }` evaluated by the
  tree-walker. `RulePack<K>` becomes `{ simple: Vec<SimpleRule>, compiled: Vec<CompiledRule> }`
  and `fuse<K>` consumes both. This is an extension of the engine, not a parallel one.

---

## Implementation handoff (for Claude Code)

Build order:

1. `tw-core::dsl::ast` - the types above. No I/O, no deps.
2. `tw-core::dsl::lexer` - a hand tokenizer (multi-word tokens like "above population
   quantile" and "over the last" are simplest handled as keyword phrases in the lexer or as
   small parser combinators; pick one and be consistent).
3. `tw-core::dsl::parser` - recursive descent producing `Program`. A few hundred lines, no
   parser-generator, no external crate.
4. `tw-core::dsl::resolve` - name to index against a `&dyn IndicatorRegistry` the domain
   provides; weight-sum check; unit lowering. Returns a resolved program or a compile error.
5. `tw-core::dsl::eval` - the tree-walker over `EvalCtx`, plus the effect-composition order
   above. Reduce single-threshold rules onto `SimpleRule`, the rest to `CompiledRule`.
6. Wire `RulePack<K>` to hold both and have `fuse<K>` apply them.
7. Parse the two example packs in tests; assert they resolve and that known trajectories
   produce the expected fired rules and bands. Behaviour must match the current hard-coded
   gambling pack (the backtest leads must not move).

Acceptance criteria:
- `examples/rules/gambling.rules` and `examples/rules/fraud.rules` parse and resolve clean.
- The gambling pack, compiled and run, reproduces the current backtest leads (12d / 25d) and
  the level-only dampening behaviour (no regression vs the hard-coded gate).
- An unknown marker name is a compile error with a useful message.
- The whole thing builds for `wasm32-unknown-unknown` (it must, it is in `tw-core`), so the
  viz can parse/evaluate a rule in the browser.
- `cargo test --workspace` green.

Non-goals (do not build now):
- Sequence/absence operators over raw events (the Allen-style layer). Not needed until a rule
  must express "A then B with no C in between" on raw events.
- A serialization format decision. The AST is the runtime artifact; if packs are stored as
  TOML/JSON later, that is an envelope, not the evaluated form. Do not evaluate TOML at runtime.

Kickoff prompt:
"Read docs/rules-dsl.md. Implement tw-core::dsl (ast, lexer, parser, resolve, eval) and extend
RulePack to hold simple + compiled rules. Parse examples/rules/gambling.rules and prove the
gambling backtest leads are unchanged before wiring fraud. Show me the AST and parser first."

---

## Implementation status (as built, 2026-06-18)

Implemented in `tw-core::dsl` (ast / lexer / parser / resolve / eval), std-only, no new deps,
and verified to build for `wasm32-unknown-unknown` (it ships with the core in WASM). The AST is
generic over a `Names` stage (`Parsed` = text, `Resolved` = indices); `compile_str(src, &reg)`
runs parse -> resolve -> compile to a `CompiledPack { simple, compiled, bonus_cap }`. Single
`marker <cmp>` + `add` rules become `SimpleRule`s (the existing fast-path shape); everything else
(booleans, `not`, windows, group aggregators, quantiles, `dampen`, `flag`) becomes a
tree-walked `CompiledRule`. `CompiledPack::evaluate(&dyn EvalCtx)` applies the documented
effect-composition order and returns the capped bonus + dampen product + fired/flags.

Grammar extensions beyond the EBNF sketch (the reference `.rules` files need them):
- `bonus cap N` top-level directive (the pack `bonus_cap`; `INFINITY` if omitted).
- `score >= N` and `score above population quantile Q` in a channel's `actionable` condition.
- explicit `(` `)` grouping in conditions.

Equivalence proven by tests (so the hand-written packs are redundant):
- `tw_gambling`/`tw_fraud`: the DSL's SIMPLE rules + `bonus_cap` reproduce `default_pack()` byte
  for byte (`dsl_simple_rules_match_default_pack`); the embedded source is `rules/<domain>.rules`
  via `include_str!`, resolved against `GamblingRegistry`/`FraudRegistry`.
- `tw_gambling::domain`: the DSL `level_only` dampener reproduces the hard-coded corroboration
  gate exactly across representative vectors (`dsl_level_only_matches_corroboration_gate`). The
  rule uses explicit `above 0.40` predicates (not the 0.35 `is high` aggregator) to match
  `CORROBORATION_FLOOR`.
- unknown marker / group is a `CompileError`; channel weights must sum to 1.0.

Conscious scope limits (per the build decision: keep `default_pack()` as the runtime source, DSL
proven-equivalent alongside it):
- The live scoring path (`fuse` + `RulePack<K>` + the corroboration gate in `domain.rs`) is
  UNCHANGED, so the backtest leads (chasing 11d, escalation 25d) and AUC are byte-identical. The
  DSL is a verified-equivalent capability, not yet the runtime pack loader.
- Channels parse + resolve (weights sum to 1.0, `score`/quantile/`sustained` exercised) but are
  NOT claimed equal to the runtime two-channel drift/exposure split: the exposure channel's
  absolute terms (avg stake vs a money reference) are not yet exposed as registry markers, so the
  `exposure` channel in `gambling.rules` is a forward-looking sketch over relative markers.
- Population-quantile evaluation reads `EvalCtx::quantile`, which defaults to no table; a real
  calibrated table is still offline/future work.
