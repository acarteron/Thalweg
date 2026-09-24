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
//! external crate; std-only, so it ships in WASM with the rest of the core and a rule can be
//! parsed/evaluated in the browser.
//!
//! See `docs/rules-dsl.md` for the grammar and the design rationale, and `rules/*.rules` for the
//! reference packs each domain proves reproduce its hand-written `default_pack` (the rule packs
//! become an authoring surface, not hand-maintained Rust).

pub mod ast;
pub mod eval;
pub mod lexer;
pub mod parser;
pub mod resolve;

pub use ast::{
    Bound, Comparator, Condition, Duration, Effect, EventExpr, Predicate, Program, Span, StateExpr,
    Timebase, Trigger, WindowQuantifier,
};
pub use eval::{
    CompileWarning, CompiledPack, CompiledRule, EvalCtx, Explanation, Fired, Outcome, RuleRef,
    SimpleRule, Snapshot, Witness, compile,
};
pub use parser::{ParseError, parse};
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

/// Either stage of [`compile_str`] can fail.
#[derive(Clone, Debug)]
pub enum CompileDslError {
    Parse(ParseError),
    Resolve(CompileError),
}

impl core::fmt::Display for CompileDslError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileDslError::Parse(e) => write!(f, "{e}"),
            CompileDslError::Resolve(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CompileDslError {}
