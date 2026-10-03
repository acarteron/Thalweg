//! The formula of a COMPUTED marker: a marker the host does not push, that the domain derives each
//! tick from markers of the same subject (`marker threat = proximity * speed`, `marker ping = pings
//! > 0`) or from one marker over a duration (`marker sweep = sum of pings over 20 seconds`).
//!
//! This is the one place arithmetic lives in the languages, and it lives on the `.domain` side
//! only: the `.rules` parser never reads a formula, so a rule combines markers and never computes
//! them (the CEP boundary of `docs/rules-dsl.md`). The set of operations is closed and small, so a
//! domain stays readable and every value is a pure function of the pushed values: `+ - * /`,
//! `min`, `max`, one comparison `>` that is `1.0` or `0.0` (how an impulse is derived from a
//! counter), parentheses and numbers. No conditional, no function of the user's, no other subject.
//!
//! `O` is the operand stage: the name as written (`pings`, `d1.damage`) in a parsed declaration,
//! the marker index once `domain_spec` has resolved it against the slot table.

use super::ast::AxisLength;

/// An arithmetic expression over markers of one tick.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr<O> {
    Num(f64),
    Operand(O),
    Add(Box<Expr<O>>, Box<Expr<O>>),
    Sub(Box<Expr<O>>, Box<Expr<O>>),
    Mul(Box<Expr<O>>, Box<Expr<O>>),
    Div(Box<Expr<O>>, Box<Expr<O>>),
    Min(Box<Expr<O>>, Box<Expr<O>>),
    Max(Box<Expr<O>>, Box<Expr<O>>),
    /// `a > b`: `1.0` when it holds, `0.0` otherwise (a NaN on either side never holds).
    Gt(Box<Expr<O>>, Box<Expr<O>>),
}

/// What a computed marker is: an expression over this tick, or the sum of one marker over a
/// duration of the host's axis.
#[derive(Clone, Debug, PartialEq)]
pub enum Formula<O> {
    Expr(Expr<O>),
    /// `sum of <operand> over <duration>`: the sum of the operand's maintained values over the
    /// ticks of the last `over` (a half-open span ending now). A subject younger than the span
    /// sums what it has: the missing time counts as zero.
    Sum {
        operand: O,
        over: AxisLength,
    },
}

impl<O> Expr<O> {
    /// The operands, in reading order, with repeats.
    pub fn operands(&self) -> Vec<&O> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a O>) {
        match self {
            Expr::Num(_) => {}
            Expr::Operand(o) => out.push(o),
            Expr::Add(a, b)
            | Expr::Sub(a, b)
            | Expr::Mul(a, b)
            | Expr::Div(a, b)
            | Expr::Min(a, b)
            | Expr::Max(a, b)
            | Expr::Gt(a, b) => {
                a.collect(out);
                b.collect(out);
            }
        }
    }

    /// The same expression with every operand mapped (the resolution of names to indices).
    pub fn map<P, E>(&self, f: &mut impl FnMut(&O) -> Result<P, E>) -> Result<Expr<P>, E> {
        self.map_dyn(f)
    }

    fn map_dyn<P, E>(&self, f: &mut dyn FnMut(&O) -> Result<P, E>) -> Result<Expr<P>, E> {
        type Pair<P> = (Box<Expr<P>>, Box<Expr<P>>);
        let mut bin = |a: &Expr<O>, b: &Expr<O>| -> Result<Pair<P>, E> {
            Ok((Box::new(a.map_dyn(f)?), Box::new(b.map_dyn(f)?)))
        };
        Ok(match self {
            Expr::Num(n) => Expr::Num(*n),
            Expr::Operand(o) => Expr::Operand(f(o)?),
            Expr::Add(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Add(a, b)
            }
            Expr::Sub(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Sub(a, b)
            }
            Expr::Mul(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Mul(a, b)
            }
            Expr::Div(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Div(a, b)
            }
            Expr::Min(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Min(a, b)
            }
            Expr::Max(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Max(a, b)
            }
            Expr::Gt(a, b) => {
                let (a, b) = bin(a, b)?;
                Expr::Gt(a, b)
            }
        })
    }
}

impl<O> Formula<O> {
    /// The operands the formula reads, in reading order.
    pub fn operands(&self) -> Vec<&O> {
        match self {
            Formula::Expr(e) => e.operands(),
            Formula::Sum { operand, .. } => vec![operand],
        }
    }

    /// The same formula with every operand mapped.
    pub fn map<P, E>(&self, f: &mut impl FnMut(&O) -> Result<P, E>) -> Result<Formula<P>, E> {
        Ok(match self {
            Formula::Expr(e) => Formula::Expr(e.map(f)?),
            Formula::Sum { operand, over } => Formula::Sum {
                operand: f(operand)?,
                over: *over,
            },
        })
    }
}

/// Evaluates `e` over this tick, reading each operand through `value`. Pure, and in a fixed order
/// (left operand first), with IEEE 754 `+ - * /`, `min` and `max` only, so the result is the same
/// bit for bit natively and in WASM. A division by zero or an overflow gives a non-finite value,
/// which the domain treats as a non-finite push: no evidence for this tick. `a > b` is `1.0` or
/// `0.0`, and never holds when either side is NaN.
pub fn eval_expr<O>(e: &Expr<O>, value: &impl Fn(&O) -> f64) -> f64 {
    match e {
        Expr::Num(n) => *n,
        Expr::Operand(o) => value(o),
        Expr::Add(a, b) => eval_expr(a, value) + eval_expr(b, value),
        Expr::Sub(a, b) => eval_expr(a, value) - eval_expr(b, value),
        Expr::Mul(a, b) => eval_expr(a, value) * eval_expr(b, value),
        Expr::Div(a, b) => eval_expr(a, value) / eval_expr(b, value),
        // `f64::min` / `max` return the other operand when one is NaN; a NaN input must stay no
        // evidence, so both propagate it.
        Expr::Min(a, b) => {
            let (x, y) = (eval_expr(a, value), eval_expr(b, value));
            if x.is_nan() || y.is_nan() {
                f64::NAN
            } else {
                x.min(y)
            }
        }
        Expr::Max(a, b) => {
            let (x, y) = (eval_expr(a, value), eval_expr(b, value));
            if x.is_nan() || y.is_nan() {
                f64::NAN
            } else {
                x.max(y)
            }
        }
        Expr::Gt(a, b) => {
            if eval_expr(a, value) > eval_expr(b, value) {
                1.0
            } else {
                0.0
            }
        }
    }
}

/// Renders `e` as a domain author would write it, naming each operand through `name`, with the
/// parentheses the precedence needs and no more.
pub fn render_expr<O>(e: &Expr<O>, name: &impl Fn(&O) -> String) -> String {
    fn prec<O>(e: &Expr<O>) -> u8 {
        match e {
            Expr::Gt(..) => 0,
            Expr::Add(..) | Expr::Sub(..) => 1,
            Expr::Mul(..) | Expr::Div(..) => 2,
            Expr::Num(_) | Expr::Operand(_) | Expr::Min(..) | Expr::Max(..) => 3,
        }
    }
    fn side<O>(e: &Expr<O>, min: u8, name: &impl Fn(&O) -> String) -> String {
        let s = render_expr(e, name);
        if prec(e) < min { format!("({s})") } else { s }
    }
    match e {
        Expr::Num(n) => format!("{n}"),
        Expr::Operand(o) => name(o),
        Expr::Add(a, b) => format!("{} + {}", side(a, 1, name), side(b, 2, name)),
        Expr::Sub(a, b) => format!("{} - {}", side(a, 1, name), side(b, 2, name)),
        Expr::Mul(a, b) => format!("{} * {}", side(a, 2, name), side(b, 3, name)),
        Expr::Div(a, b) => format!("{} / {}", side(a, 2, name), side(b, 3, name)),
        Expr::Min(a, b) => format!("min({}, {})", render_expr(a, name), render_expr(b, name)),
        Expr::Max(a, b) => format!("max({}, {})", render_expr(a, name), render_expr(b, name)),
        Expr::Gt(a, b) => format!("{} > {}", side(a, 1, name), side(b, 1, name)),
    }
}

/// Renders a formula as written (`sum of pings over 20 seconds`, `pings > 0`).
pub fn render_formula<O>(f: &Formula<O>, name: &impl Fn(&O) -> String) -> String {
    match f {
        Formula::Expr(e) => render_expr(e, name),
        Formula::Sum { operand, over } => {
            let (n, unit) = match over {
                AxisLength::Seconds(s) => (*s, "second"),
                AxisLength::Units(u) => (*u, "unit"),
            };
            let plural = if n == 1.0 { "" } else { "s" };
            format!("sum of {} over {n} {unit}{plural}", name(operand))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(i: &usize) -> f64 {
        [2.0, 3.0, 0.0, f64::NAN][*i]
    }
    fn op(i: usize) -> Box<Expr<usize>> {
        Box::new(Expr::Operand(i))
    }
    fn num(n: f64) -> Box<Expr<usize>> {
        Box::new(Expr::Num(n))
    }

    #[test]
    fn evaluates_in_a_fixed_order_with_the_declared_operations() {
        assert_eq!(eval_expr(&Expr::Mul(op(0), op(1)), &v), 6.0);
        assert_eq!(eval_expr(&Expr::Sub(num(1.0), op(0)), &v), -1.0);
        assert_eq!(eval_expr(&Expr::Div(op(1), num(2.0)), &v), 1.5);
        assert_eq!(eval_expr(&Expr::Min(num(1.0), op(0)), &v), 1.0);
        assert_eq!(eval_expr(&Expr::Max(num(1.0), op(0)), &v), 2.0);
        assert_eq!(eval_expr(&Expr::Gt(op(0), num(0.0)), &v), 1.0);
        assert_eq!(eval_expr(&Expr::Gt(op(2), num(0.0)), &v), 0.0);
    }

    #[test]
    fn a_nan_is_no_evidence_and_a_division_by_zero_is_not_finite() {
        assert!(eval_expr(&Expr::Min(op(3), num(1.0)), &v).is_nan());
        assert!(eval_expr(&Expr::Max(num(1.0), op(3)), &v).is_nan());
        assert_eq!(eval_expr(&Expr::Gt(op(3), num(0.0)), &v), 0.0);
        assert!(!eval_expr(&Expr::Div(op(0), op(2)), &v).is_finite());
    }

    #[test]
    fn renders_with_the_parentheses_the_precedence_needs() {
        let name = |i: &usize| ["a", "b", "c", "d"][*i].to_string();
        let e: Expr<usize> = Expr::Mul(Box::new(Expr::Add(op(0), op(1))), op(2));
        assert_eq!(render_expr(&e, &name), "(a + b) * c");
        let e: Expr<usize> = Expr::Add(op(0), Box::new(Expr::Mul(op(1), op(2))));
        assert_eq!(render_expr(&e, &name), "a + b * c");
        let e: Expr<usize> = Expr::Sub(op(0), Box::new(Expr::Sub(op(1), op(2))));
        assert_eq!(render_expr(&e, &name), "a - (b - c)");
        let e: Expr<usize> = Expr::Gt(Box::new(Expr::Max(op(0), op(1))), num(0.0));
        assert_eq!(render_expr(&e, &name), "max(a, b) > 0");
        let f: Formula<usize> = Formula::Sum {
            operand: 0,
            over: AxisLength::Seconds(20.0),
        };
        assert_eq!(render_formula(&f, &name), "sum of a over 20 seconds");
        let f: Formula<usize> = Formula::Sum {
            operand: 1,
            over: AxisLength::Units(1.0),
        };
        assert_eq!(render_formula(&f, &name), "sum of b over 1 unit");
    }
}
