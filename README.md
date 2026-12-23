# Thalweg

Thalweg watches a stream of events per subject (a player, a card, an enemy squad) and tells you,
at each step, how far things have escalated and why. It is a deterministic detection core in Rust:
the same events always give the same verdicts, so a backtest is the production engine replayed.

The core knows nothing about bets, payments or drones. A subject area is a *domain* plugged into it.

| Domain | Where | Status |
|---|---|---|
| Game direction: steering enemy groups | declared in text, through `tw-markers` | The most exercised use today: three game hosts, on Bevy and Unreal |
| Responsible gambling | `tw-gambling` | The reference domain, validated offline, not in production |
| Payment fraud | `tw-fraud` | A proof that the core is generic, on synthetic data here |

## What it looks like

You can declare a domain without writing Rust. `squad.domain` says what exists:

```
marker pressure smoothed by 0.5 weight 1

kind drone:
  marker state is one of [patrolling, engaged, destroyed]

entity d1 is drone
entity d2 is drone

window 10 seconds
```

`squad.rules` says what to decide:

```
rule squad_engaged:
  when drone(any) state is engaged over the last 2 seconds
  then add 15 points
  because "A drone has been engaged for two seconds."

rule drone_lost:
  when becomes drone(any) state is destroyed
  then flag on regroup for 2 seconds
  because "A drone was destroyed."
```

Push one set of values per tick, and each tick returns a score from 0 to 100, a level from 0 to 3,
the flags raised, and the evidence for each rule that fired:

```
t=2s  score 33.8  level 1
t=3s  score 47.8  level 2
      squad_engaged[any[d1.state, d2.state] is engaged (matched d1.state, d2.state) over 2s @ 3s]
t=4s  score 60.2  level 2  flags [regroup]
      squad_engaged[any[d1.state, d2.state] is engaged (matched d2.state) over 2s @ 4s]
      drone_lost[or#0(becomes d1.state is destroyed) held 2s @ 4s]
```

<details>
<summary>The Rust host behind this output</summary>

```rust
use tw_core::Engine;
use tw_markers::{Config, MarkerDomain, Sample};

fn main() -> Result<(), String> {
    let domain = std::fs::read_to_string("squad.domain").map_err(|e| e.to_string())?;
    let rules = std::fs::read_to_string("squad.rules").map_err(|e| e.to_string())?;
    let spec = tw_lang::parse_domain(&domain).map_err(|e| e.to_string())?;
    let mut engine = Engine::new(MarkerDomain::new(Config::from_domain(spec), &rules)?);

    // One value per slot, in file order: pressure, d1.state, d2.state.
    // A state is pushed as its index in the declared list (engaged = 1, destroyed = 2).
    let ticks = [
        [0.2, 0.0, 0.0],
        [0.6, 1.0, 0.0],
        [0.8, 1.0, 1.0],
        [0.9, 1.0, 1.0],
        [0.9, 2.0, 1.0],
    ];
    for (ts, raw) in (0..).zip(ticks) {
        let sample = Sample { subject: "squad-7".into(), ts, raw: raw.to_vec() };
        if let Some(v) = engine.ingest(sample) {
            println!("t={ts}s {:.1} {} {:?} {}", v.score, v.level, v.flags, v.why);
        }
    }
    Ok(())
}
```

</details>

For a longer, annotated pair, see [template.domain](examples/domains/template.domain) and
[template.rules](examples/domains/template.rules), or run
`cargo run -p tw-markers --example domain_template`.

## Architecture

![Hosts push events into the engine, which routes them by subject to a domain; domains compose the core toolkit and the languages; the verdict returns to the caller](docs/assets/architecture_thalweg.png)

- **The engine** keeps one state per subject and hands each event to the domain. It does no I/O.
- **A domain** folds events into its own state and decides when to give an assessment: once per day
  for gambling, once per transaction for fraud, once per tick for a declared domain.
- **The toolkit** holds what every domain needs: slow-drift detection (Page-Hinkley), smoothing,
  sums over a duration, and the fusion of signals into one score.
- **The languages** let a domain, or a host, declare markers and rules as text that is checked when
  it loads: an unknown name, or a window too short for its rules, is an error and not a silent miss.

([Same diagram in SVG](docs/assets/architecture_thalweg.svg).)

### One tick through a declared domain

```mermaid
flowchart TD
  IN["Sample: subject, timestamp, values"] -- "late, or wrong length" --> REF["Refused and counted"]
  IN --> MK["Update the markers:<br/>smoothing, formulas, sums"]
  MK --> WIN["Check for drift,<br/>add the tick to the window"]
  WIN --> RULES["Evaluate the rules"]
  MK -- "weighted sum" --> FUSE["Fuse and smooth,<br/>then dampen"]
  RULES -- "bonus, dampening" --> FUSE
  FUSE -- "score, level" --> V["Verdict"]
  RULES -- "flags, directives, evidence" --> V
```

The verdict carries the weighted sum, the bonus and the dampening next to the score, and names what
made each rule fire, so you can trace a figure back to its causes.

### Crates

An arrow means "depends on". `tw-core` and `tw-lang` depend on nothing, not even on each other.

```mermaid
flowchart LR
  FFI["tw-ffi<br/>C ABI"] --> MARK["tw-markers<br/>declared domains"]
  WASM["tw-wasm<br/>browser"] --> MARK
  WASM --> GAMB["tw-gambling"]
  DEMO["tw-demo<br/>command line"] --> CONN["tw-connectors<br/>synthetic data"]
  CONN --> GAMB
  CONN --> FRAUD["tw-fraud"]
  MARK --> LANG["tw-lang<br/>.domain and .rules"]
  MARK --> CORE["tw-core<br/>engine and toolkit"]
  GAMB --> LANG
  GAMB --> EVAL["tw-eval<br/>backtest metrics"]
  FRAUD --> LANG
  FRAUD --> EVAL
  EVAL --> CORE
```

A direct dependency that a longer path already shows is left out (`tw-demo` also uses `tw-eval`, for
instance).

| Path | What it holds |
|---|---|
| [crates/](crates) | The ten crates above |
| [examples/rules/](examples/rules) | The default gambling and fraud packs, uncalibrated |
| [examples/domains/](examples/domains) | `.domain` and `.rules` pairs: the annotated template, and a patrol's watch |
| [tools/](tools) | `ffi-release.sh` builds the C libraries; `isoler` keeps the Rust standard library private inside them |
| [web/](web) | A stub page for the WASM build, with placeholder values |

Real-data connectors, studies and calibrated packs live in a separate private repository. This one
ships the mechanism, not the numbers.

## Build and test

You need a current stable Rust toolchain (edition 2024).

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo run -p tw-demo           # synthetic players and cards, end to end
```

The demo replays three synthetic players. The steady one is never flagged; the one chasing losses is
flagged 11 days before the incident, and the escalating one 25 days before. The data is synthetic:
this shows that the logic works, not that it is clinically relevant.

There is no CI: run these commands before you push.

## Use it from your host

### Rust

Depend on `tw-markers` for a domain declared in text, as in the example above, or implement the
`Domain` trait of `tw-core` for your own. [docs/domains.md](docs/domains.md) sketches several.

### C and C++ (`tw-ffi` 0.10.0)

The contract is the header, [tw_thalweg.h](crates/tw-ffi/include/tw_thalweg.h): declare a domain from
text or call by call, compile a pack, push ticks, read the verdict, its flags and its directives.

```sh
tools/ffi-release.sh                                      # Linux, macOS, Windows and WASM
TARGETS=x86_64-unknown-linux-gnu tools/ffi-release.sh     # one target
```

The static libraries land in `target/ffi-release` with the header, the licence and a `VERSIONS`
file. Only the `tw_*` functions are visible in them, so they link next to other Rust libraries. Set
`OUT` for another directory: a new or empty one, or a previous release, which is replaced once the
build succeeds.

To check a Linux build, link and run the smoke test:

```sh
cc crates/tw-ffi/tests/smoke.c -Icrates/tw-ffi/include \
   target/ffi-release/x86_64-unknown-linux-gnu/libtw_ffi.a -lm -ldl -lpthread -o tw-ffi-smoke
./tw-ffi-smoke
```

### Browser (`tw-wasm`)

`Director` is the browser twin of the C ABI: `new Director(domainText, rulesText)`, then
`ingest(subject, ts, Float64Array)` for each tick. It throws the reason where the C ABI returns a
failure. `run_trajectory` replays a gambling trajectory given as JSON.

```sh
# needs wasm-pack and the wasm32-unknown-unknown target
wasm-pack build crates/tw-wasm --target web --out-dir ../../web/pkg
```

For a page opened from `file://`, build with `--target no-modules` and pass the bytes to
`wasm_bindgen.initSync({ module: bytes })`. The page in `web/` does not load the package yet.

## Documentation

| To... | Read |
|---|---|
| Write rules | [rules-dsl.md](docs/rules-dsl.md): the grammar, the semantics and the reasons behind them |
| Declare entities and states | [entities.md](docs/entities.md): the `.domain` file |
| Derive markers and count over time | [computed-markers.md](docs/computed-markers.md) |
| Plan a new domain | [domains.md](docs/domains.md): fraud, match manipulation, insider threat, maintenance |
| Compare with the French regulator's algorithm | [anj-criteria.md](docs/anj-criteria.md) |
| Judge whether Thalweg fits your case | [analysis.md](docs/analysis.md): uses, limits, alternatives and the plan |
| See known defects and their fixes | [improvements.md](docs/improvements.md) |
| See how fast rules evaluate | [bench-results.md](docs/bench-results.md) |
| Follow the Unreal plugin proposal | [unreal-plugin.md](docs/unreal-plugin.md) |
| Look up an acronym | [glossary.md](docs/glossary.md) |

## Licence

GPL-3.0-or-later, see [LICENSE](LICENSE). A closed-source host that links the library needs another
licence from the copyright holder; whether one will be offered is not decided yet.
