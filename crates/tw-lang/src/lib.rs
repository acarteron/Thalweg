//! tw-lang: the Thalweg languages, apart from the core. Pure, deterministic, no I/O, no
//! dependency.
//!
//! Two texts, one lexer, and a deliberate split of expressivity:
//! - `.domain` ([`domain_spec`]) says WHAT EXISTS in a subject: kinds, entities, markers, how each
//!   is maintained. It holds no threshold and no decision.
//! - `.rules` (the rest of this crate) says WHAT TO DECIDE: it combines markers, it never
//!   computes them.
//!
//! `tw-core` knows neither: it routes a timestamped stream per subject and owns the numeric
//! primitives. A domain that wants declared rules depends on this crate (`tw-gambling`,
//! `tw-fraud`, the generic `tw-markers`).
//!
//! The rules DSL (the "Maloya" lineage): a small declarative front end for the COMBINATION
//! layer. It does not compute over time and it is not a second engine - it references the
//! per-tick MARKERS a domain's indicators already produce, combines them with booleans, windows
//! and group aggregators, and compiles to the same fast-path rule data the hand-written packs
//! hold ([`eval::SimpleRule`]) plus a tree-walked tail ([`eval::CompiledRule`]). All temporal
//! logic (rolling windows, baselines, Page-Hinkley) stays in the domain indicator layer; the DSL
//! only combines already-computed scalars. Domain-agnostic: gambling and fraud share one grammar,
//! parser, resolver and evaluator, differing only in marker names and the time unit.
//!
//! Pipeline: [`parse`] (text -> [`ast::Program<ast::Parsed>`]) -> [`resolve`](fn@resolve)
//! (bind names to indices against an [`resolve::IndicatorRegistry`]) -> [`eval::compile`]
//! ([`eval::CompiledPack`]) -> [`eval::CompiledPack::evaluate`] over an [`eval::EvalCtx`]. No
//! external crate; std-only, so it ships in WASM and a rule can be
//! parsed/evaluated in the browser.
//!
//! See `docs/rules-dsl.md` for the grammar and the design rationale, and `rules/*.rules` for the
//! reference packs each domain proves reproduce its hand-written `default_pack` (the rule packs
//! become an authoring surface, not hand-maintained Rust).

pub mod ast;
pub mod domain_spec;
pub mod eval;
pub mod formula;
pub mod lexer;
pub mod parser;
pub mod refs;
pub mod resolve;

pub use ast::{
    AxisLength, Bound, Comparator, Condition, Duration, Effect, EventExpr, Filter, Pick, Predicate,
    Program, Quantifier, Selector, Span, StateExpr, Test, Timebase, Trigger, WindowQuantifier,
};
pub use domain_spec::{
    ComputedSlot, DomainError, DomainSpec, Drift, EntityDecl, KindDecl, MarkerDecl, MarkerType,
    Meta, MetaValue, Numeric, Slot, parse_domain,
};
pub use eval::{
    CompileWarning, CompiledPack, CompiledRule, EvalCtx, Explanation, Fired, Outcome, RuleRef,
    SimpleRule, Snapshot, Witness, compile,
};
pub use formula::{Expr, Formula, eval_expr, render_expr, render_formula};
pub use parser::{ParseError, parse};
pub use refs::trigger_markers;
pub use resolve::{CompileError, IndicatorRegistry, resolve};

/// Parse + resolve + compile in one step against a registry. The common entry point for a domain
/// turning DSL text into an evaluable pack. Success does not mean every statement takes effect:
/// channels and the alert are validated but not evaluated, and are listed in
/// [`CompiledPack::warnings`].
pub fn compile_str(
    src: &str,
    reg: &dyn IndicatorRegistry,
) -> Result<CompiledPack, CompileDslError> {
    let parsed = parse(src).map_err(CompileDslError::Parse)?;
    let resolved = resolve(&parsed, reg).map_err(CompileDslError::Resolve)?;
    Ok(compile(&resolved))
}

/// Parse a `.domain` declaration, then compile a `.rules` pack against it: the pack's marker names
/// are the domain's slot names (`d1.state`, `kill-rate`). Returns the spec with the pack, since the
/// host needs its slot table ([`DomainSpec::slots`]) to know what to push, in which order.
pub fn compile_with_domain(
    rules_src: &str,
    domain_src: &str,
) -> Result<(DomainSpec, CompiledPack), CompileDslError> {
    let spec = parse_domain(domain_src).map_err(CompileDslError::Domain)?;
    let pack = compile_str(rules_src, &spec)?;
    Ok((spec, pack))
}

/// Any stage of [`compile_str`] or [`compile_with_domain`] can fail.
#[derive(Clone, Debug)]
pub enum CompileDslError {
    Parse(ParseError),
    Resolve(CompileError),
    /// The `.domain` text of [`compile_with_domain`] did not parse or validate.
    Domain(DomainError),
    /// The pack reaches back over more ticks than the domain it is loaded in retains
    /// ([`CompiledPack::max_ticks`]): one of its rules could never fire.
    Window {
        needed: u64,
        retained: usize,
    },
    /// The pack is written for another axis than the one the domain stamps its ticks on.
    Timebase {
        pack: ast::Timebase,
        domain: ast::Timebase,
    },
    /// `rule` tests a population quantile and the domain has no calibrated table.
    PopulationQuantile {
        rule: String,
    },
}

impl core::fmt::Display for CompileDslError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileDslError::Parse(e) => write!(f, "{e}"),
            CompileDslError::Resolve(e) => write!(f, "{e}"),
            CompileDslError::Domain(e) => write!(f, "{e}"),
            CompileDslError::Window { needed, retained } => write!(
                f,
                "the pack needs {needed} ticks of history (its windows and durations add up when \
                 nested) and the domain keeps {retained}: one of its rules could never fire"
            ),
            CompileDslError::Timebase { pack, domain } => write!(
                f,
                "the pack's `timebase` is {pack:?} and the domain stamps its ticks in {domain:?}"
            ),
            CompileDslError::PopulationQuantile { rule } => write!(
                f,
                "rule '{rule}' tests a population quantile and the domain has no calibrated table: \
                 it could never fire"
            ),
        }
    }
}

impl std::error::Error for CompileDslError {}

impl CompiledPack {
    /// Refuses a pack that a domain with a fixed axis and a fixed window cannot honour: written for
    /// another `timebase` (its durations would silently mean something else), counting more ticks
    /// than the `retained` ones ([`CompiledPack::max_ticks`], which `units_per_tick` is for), or
    /// testing a population quantile, which needs a calibrated table the domain does not have.
    pub fn check_domain(
        &self,
        timebase: ast::Timebase,
        retained: usize,
        units_per_tick: Option<core::num::NonZeroU32>,
    ) -> Result<(), CompileDslError> {
        if self.timebase != timebase {
            return Err(CompileDslError::Timebase {
                pack: self.timebase,
                domain: timebase,
            });
        }
        let needed = self.max_ticks(units_per_tick);
        if needed > retained as u64 {
            return Err(CompileDslError::Window { needed, retained });
        }
        match self.rule_on_population_quantile() {
            Some(rule) => Err(CompileDslError::PopulationQuantile { rule: rule.into() }),
            None => Ok(()),
        }
    }
}
