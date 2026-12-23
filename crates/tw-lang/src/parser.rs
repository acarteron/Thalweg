//! A recursive-descent parser for the rules DSL. Produces a [`Program<Parsed>`] (names still
//! text) from the token stream; [`super::resolve`](fn@super::resolve) binds the names
//! afterwards. No external crate, no parser generator. Keywords are not reserved: multi-word
//! phrases ("over the last", "above population quantile") are matched here against the word
//! stream, and a marker named after a keyword still parses because the parser disambiguates by
//! lookahead.

use super::ast::*;
use super::lexer::{Tok, Token, lex};

/// A parse failure with the offending source line.
#[derive(Clone, Debug)]
pub struct ParseError {
    pub msg: String,
    pub line: usize,
}

impl core::fmt::Display for ParseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "parse error (line {}): {}", self.line, self.msg)
    }
}

/// Parses DSL source into an unresolved [`Program`].
pub fn parse(src: &str) -> Result<Program<Parsed>, ParseError> {
    let toks = lex(src).map_err(|e| ParseError {
        msg: e.msg,
        line: e.line,
    })?;
    let mut p = Parser {
        toks,
        pos: 0,
        timebase: Timebase::default(),
        depth: 0,
    };
    p.program()
}

/// How deep an expression may nest: every bracket (`(` / `{`), every `no` prefix, every temporal
/// infix of a chain and every leaf counts one level. Rule text is untrusted (hosts hand it over at
/// runtime, WASM runs it on a ~1 MB stack), and parsing, resolving, evaluating and dropping the tree
/// all recurse along it, so the bound is enforced here, once, for all of them. 64 is far beyond
/// anything written by hand and keeps the worst recursion a few hundred frames deep.
pub const MAX_NESTING: usize = 64;

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// The axis unit declared by `timebase`, applied to every duration as it is parsed. Held on the
    /// parser rather than read back from the program because the scaling happens at the two places
    /// a duration is read, and both are far from the top-level loop.
    timebase: Timebase,
    /// The current nesting level (see [`MAX_NESTING`]), raised by [`Parser::nested`] and by each
    /// operator of a temporal infix chain.
    depth: usize,
}

/// A human time unit an author may write a duration in. Parser-only: it is lowered to axis units
/// as it is read, so nothing downstream ever sees it.
#[derive(Clone, Copy, PartialEq)]
enum TimeUnit {
    Millisecond,
    Second,
    Minute,
    Hour,
    /// One unit of a `timebase units` axis: not time, so it has no ratio to seconds.
    Unit,
}

impl TimeUnit {
    /// Seconds per unit as an exact ratio `(numerator, denominator)`.
    fn seconds_ratio(self) -> (u32, u32) {
        match self {
            TimeUnit::Millisecond => (1, 1000),
            TimeUnit::Second => (1, 1),
            TimeUnit::Minute => (60, 1),
            TimeUnit::Hour => (3600, 1),
            TimeUnit::Unit => (1, 1),
        }
    }

    fn plural(self) -> &'static str {
        match self {
            TimeUnit::Millisecond => "milliseconds",
            TimeUnit::Second => "seconds",
            TimeUnit::Minute => "minutes",
            TimeUnit::Hour => "hours",
            TimeUnit::Unit => "units",
        }
    }
}

/// A parsed operand of a temporal operator, tagged with its SORT so the infix dispatch can enforce
/// well-formedness (e.g. `precedes` needs two events, `overlapping` two states).
enum Operand {
    Ev(EventExpr<Parsed>),
    St(StateExpr<Parsed>),
}

impl Parser {
    fn line(&self) -> usize {
        self.toks
            .get(self.pos)
            .or_else(|| self.toks.last())
            .map(|t| t.line)
            .unwrap_or(0)
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.tok)
    }

    fn peek_word(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Word(w)) => Some(w.as_str()),
            _ => None,
        }
    }

    fn word_at(&self, ahead: usize) -> Option<&str> {
        match self.toks.get(self.pos + ahead).map(|t| &t.tok) {
            Some(Tok::Word(w)) => Some(w.as_str()),
            _ => None,
        }
    }

    fn at_word(&self, w: &str) -> bool {
        self.peek_word() == Some(w)
    }

    fn bump(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).map(|t| t.tok.clone());
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, ParseError> {
        Self::err_at(self.line(), msg)
    }

    /// An error reported at an explicit line: the line of a token already consumed, or of the
    /// start of an operand whose sort is checked only once more of the input has been read.
    fn err_at<T>(line: usize, msg: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError {
            msg: msg.into(),
            line,
        })
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.at_word(w) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, w: &str) -> Result<(), ParseError> {
        if self.eat_word(w) {
            Ok(())
        } else {
            self.err(format!("expected '{w}', found {}", self.describe()))
        }
    }

    fn expect_tok(&mut self, t: Tok, label: &str) -> Result<(), ParseError> {
        if self.peek() == Some(&t) {
            self.pos += 1;
            Ok(())
        } else {
            self.err(format!("expected '{label}', found {}", self.describe()))
        }
    }

    fn describe(&self) -> String {
        match self.peek() {
            Some(Tok::Word(w)) => format!("'{w}'"),
            Some(Tok::Num(n)) => format!("number {n}"),
            Some(Tok::Str(s)) => format!("string \"{s}\""),
            Some(t) => format!("{t:?}"),
            None => "end of input".into(),
        }
    }

    /// Consumes a bare identifier (a name: rule id, group/channel name, marker name).
    fn ident(&mut self) -> Result<String, ParseError> {
        // The line is read BEFORE the bump: the offending token is the one consumed here, not
        // whatever happens to follow it.
        let line = self.line();
        match self.bump() {
            Some(Tok::Word(w)) => Ok(w),
            _ => Self::err_at(line, "expected an identifier"),
        }
    }

    fn number(&mut self) -> Result<f64, ParseError> {
        // The line is read BEFORE the bump: the offending token is the one consumed here, not
        // whatever happens to follow it.
        let line = self.line();
        match self.bump() {
            Some(Tok::Num(n)) => Ok(n),
            _ => Self::err_at(line, "expected a number"),
        }
    }

    fn string(&mut self) -> Result<String, ParseError> {
        // The line is read BEFORE the bump: the offending token is the one consumed here, not
        // whatever happens to follow it.
        let line = self.line();
        match self.bump() {
            Some(Tok::Str(s)) => Ok(s),
            _ => Self::err_at(line, "expected a quoted string"),
        }
    }

    /// Enters one nesting level, refusing past [`MAX_NESTING`].
    fn enter(&mut self) -> Result<(), ParseError> {
        if self.depth >= MAX_NESTING {
            return self.err(format!(
                "expression nested too deeply (more than {MAX_NESTING} levels)"
            ));
        }
        self.depth += 1;
        Ok(())
    }

    /// Runs one recursive production one nesting level down, restoring the level whether `f`
    /// succeeds or fails (a backtracking caller must not inherit a failed attempt's depth). Every
    /// recursion cycle of the grammar passes through [`Parser::operand_primary`] or
    /// [`Parser::atom`], which is where this wraps.
    fn nested<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        self.enter()?;
        let r = f(self);
        self.depth -= 1;
        r
    }

    // ---- top level ----------------------------------------------------------------------

    fn program(&mut self) -> Result<Program<Parsed>, ParseError> {
        let mut prog = Program {
            groups: Vec::new(),
            rules: Vec::new(),
            channels: Vec::new(),
            alert: None,
            bonus_cap: f64::INFINITY,
            timebase: Timebase::default(),
            // A parsed tree still carries its names inline (`Parsed::Marker = String`); the table
            // is the resolver's job, since only it knows the index each name binds to.
            marker_names: Vec::new(),
            marker_values: Vec::new(),
        };
        let mut timebase_declared = false;
        // The singleton directives: a second declaration used to overwrite the first in silence,
        // so which value a pack ran with depended on reading it to the end. Rejected like a second
        // `timebase`.
        let mut bonus_cap_declared = false;
        while self.peek().is_some() {
            match self.peek_word() {
                Some("group") => prog.groups.push(self.group()?),
                Some("rule") => prog.rules.push(self.rule()?),
                Some("channel") => prog.channels.push(self.channel()?),
                Some("alert") => {
                    if prog.alert.is_some() {
                        return self.err("alert is declared twice");
                    }
                    prog.alert = Some(self.alert()?);
                }
                Some("bonus") => {
                    self.expect_word("bonus")?;
                    self.expect_word("cap")?;
                    if bonus_cap_declared {
                        return self.err("bonus cap is declared twice");
                    }
                    prog.bonus_cap = self.number()?;
                    bonus_cap_declared = true;
                }
                // `timebase <unit>`. Read here rather than pre-scanned so that a MARKER called
                // `timebase` still parses: keywords are not reserved in this grammar, and only the
                // statement position makes this one a directive.
                Some("timebase") if self.word_at(1).is_some() => {
                    self.expect_word("timebase")?;
                    if timebase_declared {
                        return self.err("timebase is declared twice");
                    }
                    // Durations are scaled as they are parsed, so the factor has to be known before
                    // the first one is read. Rejecting a late declaration is what keeps the pack's
                    // meaning independent of the order it happens to be written in.
                    if !prog.rules.is_empty() || !prog.channels.is_empty() || prog.alert.is_some() {
                        return self.err(
                            "timebase must be declared before the first rule, channel or alert",
                        );
                    }
                    prog.timebase = self.timebase_unit()?;
                    self.timebase = prog.timebase;
                    timebase_declared = true;
                }
                _ => {
                    return self.err(format!(
                        "expected a statement (group / rule / channel / alert / bonus cap / \
                         timebase), found {}",
                        self.describe()
                    ));
                }
            }
        }
        Ok(prog)
    }

    /// The unit of the `timebase` directive: what the HOST stamps its events in.
    fn timebase_unit(&mut self) -> Result<Timebase, ParseError> {
        let line = self.line();
        match self.bump() {
            Some(Tok::Word(w)) => match w.as_str() {
                "second" | "seconds" => Ok(Timebase::Seconds),
                "millisecond" | "milliseconds" => Ok(Timebase::Milliseconds),
                "unit" | "units" => Ok(Timebase::Units),
                other => Self::err_at(
                    line,
                    format!(
                        "unknown timebase unit '{other}' (expected seconds / milliseconds / units)"
                    ),
                ),
            },
            _ => Self::err_at(
                line,
                "expected a timebase unit (seconds / milliseconds / units)",
            ),
        }
    }

    /// Converts a duration the author wrote as `n` of a human `unit` into the declared axis units.
    /// The one place the conversion happens, so nothing downstream of the parser knows about units
    /// at all. The scaling is done on the authored value BEFORE any rounding, so `0.5 seconds` under
    /// `timebase milliseconds` is `500`; a result that is not a whole number of axis units (`0.5
    /// seconds` under the default timebase, `500 milliseconds` under seconds), negative, or too
    /// large for the axis is refused rather than truncated or saturated.
    ///
    /// On a `timebase units` axis only `units` is accepted, and kept as written; on a time axis
    /// `units` is refused. Mixing them would give a bound a meaning nobody wrote.
    ///
    /// Errors are reported at `line`, the duration's own line: by the time they are found its
    /// tokens are consumed, and the parser's current line is whatever follows.
    fn to_units(&self, n: f64, unit: TimeUnit, line: usize) -> Result<u32, ParseError> {
        // Axis units per authored unit, as the exact ratio `num / den`.
        let (num, den) = match (self.timebase.units_per_second(), unit == TimeUnit::Unit) {
            (None, true) => (1.0, 1.0),
            (Some(ups), false) => {
                let (per, div) = unit.seconds_ratio();
                (f64::from(ups) * f64::from(per), f64::from(div))
            }
            (None, false) => {
                return Self::err_at(
                    line,
                    format!(
                        "this pack's timebase is `units`, which is not time: write {n} {} as a \
                         number of units",
                        unit.plural()
                    ),
                );
            }
            (Some(_), true) => {
                return Self::err_at(
                    line,
                    format!(
                        "{n} units: `units` needs `timebase units` at the top of the pack (this \
                         axis is time, write seconds / milliseconds / minutes / hours)"
                    ),
                );
            }
        };
        let units = n * num / den;
        let whole = units.round();
        if !units.is_finite() || whole > f64::from(u32::MAX) {
            return Self::err_at(
                line,
                format!(
                    "duration of {n} {} overflows the declared timebase",
                    unit.plural()
                ),
            );
        }
        // `whole` axis units, written back in the authored unit, must be the number the author
        // wrote. The lexer reads a decimal to its nearest f64 and this division is correctly rounded
        // (its operands are exact integers below 2^53), so the two agree exactly when the authored
        // value IS that many whole units, up to what an f64 can tell apart: `1.1 seconds` under
        // milliseconds passes (1100 / 1000 reads back as 1.1) although it scaled to
        // 1100.0000000000002, and a fraction never does, however large the whole part
        // (`600000000.5 seconds`) or small the fraction (`0.0000000001 seconds`). A tolerance
        // relative to the magnitude let the first round up and the second vanish to zero.
        if units < 0.0 || whole * den / num != n {
            return Self::err_at(
                line,
                format!(
                    "duration of {n} {} is not a whole number of the declared timebase unit ({})",
                    unit.plural(),
                    self.timebase.suffix()
                ),
            );
        }
        Ok(whole as u32)
    }

    /// A count that must be a whole, non-negative number (`over the last N events`, `N days`):
    /// `2.9 events` is a typo, not two events. Reported at `line`, the count's own line, since its
    /// tokens are consumed by the time it is checked.
    fn whole_count(n: f64, line: usize) -> Result<u32, ParseError> {
        if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX) {
            Ok(n as u32)
        } else {
            Self::err_at(line, format!("expected a whole count, found {n}"))
        }
    }

    /// The ONE table of human time units, shared by operator bounds, state durations and windows.
    fn time_unit(w: &str) -> Option<TimeUnit> {
        match w {
            "millisecond" | "milliseconds" => Some(TimeUnit::Millisecond),
            "second" | "seconds" => Some(TimeUnit::Second),
            "minute" | "minutes" => Some(TimeUnit::Minute),
            "hour" | "hours" => Some(TimeUnit::Hour),
            "unit" | "units" => Some(TimeUnit::Unit),
            _ => None,
        }
    }

    fn group(&mut self) -> Result<Group, ParseError> {
        self.expect_word("group")?;
        let name = self.ident()?;
        self.expect_tok(Tok::Eq, "=")?;
        if self.at_selector() {
            // `group fleet = drone(any) hull`: the members are the slots the selector matches.
            let line = self.line();
            let mut selector = self.selector()?;
            if let Some(filter) = &selector.filter {
                return Self::err_at(
                    line,
                    format!(
                        "group '{name}': 'where {filter}' changes from tick to tick, and a group \
                         names a fixed slot set: declare the group without the filter, or put the \
                         filter in the rule ('{}(any where {filter}) ...')",
                        selector.kind
                    ),
                );
            }
            if selector.pick == Pick::None {
                return Self::err_at(
                    line,
                    format!(
                        "group '{name}': '{selector}' selects no entity; a group names the slots \
                         of 'any' / 'all' / an entity / an attribute"
                    ),
                );
            }
            // The marker is optional (a kind with one marker); a following statement is not one.
            if self.peek_word().is_some() && !self.at_statement() {
                selector.marker = Some(self.ident()?);
            }
            return Ok(Group {
                name,
                members: Vec::new(),
                selector: Some(selector),
            });
        }
        self.expect_tok(Tok::LBracket, "[")?;
        let mut members = vec![self.ident()?];
        while self.peek() == Some(&Tok::Comma) {
            self.pos += 1;
            members.push(self.ident()?);
        }
        self.expect_tok(Tok::RBracket, "]")?;
        Ok(Group {
            name,
            members,
            selector: None,
        })
    }

    /// Does a top-level statement start here? The same lookahead [`Parser::program`] dispatches
    /// on, so a word that only LOOKS like a keyword (a marker called `rule`) is not mistaken for
    /// one: `rule <id> :`, `group <id> =`, `channel <id> :`, `alert =`, `bonus cap`, `timebase
    /// <unit>`.
    fn at_statement(&self) -> bool {
        let tok = |i: usize| self.toks.get(self.pos + i).map(|t| &t.tok);
        match self.peek_word() {
            Some("rule" | "channel") => self.word_at(1).is_some() && tok(2) == Some(&Tok::Colon),
            Some("group") => self.word_at(1).is_some() && tok(2) == Some(&Tok::Eq),
            Some("alert") => tok(1) == Some(&Tok::Eq),
            Some("bonus") => self.word_at(1) == Some("cap"),
            Some("timebase") => self.word_at(1).is_some(),
            _ => false,
        }
    }

    /// Is a selector `<kind>(` next: a word immediately followed by `(`? Nowhere else in the
    /// grammar does a name precede a parenthesis, so no existing pack reads differently.
    fn at_selector(&self) -> bool {
        self.peek_word().is_some()
            && self.toks.get(self.pos + 1).map(|t| &t.tok) == Some(&Tok::LParen)
    }

    /// `<kind> ( any | all | none | <entity> | <attribute> <value> [ where <filter> ] )`, without
    /// the marker (the caller reads it, since what may follow differs between a predicate and a
    /// group).
    fn selector(&mut self) -> Result<Selector, ParseError> {
        let kind = self.ident()?;
        self.expect_tok(Tok::LParen, "(")?;
        let line = self.line();
        let first = match self.bump() {
            Some(Tok::Word(w)) => w,
            _ => {
                return Self::err_at(
                    line,
                    format!(
                        "expected a selector inside '{kind}(...)': any / all / none / an entity \
                         name / an attribute and its value"
                    ),
                );
            }
        };
        let pick = match first.as_str() {
            "any" => Pick::Any,
            "all" => Pick::All,
            "none" => Pick::None,
            // `where` after an entity name opens the filter, unless it closes the parenthesis:
            // then it is the value of an attribute (`drone(role where)`).
            _ if self.at_filter() => Pick::Entity(first),
            _ => match self.peek_word() {
                Some(_) => Pick::Attribute {
                    name: first,
                    value: self.ident()?,
                },
                None => Pick::Entity(first),
            },
        };
        let filter = if self.eat_word("where") {
            Some(self.filter()?)
        } else {
            None
        };
        self.expect_tok(Tok::RParen, ")")?;
        Ok(Selector {
            kind,
            pick,
            marker: None,
            filter,
        })
    }

    /// Is `where <filter>` next inside a selector's parentheses?
    fn at_filter(&self) -> bool {
        self.at_word("where") && self.toks.get(self.pos + 1).map(|t| &t.tok) != Some(&Tok::RParen)
    }

    /// `<filter> { or <filter> }`: the `where` clause of a selector, a boolean test on the markers
    /// of one entity. `and` binds tighter than `or`, `not` tighter than both, and parentheses
    /// group, as in a level condition; nothing else of the condition language (windows, groups,
    /// selectors, events) belongs here, since the filter is evaluated per entity on one tick.
    fn filter(&mut self) -> Result<Filter, ParseError> {
        let mut items = vec![self.filter_conjunction()?];
        while self.eat_word("or") {
            items.push(self.filter_conjunction()?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Filter::Any(items)
        })
    }

    fn filter_conjunction(&mut self) -> Result<Filter, ParseError> {
        let mut items = vec![self.filter_term()?];
        while self.eat_word("and") {
            items.push(self.filter_term()?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Filter::All(items)
        })
    }

    fn filter_term(&mut self) -> Result<Filter, ParseError> {
        if self.eat_word("not") {
            return Ok(Filter::Not(Box::new(self.nested(Self::filter_term)?)));
        }
        self.nested(Self::filter_atom)
    }

    /// `( <filter> )` or `<marker> is <value> | high | strong | above N | below N`.
    fn filter_atom(&mut self) -> Result<Filter, ParseError> {
        if self.peek() == Some(&Tok::LParen) {
            self.pos += 1;
            let f = self.filter()?;
            self.expect_tok(Tok::RParen, ")")?;
            return Ok(f);
        }
        if self.peek_word().is_none() {
            return self.err(format!(
                "expected a filter after 'where' (<marker> is <value> / <marker> high / strong / \
                 above N / below N), found {}",
                self.describe()
            ));
        }
        let marker = self.ident()?;
        let test = if self.eat_word("high") {
            Test::Cmp(Comparator::High)
        } else if self.eat_word("strong") {
            Test::Cmp(Comparator::Strong)
        } else if self.eat_word("is") {
            let line = self.line();
            match self.bump() {
                Some(Tok::Word(value)) => Test::Is(value),
                _ => return Self::err_at(line, format!("expected a value after '{marker} is'")),
            }
        } else if self.eat_word("above") {
            if self.at_word("population") {
                return self.err(format!(
                    "'above population quantile' does not apply to a filter ('{marker}'): a \
                     filter tests one entity's own value"
                ));
            }
            Test::Cmp(Comparator::Above(self.number()?))
        } else if self.eat_word("below") {
            Test::Cmp(Comparator::Below(self.number()?))
        } else {
            return self.err(format!(
                "expected a test (high / strong / above N / below N / is <value>) after '{marker}' in a \
                 filter, found {}",
                self.describe()
            ));
        };
        Ok(Filter::Test { marker, test })
    }

    /// The words that start a test after a marker. After a selector they also end the optional
    /// marker name: `drone(any) is engaged` is the one-marker shorthand, not a marker called `is`.
    fn at_test(&self) -> bool {
        matches!(
            self.peek_word(),
            Some("high" | "strong" | "above" | "below" | "is")
        )
    }

    /// `<kind>(<pick>) [<marker>] <test>`: a selector predicate.
    fn selector_predicate(&mut self) -> Result<Predicate<Parsed>, ParseError> {
        let mut selector = self.selector()?;
        if self.peek_word().is_some() && !self.at_test() {
            selector.marker = Some(self.ident()?);
        }
        let test = if self.eat_word("high") {
            Test::Cmp(Comparator::High)
        } else if self.eat_word("strong") {
            Test::Cmp(Comparator::Strong)
        } else if self.eat_word("is") {
            let line = self.line();
            match self.bump() {
                Some(Tok::Word(value)) => Test::Is(value),
                _ => return Self::err_at(line, format!("expected a value after '{selector} is'")),
            }
        } else if self.eat_word("above") {
            if self.at_word("population") {
                return self.err(format!(
                    "'above population quantile' does not apply to a selector ('{selector}'): \
                     name the slot instead"
                ));
            }
            Test::Cmp(Comparator::Above(self.number()?))
        } else if self.eat_word("below") {
            Test::Cmp(Comparator::Below(self.number()?))
        } else {
            return self.err(format!(
                "expected a comparator (high / strong / above N / below N / is <value>) after '{selector}', \
                 found {}",
                self.describe()
            ));
        };
        Ok(Predicate::Select { selector, test })
    }

    fn rule(&mut self) -> Result<Rule<Parsed>, ParseError> {
        self.expect_word("rule")?;
        let id = self.ident()?;
        self.expect_tok(Tok::Colon, ":")?;
        self.expect_word("when")?;
        let when = self.trigger()?;
        self.expect_word("then")?;
        let then = self.effect()?;
        let hold = if self.at_word("for") {
            self.pos += 1;
            if matches!(when, Trigger::Level(_)) {
                return self.err(
                    "'for <duration>' holds the effect of an EVENT rule; a level rule already \
                     fires for as long as its condition holds",
                );
            }
            let units = self.secs()?;
            if units == 0 {
                return self.err("'for <duration>' must be above 0");
            }
            Some(units)
        } else {
            None
        };
        self.expect_word("because")?;
        let because = self.string()?;
        Ok(Rule {
            id,
            when,
            then,
            hold,
            because,
        })
    }

    fn channel(&mut self) -> Result<Channel<Parsed>, ParseError> {
        self.expect_word("channel")?;
        let id = self.ident()?;
        self.expect_tok(Tok::Colon, ":")?;
        self.expect_word("weights")?;
        self.expect_tok(Tok::LBrace, "{")?;
        let mut weights = Vec::new();
        loop {
            let m = self.ident()?;
            let w = self.number()?;
            weights.push((m, w));
            if self.peek() == Some(&Tok::Comma) {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_tok(Tok::RBrace, "}")?;
        self.expect_word("actionable")?;
        self.expect_word("when")?;
        let actionable = self.condition()?;
        Ok(Channel {
            id,
            weights,
            actionable,
        })
    }

    fn alert(&mut self) -> Result<Alert, ParseError> {
        self.expect_word("alert")?;
        self.expect_tok(Tok::Eq, "=")?;
        let mut channels = vec![self.ident()?];
        while self.eat_word("or") {
            channels.push(self.ident()?);
        }
        let present_separately = if self.at_word("present") {
            self.pos += 1;
            self.expect_word("separately")?;
            true
        } else {
            false
        };
        Ok(Alert {
            channels,
            present_separately,
        })
    }

    fn effect(&mut self) -> Result<Effect, ParseError> {
        if self.eat_word("add") {
            let n = self.number()?;
            self.expect_word("points")?;
            Ok(Effect::Add(n))
        } else if self.eat_word("dampen") {
            self.expect_word("by")?;
            Ok(Effect::Dampen(self.number()?))
        } else if self.eat_word("flag") {
            self.expect_word("on")?;
            Ok(Effect::Flag(self.ident()?))
        } else if self.eat_word("set") {
            let name = self.ident()?;
            self.expect_word("to")?;
            // The one signed position: a directive's value means whatever the host says, so an
            // offset or a delta may be negative. Every other number (points, dampen factor,
            // counts, spans, thresholds) is a magnitude, and a `-` there stays a parse error.
            let negative = self.peek() == Some(&Tok::Minus);
            if negative {
                self.pos += 1;
            }
            let value = self.number()?;
            Ok(Effect::Set {
                name,
                value: if negative { -value } else { value },
            })
        } else {
            self.err(format!(
                "expected an effect (add / dampen by / flag on / set .. to), found {}",
                self.describe()
            ))
        }
    }

    // ---- conditions ---------------------------------------------------------------------

    /// A rule's `when`: a Maloya EVENT (built with the temporal operators) or a LEVEL condition
    /// (the classic trigger, fires while it holds). We parse LEVEL-FIRST so classic packs (which
    /// combine parenthesised conditions with `and`/`or`) are unaffected: only an event keyword at
    /// the start (`becomes` / `{`) or a temporal infix after the condition selects the event layer.
    ///
    /// A leading `(` is the one ambiguous start: it opens a parenthesised level condition as often
    /// as a parenthesised event (`(becomes a high) during b high`). It is read as an operand first
    /// and kept only if that yields an EVENT; otherwise the input is re-read as a level condition,
    /// so every classic pack parses exactly as before. This backtracks once, at the top of a
    /// trigger, so the cost stays linear.
    fn trigger(&mut self) -> Result<Trigger<Parsed>, ParseError> {
        let start = self.line();
        // Event-led: `becomes ...`, `no ... during ...`, `{ ... }`.
        if self.at_word("becomes") || self.at_absence() || self.peek() == Some(&Tok::LBrace) {
            let op = self.operand()?;
            return Ok(Trigger::Event(Self::as_event(op, start)?));
        }
        if self.peek() == Some(&Tok::LParen) {
            let from = self.pos;
            let as_operand = self.operand();
            let reached = self.pos;
            match as_operand {
                Ok(Operand::Ev(event)) => return Ok(Trigger::Event(event)),
                Ok(Operand::St(_)) => self.pos = from,
                Err(e) => {
                    self.pos = from;
                    // Both readings failed: report the one that got further into the input, which
                    // is the one the author was writing.
                    return self
                        .level_trigger(start)
                        .map_err(|level| if reached > self.pos { e } else { level });
                }
            }
        }
        self.level_trigger(start)
    }

    /// A level condition, which may be the STATE left operand of a temporal operator.
    fn level_trigger(&mut self, start: usize) -> Result<Trigger<Parsed>, ParseError> {
        let cond = self.condition()?;
        let duration = self.duration_filter()?;
        if self.at_temporal_infix() {
            let seed = Operand::St(StateExpr { cond, duration });
            let op = self.operand_infix(seed, start)?;
            return Ok(Trigger::Event(Self::as_event(op, start)?));
        }
        if duration.is_some() {
            return self.err(
                "a duration-filtered state must feed a temporal operator (e.g. 'occurs while', 'overlapping')",
            );
        }
        Ok(Trigger::Level(cond))
    }

    /// Is the next token a temporal infix operator keyword?
    fn at_temporal_infix(&self) -> bool {
        matches!(
            self.peek_word(),
            Some("precedes" | "during" | "overlapping" | "occurs")
        )
    }

    /// Is the next token the absence prefix `no` LEADING an event (`no becomes ...`, `no { ... }`,
    /// `no ( ... )`)? The lookahead keeps `no` unreserved: a marker literally named `no` still
    /// parses as an ordinary level predicate (`no high`), since that is not followed by an event.
    fn at_absence(&self) -> bool {
        self.absence_at(self.pos)
    }

    /// [`Self::at_absence`] at an arbitrary token index.
    fn absence_at(&self, i: usize) -> bool {
        let tok = |i: usize| self.toks.get(i).map(|t| &t.tok);
        matches!(tok(i), Some(Tok::Word(w)) if w == "no")
            && (matches!(tok(i + 1), Some(Tok::Word(w)) if w == "becomes")
                || matches!(tok(i + 1), Some(Tok::LBrace | Tok::LParen)))
    }

    /// An OPERAND (event or state) followed by any temporal infix operators.
    fn operand(&mut self) -> Result<Operand, ParseError> {
        let start = self.line();
        let primary = self.operand_primary()?;
        self.operand_infix(primary, start)
    }

    /// The temporal infix loop (left-associative), seeded with an already-parsed left operand. The
    /// sorts constrain each operator: `precedes` (event, event), `during` (event, state),
    /// `overlapping` (state, state), `occurs while` (event-or-state, state). `start` is the line the
    /// left operand began on, where a sort error in it is reported.
    ///
    /// The loop does not recurse, but each operator wraps `lhs` one level deeper in the tree, so it
    /// counts as a nesting level until the chain ends: a long chain is as deep as a long bracket.
    /// The level is restored on every exit, errors included, so a caller that backtracks over a
    /// failed attempt resumes at the depth it started from.
    fn operand_infix(&mut self, lhs: Operand, start: usize) -> Result<Operand, ParseError> {
        let outer = self.depth;
        let r = self.operand_infix_chain(lhs, start);
        self.depth = outer;
        r
    }

    fn operand_infix_chain(
        &mut self,
        mut lhs: Operand,
        start: usize,
    ) -> Result<Operand, ParseError> {
        loop {
            if self.at_temporal_infix() {
                self.enter()?;
            }
            if self.eat_word("precedes") {
                let bound = self.bound("by")?; // `within t` | `by t`
                let first = Self::as_event(lhs, start)?;
                let at = self.line();
                let rhs = self.operand_primary()?;
                let then = Self::as_event(rhs, at)?;
                lhs = Operand::Ev(EventExpr::Precedes {
                    first: Box::new(first),
                    then: Box::new(then),
                    bound,
                });
            } else if self.eat_word("during") {
                let event = Self::as_event(lhs, start)?;
                let at = self.line();
                let rhs = self.operand_primary()?;
                let state = Self::as_state(rhs, at)?;
                lhs = Operand::Ev(EventExpr::During {
                    event: Box::new(event),
                    state,
                });
            } else if self.eat_word("overlapping") {
                let bound = self.bound("for")?; // `within t` | `for t`
                let first = Self::as_state(lhs, start)?;
                let at = self.line();
                let rhs = self.operand_primary()?;
                let second = Self::as_state(rhs, at)?;
                lhs = Operand::Ev(EventExpr::Overlapping {
                    first,
                    second,
                    bound,
                });
            } else if self.eat_word("occurs") {
                let at_bound = self.line();
                let bound = self.bound("for")?; // `within t` | `for t`, before `while`
                self.expect_word("while")?;
                let at = self.line();
                let rhs = self.operand_primary()?;
                let state = Self::as_state(rhs, at)?;
                lhs = match lhs {
                    Operand::Ev(event) => {
                        // The bound measures the overlap of two STATES; an event is an instant
                        // and has no length to bound. Refused rather than dropped in silence.
                        if bound.is_some() {
                            return Self::err_at(
                                at_bound,
                                "a bound on 'occurs while' ('within <t>' / 'for <t>') applies \
                                 only to the state form, '<state> occurs <bound> while <state>': \
                                 an event has no length to bound, so '<event> occurs while \
                                 <state>' takes none",
                            );
                        }
                        Operand::Ev(EventExpr::Occurs {
                            event: Box::new(event),
                            state,
                            run: 0,
                        })
                    }
                    Operand::St(first) => Operand::Ev(EventExpr::OccursState {
                        first,
                        second: state,
                        bound,
                    }),
                };
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    /// A primary operand: an absence (`no <event> during <state>`), a parenthesised operand, an
    /// `{ or / and }` event group, a `becomes <state>` event, or a bare state (level condition +
    /// optional duration filter).
    fn operand_primary(&mut self) -> Result<Operand, ParseError> {
        self.nested(Self::operand_primary_inner)
    }

    fn operand_primary_inner(&mut self) -> Result<Operand, ParseError> {
        if self.at_absence() {
            self.pos += 1; // `no`
            let at = self.line();
            let inner = self.operand_primary()?;
            let event = Self::as_event(inner, at)?;
            self.expect_word("during")?;
            let at = self.line();
            let rhs = self.operand_primary()?;
            let state = Self::as_state(rhs, at)?;
            return Ok(Operand::Ev(EventExpr::Absent {
                event: Box::new(event),
                state,
                run: 0,
            }));
        }
        if self.peek() == Some(&Tok::LParen) {
            self.pos += 1;
            let inner = self.operand()?;
            self.expect_tok(Tok::RParen, ")")?;
            // `(<condition>) for at least t`: the filter is the state's, as it is without the
            // parentheses (`state = condition [duration]`, and a condition may be bracketed).
            if let Operand::St(mut state) = inner {
                let at = self.line();
                if let Some(duration) = self.duration_filter()? {
                    if state.duration.is_some() {
                        return Self::err_at(
                            at,
                            "a state takes one duration filter ('for at least <t>' / 'less than \
                             <t>'), and this one already has its own inside the parentheses",
                        );
                    }
                    state.duration = Some(duration);
                }
                return Ok(Operand::St(state));
            }
            return Ok(inner);
        }
        if self.peek() == Some(&Tok::LBrace) {
            return Ok(Operand::Ev(self.event_group()?));
        }
        if self.eat_word("becomes") {
            // `becomes <kind>(..) ..` with the selector as the WHOLE state is an event over the
            // entities (one edge each); anything else, `becomes ( <selector> .. )` included, is
            // the edge of the state as written.
            let direct = self.at_selector();
            let state = self.state()?;
            if direct && let Condition::Pred(Predicate::Select { selector, test }) = state.cond {
                return Ok(Operand::Ev(EventExpr::BecomesSelected {
                    selector,
                    test,
                    duration: state.duration,
                }));
            }
            return Ok(Operand::Ev(EventExpr::Becomes(state)));
        }
        Ok(Operand::St(self.state()?))
    }

    /// `{ <event> ( or <event> )* }` or `{ <event> ( and <event> )* }`.
    fn event_group(&mut self) -> Result<EventExpr<Parsed>, ParseError> {
        self.expect_tok(Tok::LBrace, "{")?;
        let at = self.line();
        let first = self.operand()?;
        let mut items = vec![Self::as_event(first, at)?];
        let and = if self.at_word("or") {
            false
        } else if self.at_word("and") {
            true
        } else {
            // A single-element group is just that event.
            self.expect_tok(Tok::RBrace, "}")?;
            return Ok(items.pop().unwrap());
        };
        let sep = if and { "and" } else { "or" };
        while self.eat_word(sep) {
            let at = self.line();
            let item = self.operand()?;
            items.push(Self::as_event(item, at)?);
        }
        self.expect_tok(Tok::RBrace, "}")?;
        Ok(if and {
            EventExpr::And(items)
        } else {
            EventExpr::Or(items)
        })
    }

    /// Requires an operand to be an EVENT (sort check). The check runs only once the operand (and
    /// often the operator after it) has been read, so the error is reported at `line`, where the
    /// operand started, rather than at the parser's current position.
    fn as_event(op: Operand, line: usize) -> Result<EventExpr<Parsed>, ParseError> {
        match op {
            Operand::Ev(e) => Ok(e),
            Operand::St(_) => Self::err_at(
                line,
                "expected an event here (e.g. 'becomes <state>'), found a state",
            ),
        }
    }

    /// Requires an operand to be a STATE (sort check), reported at `line` like [`Self::as_event`].
    fn as_state(op: Operand, line: usize) -> Result<StateExpr<Parsed>, ParseError> {
        match op {
            Operand::St(s) => Ok(s),
            Operand::Ev(_) => Self::err_at(
                line,
                "expected a state here (e.g. '<marker> high'), found an event",
            ),
        }
    }

    /// An optional operator bound: `within <t>` (upper, [`Bound::Within`]) or `<lower_kw> <t>`
    /// (lower, [`Bound::AtLeast`]) - `lower_kw` is `by` for precedes, `for` for overlapping/occurs.
    fn bound(&mut self, lower_kw: &str) -> Result<Option<Bound>, ParseError> {
        if self.eat_word("within") {
            Ok(Some(Bound::Within(self.secs()?)))
        } else if self.eat_word(lower_kw) {
            Ok(Some(Bound::AtLeast(self.secs()?)))
        } else {
            Ok(None)
        }
    }

    /// A duration written in human units, returned in the pack's timebase units:
    /// `<n> ( millisecond[s] | second[s] | minute[s] | hour[s] )`.
    fn secs(&mut self) -> Result<u32, ParseError> {
        let n = self.number()?;
        // The line is read BEFORE the bump: the unit is the offending token, and what follows it
        // may sit on the next line.
        let line = self.line();
        match self.bump() {
            Some(Tok::Word(w)) => match Self::time_unit(&w) {
                Some(unit) => self.to_units(n, unit, line),
                None => Self::err_at(line, format!("unknown duration unit '{w}'")),
            },
            _ => Self::err_at(
                line,
                "expected a duration unit (milliseconds / seconds / minutes / hours, or units \
                 under `timebase units`)",
            ),
        }
    }

    fn state(&mut self) -> Result<StateExpr<Parsed>, ParseError> {
        let cond = self.condition()?;
        let duration = self.duration_filter()?;
        Ok(StateExpr { cond, duration })
    }

    /// An optional state duration filter: `for at least <t>` / `less than <t>`.
    fn duration_filter(&mut self) -> Result<Option<Duration>, ParseError> {
        if self.at_word("for") && self.word_at(1) == Some("at") {
            self.pos += 2; // `for` `at`
            self.expect_word("least")?;
            Ok(Some(Duration::AtLeast(self.secs()?)))
        } else if self.at_word("less") {
            self.pos += 1;
            self.expect_word("than")?;
            Ok(Some(Duration::LessThan(self.secs()?)))
        } else {
            Ok(None)
        }
    }

    fn condition(&mut self) -> Result<Condition<Parsed>, ParseError> {
        self.disjunction()
    }

    /// A level `or`/`and` connector is only consumed if what follows is another LEVEL operand, not
    /// the start of an EVENT (`becomes` / `{` / an absence `no <event>`, each possibly behind
    /// opening parentheses). This lets an event group `{ becomes a or no becomes b during c }` keep
    /// its separators instead of the inner state's condition swallowing them. A level operand
    /// never starts with a temporal keyword, so classic packs are unaffected: `or (a high)` is
    /// still a level disjunct, since nothing behind its parenthesis leads an event.
    fn next_starts_event(&self) -> bool {
        let mut i = self.pos + 1;
        while self.toks.get(i).map(|t| &t.tok) == Some(&Tok::LParen) {
            i += 1;
        }
        match self.toks.get(i).map(|t| &t.tok) {
            Some(Tok::Word(w)) if w == "becomes" => true,
            Some(Tok::LBrace) => true,
            _ => self.absence_at(i),
        }
    }

    fn disjunction(&mut self) -> Result<Condition<Parsed>, ParseError> {
        let mut items = vec![self.conjunction()?];
        while self.at_word("or") && !self.next_starts_event() {
            self.pos += 1;
            items.push(self.conjunction()?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Condition::Any(items)
        })
    }

    fn conjunction(&mut self) -> Result<Condition<Parsed>, ParseError> {
        let mut items = vec![self.term()?];
        while self.at_word("and") && !self.next_starts_event() {
            self.pos += 1;
            items.push(self.term()?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Condition::All(items)
        })
    }

    fn term(&mut self) -> Result<Condition<Parsed>, ParseError> {
        let negated = self.eat_word("not");
        let atom = self.atom()?;
        let mut cond = if negated {
            Condition::Not(Box::new(atom))
        } else {
            atom
        };
        if let Some((span, quantifier)) = self.window()? {
            cond = Condition::Windowed {
                inner: Box::new(cond),
                span,
                quantifier,
            };
        }
        Ok(cond)
    }

    /// `[at least once] over the last N <unit>` | `sustained over N days` | (none).
    ///
    /// The `at least once` prefix reads as English and cannot collide with the state duration
    /// filter `for at least <t>`: that one needs a leading `for`, this one is a bare `at`.
    fn window(&mut self) -> Result<Option<(Span, WindowQuantifier)>, ParseError> {
        let existential = self.at_word("at")
            && self.word_at(1) == Some("least")
            && self.word_at(2) == Some("once");
        if existential {
            self.pos += 3; // `at` `least` `once`
            // A prefix with nothing to quantify is a typo, not an empty window: say so here rather
            // than silently dropping three consumed words and evaluating the bare condition.
            if !self.at_word("over") {
                return self.err(format!(
                    "expected 'over the last N ...' after 'at least once', found {}",
                    self.describe()
                ));
            }
        }
        let quantifier = if existential {
            WindowQuantifier::AtLeastOnce
        } else {
            WindowQuantifier::Each
        };
        if self.eat_word("over") {
            self.expect_word("the")?;
            self.expect_word("last")?;
            let n = self.number()?;
            self.unit(n).map(|span| Some((span, quantifier)))
        } else if self.at_word("sustained") {
            self.pos += 1;
            self.expect_word("over")?;
            let line = self.line();
            let n = self.number()?;
            let n = Self::whole_count(n, line)?;
            self.expect_word("days")?;
            // `sustained` says universal in its own name; the existential prefix is caught above
            // before it can reach here.
            Ok(Some((Span::Days(n), WindowQuantifier::Each)))
        } else {
            Ok(None)
        }
    }

    /// The unit of a window span. Counts (`events`, `days`) must be whole; time units share the
    /// bound table, so a window accepts exactly the durations a bound does.
    fn unit(&mut self, n: f64) -> Result<Span, ParseError> {
        // The line is read BEFORE the bump, as in `secs`.
        let line = self.line();
        match self.bump() {
            Some(Tok::Word(w)) => match w.as_str() {
                "event" | "events" => Ok(Span::Events(Self::whole_count(n, line)?)),
                "day" | "days" => Ok(Span::Days(Self::whole_count(n, line)?)),
                other => match Self::time_unit(other) {
                    Some(unit) => Ok(Span::Units(self.to_units(n, unit, line)?)),
                    None => Self::err_at(line, format!("unknown time unit '{other}'")),
                },
            },
            _ => Self::err_at(
                line,
                "expected a time unit (events / days / hours / minutes / seconds / milliseconds)",
            ),
        }
    }

    fn atom(&mut self) -> Result<Condition<Parsed>, ParseError> {
        self.nested(Self::atom_inner)
    }

    fn atom_inner(&mut self) -> Result<Condition<Parsed>, ParseError> {
        if self.peek() == Some(&Tok::LParen) {
            self.pos += 1;
            let c = self.condition()?;
            self.expect_tok(Tok::RParen, ")")?;
            Ok(c)
        } else {
            Ok(Condition::Pred(self.predicate()?))
        }
    }

    /// `any of <g> is <word>` and its siblings: `high` keeps the historical magnitude test, any
    /// other word is a categorical value (whether the group is categorical is the resolver's call).
    fn group_predicate(
        &mut self,
        verb: &str,
        quant: Quantifier,
        high: fn(String) -> Predicate<Parsed>,
    ) -> Result<Predicate<Parsed>, ParseError> {
        self.expect_word("of")?;
        let g = self.ident()?;
        self.expect_word(verb)?;
        if self.peek_word().is_none() {
            return self.err(format!(
                "expected 'high' or a value after '{verb}', found {}",
                self.describe()
            ));
        }
        let word = self.ident()?;
        Ok(if word == "high" {
            high(g)
        } else {
            Predicate::Quantified {
                quant,
                members: g,
                test: Test::Is(word),
            }
        })
    }

    fn predicate(&mut self) -> Result<Predicate<Parsed>, ParseError> {
        // Group aggregators.
        if self.eat_word("any") {
            return self.group_predicate("is", Quantifier::Any, Predicate::AnyHigh);
        }
        if self.eat_word("all") {
            return self.group_predicate("are", Quantifier::All, Predicate::AllHigh);
        }
        if self.eat_word("none") {
            return self.group_predicate("is", Quantifier::None, Predicate::NoneHigh);
        }
        // A selector, `<kind>(..)`: checked before the `drift` / `score` forms so a kind may take
        // either name.
        if self.at_selector() {
            return self.selector_predicate();
        }
        // `drift rising` (disambiguated from the marker `drift <comparator>` by lookahead).
        if self.at_word("drift") && self.word_at(1) == Some("rising") {
            self.pos += 2;
            return Ok(Predicate::DriftRising);
        }
        // `score >= N` / `score above population quantile Q` (a channel's banded score).
        if self.at_word("score") {
            self.pos += 1;
            if self.peek() == Some(&Tok::Ge) {
                self.pos += 1;
                return Ok(Predicate::ScoreAtLeast(self.number()?));
            }
            if self.eat_word("above") {
                self.expect_word("population")?;
                self.expect_word("quantile")?;
                return Ok(Predicate::ScoreAbovePopQuantile(self.number()?));
            }
            return self.err("expected '>=' or 'above population quantile' after 'score'");
        }
        // A marker predicate.
        let marker = self.ident()?;
        if self.eat_word("high") {
            return Ok(Predicate::Marker {
                marker,
                cmp: Comparator::High,
            });
        }
        if self.eat_word("strong") {
            return Ok(Predicate::Marker {
                marker,
                cmp: Comparator::Strong,
            });
        }
        // `<marker> is <value>`, the categorical test. The group aggregators (`any of g is high`)
        // consumed their own `is` above, so an `is` right after a marker name is always this one;
        // before it existed that position was a parse error, so no existing pack changes meaning.
        // Whether the marker is categorical and the value declared is the resolver's call.
        if self.eat_word("is") {
            let line = self.line();
            return match self.bump() {
                Some(Tok::Word(value)) => Ok(Predicate::Is { marker, value }),
                _ => Self::err_at(line, format!("expected a value after '{marker} is'")),
            };
        }
        if self.eat_word("above") {
            if self.eat_word("population") {
                self.expect_word("quantile")?;
                let q = self.number()?;
                return Ok(Predicate::AbovePopQuantile { marker, q });
            }
            let n = self.number()?;
            return Ok(Predicate::Marker {
                marker,
                cmp: Comparator::Above(n),
            });
        }
        if self.eat_word("below") {
            let n = self.number()?;
            return Ok(Predicate::Marker {
                marker,
                cmp: Comparator::Below(n),
            });
        }
        self.err(format!(
            "expected a comparator (high / strong / above N / below N / is <value>) after marker '{marker}', \
             found {}",
            self.describe()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_simple_rule() {
        let prog = parse(
            "rule acute_loss:\n  when rapid-losses above 0.70\n  then add 9 points\n  because \"why\"\n",
        )
        .unwrap();
        assert_eq!(prog.rules.len(), 1);
        let r = &prog.rules[0];
        assert_eq!(r.id, "acute_loss");
        assert_eq!(r.then, Effect::Add(9.0));
        assert_eq!(r.because, "why");
        match &r.when {
            Trigger::Level(Condition::Pred(Predicate::Marker { marker, cmp })) => {
                assert_eq!(marker, "rapid-losses");
                assert_eq!(*cmp, Comparator::Above(0.70));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_compound_windowed_and_groups() {
        let prog = parse(
            "group level = [frequency, multi-product]\n\
             rule x:\n  when intensity high sustained over 5 days and drift rising\n  then add 8 points\n  because \"y\"\n\
             rule z:\n  when any of level is high and none of trajectory is high\n  then dampen by 0.7\n  because \"w\"\n",
        )
        .unwrap();
        assert_eq!(prog.groups[0].name, "level");
        assert_eq!(prog.rules.len(), 2);
        match &prog.rules[0].when {
            Trigger::Level(Condition::All(items)) => {
                assert!(matches!(
                    items[0],
                    Condition::Windowed {
                        span: Span::Days(5),
                        ..
                    }
                ));
                assert!(matches!(items[1], Condition::Pred(Predicate::DriftRising)));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(prog.rules[1].then, Effect::Dampen(0.7));
    }

    /// The directive effect: a name and a number, and NOT a score effect.
    #[test]
    fn parses_set_directive() {
        let prog = parse(
            "rule pacing:\n  when convoy-intact strong\n  then set wave_delay to 12\n  because \"lull\"\n",
        )
        .unwrap();
        assert_eq!(
            prog.rules[0].then,
            Effect::Set {
                name: "wave_delay".to_string(),
                value: 12.0
            }
        );
    }

    /// A directive value may be negative; no other number may.
    #[test]
    fn set_accepts_a_negative_value_and_nothing_else_does() {
        let prog = parse(
            "rule pacing:\n  when convoy-intact strong\n  then set wave_delay to -2.5\n  because \"lull\"\n",
        )
        .unwrap();
        assert_eq!(
            prog.rules[0].then,
            Effect::Set {
                name: "wave_delay".to_string(),
                value: -2.5
            }
        );
        for bad in [
            "rule r:\n when a above -0.5\n then add 1 points\n because \"x\"\n",
            "rule r:\n when a high\n then add -5 points\n because \"x\"\n",
            "rule r:\n when a high\n then dampen by -1\n because \"x\"\n",
            "rule r:\n when a high over the last -3 events\n then add 1 points\n because \"x\"\n",
        ] {
            let err = parse(bad).unwrap_err();
            assert!(err.msg.contains("expected a number"), "{bad:?}: {err:?}");
        }
    }

    /// Lexer rejections surface through `parse` with their line, whatever the line ending.
    #[test]
    fn lexer_errors_carry_the_line_for_crlf_and_cr_sources() {
        for src in [
            "rule r:\r\n when a above 0.7then add 1 points\r\n because \"x\"\r\n",
            "rule r:\r when a above 0.7then add 1 points\r because \"x\"\r",
        ] {
            let err = parse(src).unwrap_err();
            assert_eq!(err.line, 2, "{src:?}: {err:?}");
            assert!(err.msg.contains("'0.7'"), "{err:?}");
        }
        let nines = "9".repeat(400);
        let err = parse(&format!(
            "rule r:\n when a high\n then dampen by {nines}\n because \"x\"\n"
        ))
        .unwrap_err();
        assert!(err.msg.contains("out of range"), "{err:?}");
    }

    /// `at least once` flips the window's quantifier and nothing else.
    #[test]
    fn parses_existential_window() {
        let prog = parse(
            "rule seen:\n  when kill-rate high at least once over the last 5 events\n  then flag on recent\n  because \"lately\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Level(Condition::Windowed {
                span, quantifier, ..
            }) => {
                assert_eq!(*span, Span::Events(5));
                assert_eq!(*quantifier, WindowQuantifier::AtLeastOnce);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// The plain window keeps the universal reading it always had - the extension must not move
    /// the default under existing packs.
    #[test]
    fn plain_window_stays_universal() {
        let prog = parse(
            "rule held:\n  when kill-rate high over the last 5 events\n  then add 3 points\n  because \"held\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Level(Condition::Windowed { quantifier, .. }) => {
                assert_eq!(*quantifier, WindowQuantifier::Each);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// A dangling `at least once` is a typo: it must be reported, not silently dropped.
    #[test]
    fn existential_prefix_without_window_is_an_error() {
        let err = parse(
            "rule oops:\n  when kill-rate high at least once\n  then add 1 points\n  because \"?\"\n",
        )
        .unwrap_err();
        assert!(
            format!("{err:?}").contains("at least once"),
            "the error should name the prefix, got {err:?}"
        );
    }

    /// `for at least <t>` (a state duration filter) must still parse: it shares two words with the
    /// new prefix and only the leading `for` tells them apart.
    #[test]
    fn duration_filter_still_parses_next_to_the_new_prefix() {
        let prog = parse(
            "rule sup:\n  when no becomes kill high during under-fire high for at least 2 seconds\n  then dampen by 0.5\n  because \"held down\"\n",
        )
        .unwrap();
        assert_eq!(prog.rules[0].then, Effect::Dampen(0.5));
    }

    #[test]
    fn a_singleton_directive_declared_twice_is_an_error() {
        for (src, what) in [
            (
                "bonus cap 10\nbonus cap 20\n",
                "bonus cap is declared twice",
            ),
            (
                "alert = drift\nalert = exposure present separately\n",
                "alert is declared twice",
            ),
        ] {
            let err = parse(src).unwrap_err();
            assert_eq!(err.msg, what);
            assert_eq!(err.line, 2, "the error points at the second declaration");
        }
    }

    #[test]
    fn parses_channel_alert_and_bonus_cap() {
        let prog = parse(
            "bonus cap 22\n\
             channel drift:\n  weights { rapid-losses 0.6, drift 0.4 }\n  actionable when score >= 45 sustained over 3 days\n\
             alert = drift or exposure present separately\n",
        )
        .unwrap();
        assert_eq!(prog.bonus_cap, 22.0);
        assert_eq!(prog.channels[0].weights.len(), 2);
        let alert = prog.alert.unwrap();
        assert_eq!(alert.channels, vec!["drift", "exposure"]);
        assert!(alert.present_separately);
    }

    /// A pack that says nothing keeps the historical meaning EXACTLY: `2 seconds` is `2`. This is
    /// what lets the directive be added without touching a single existing pack or digest.
    #[test]
    fn an_undeclared_timebase_is_seconds_and_changes_nothing() {
        let prog = parse(
            "rule r:\n  when becomes a high precedes within 2 seconds becomes b high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        assert_eq!(prog.timebase, Timebase::Seconds);
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::Precedes { bound, .. }) => {
                assert_eq!(*bound, Some(Bound::Within(2)))
            }
            other => panic!("expected a precedes: {other:?}"),
        }
    }

    /// Declaring the axis converts the AUTHORED duration into it. The author still writes seconds;
    /// what changes is the number the evaluator compares against the host's timestamps.
    #[test]
    fn a_declared_timebase_scales_every_duration() {
        let prog = parse(
            "timebase milliseconds\n\
             rule r:\n  when becomes a high precedes within 2 seconds becomes b high\n  then add 1 points\n  because \"x\"\n\
             rule s:\n  when b high over the last 3 minutes\n  then add 1 points\n  because \"y\"\n\
             rule t:\n  when no becomes a high during b high for at least 3 seconds\n  then dampen by 0.5\n  because \"z\"\n",
        )
        .unwrap();
        assert_eq!(prog.timebase, Timebase::Milliseconds);
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::Precedes { bound, .. }) => {
                assert_eq!(*bound, Some(Bound::Within(2_000)), "the composite bound")
            }
            other => panic!("expected a precedes: {other:?}"),
        }
        match &prog.rules[1].when {
            Trigger::Level(Condition::Windowed { span, .. }) => {
                assert_eq!(*span, Span::Units(180_000), "the window span")
            }
            other => panic!("expected a windowed level: {other:?}"),
        }
        match &prog.rules[2].when {
            Trigger::Event(EventExpr::Absent { state, .. }) => {
                assert_eq!(
                    state.duration,
                    Some(Duration::AtLeast(3_000)),
                    "the state run-length filter"
                )
            }
            other => panic!("expected an absence: {other:?}"),
        }
    }

    /// Durations are scaled as they are read, so a declaration that arrives after the first rule
    /// would apply to some of them and not others. Refused, rather than half-applied.
    #[test]
    fn a_late_timebase_is_refused() {
        let err = parse(
            "rule r:\n  when a high\n  then add 1 points\n  because \"x\"\n\
             timebase milliseconds\n",
        )
        .expect_err("a late timebase must not compile");
        assert!(
            err.msg.contains("before the first rule"),
            "the error must say what to do: {}",
            err.msg
        );
    }

    /// Keywords are not reserved in this grammar, and the directive must not change that: a MARKER
    /// called `timebase` still parses, because only the statement position makes it a directive.
    #[test]
    fn a_marker_named_timebase_still_parses() {
        let prog = parse("rule r:\n  when timebase high\n  then add 1 points\n  because \"x\"\n")
            .expect("a marker may be called timebase");
        assert_eq!(prog.timebase, Timebase::Seconds);
        assert_eq!(prog.rules.len(), 1);
    }

    #[test]
    fn an_unknown_timebase_unit_is_named() {
        let err = parse(
            "timebase fortnights\nrule r:\n  when a high\n  then add 1 points\n  because \"x\"\n",
        )
        .expect_err("an unknown unit must not compile");
        assert!(
            err.msg.contains("fortnights"),
            "the error names the bad unit: {}",
            err.msg
        );
    }

    /// The bound of the first rule of `src`, which must be a `precedes`.
    fn precedes_bound(src: &str) -> Option<Bound> {
        match parse(src).unwrap().rules[0].when.clone() {
            Trigger::Event(EventExpr::Precedes { bound, .. }) => bound,
            other => panic!("expected a precedes: {other:?}"),
        }
    }

    /// The span of the first rule of `src`, which must be a windowed level.
    fn window_span(src: &str) -> Span {
        match parse(src).unwrap().rules[0].when.clone() {
            Trigger::Level(Condition::Windowed { span, .. }) => span,
            other => panic!("expected a windowed level: {other:?}"),
        }
    }

    fn precedes_within(dur: &str) -> String {
        format!(
            "rule r:\n  when becomes a high precedes within {dur} becomes b high\n  then add 1 points\n  because \"x\"\n"
        )
    }

    fn over_the_last(span: &str) -> String {
        format!(
            "rule r:\n  when a high over the last {span}\n  then add 1 points\n  because \"x\"\n"
        )
    }

    /// An axis that is not time: lengths are written in units and kept as written, a real unit is
    /// refused there, and `units` is refused on a time axis. A pack cannot mix the two in silence.
    #[test]
    fn a_units_axis_takes_units_only() {
        let units = |body: &str| format!("timebase units\n{body}");
        assert_eq!(
            precedes_bound(&units(&precedes_within("3 units"))),
            Some(Bound::Within(3))
        );
        assert_eq!(
            window_span(&units(&over_the_last("10 units"))),
            Span::Units(10)
        );
        assert_eq!(
            precedes_bound(&units(&precedes_within("1 unit"))),
            Some(Bound::Within(1))
        );
        let err = parse(&units(&precedes_within("3 seconds"))).unwrap_err();
        assert!(err.msg.contains("not time"), "{}", err.msg);
        let err = parse(&precedes_within("3 units")).unwrap_err();
        assert!(err.msg.contains("needs `timebase units`"), "{}", err.msg);
        // Counts of events stay what they are on every axis.
        assert_eq!(
            window_span(&units(&over_the_last("5 events"))),
            Span::Events(5)
        );
        assert_eq!(
            parse(&units(&over_the_last("1 unit"))).unwrap().timebase,
            Timebase::Units
        );
    }

    /// The example docs/rules-dsl.md gives for `timebase` must itself compile.
    #[test]
    fn the_documented_millisecond_example_parses() {
        let src = format!(
            "timebase milliseconds\n{}",
            precedes_within("500 milliseconds")
        );
        assert_eq!(precedes_bound(&src), Some(Bound::Within(500)));
        let src = format!(
            "timebase milliseconds\n{}",
            precedes_within("1 millisecond")
        );
        assert_eq!(precedes_bound(&src), Some(Bound::Within(1)));
    }

    /// Under the default timebase a millisecond duration is accepted only when it is a whole number
    /// of seconds: `500 milliseconds` cannot be counted on a seconds axis.
    #[test]
    fn milliseconds_under_seconds_must_be_whole_seconds() {
        assert_eq!(
            precedes_bound(&precedes_within("2000 milliseconds")),
            Some(Bound::Within(2))
        );
        let err = parse(&precedes_within("500 milliseconds")).expect_err("half a second");
        assert!(err.msg.contains("whole number"), "{}", err.msg);
    }

    /// The authored value is scaled BEFORE it is made integral: half a second is 500 ms, not 0.
    #[test]
    fn a_fractional_duration_is_scaled_before_rounding() {
        let src = format!("timebase milliseconds\n{}", precedes_within("0.5 seconds"));
        assert_eq!(precedes_bound(&src), Some(Bound::Within(500)));
        let src = format!("timebase milliseconds\n{}", precedes_within("1.1 seconds"));
        assert_eq!(precedes_bound(&src), Some(Bound::Within(1100)));
        let src = format!("timebase milliseconds\n{}", over_the_last("0.5 minutes"));
        assert_eq!(window_span(&src), Span::Units(30_000));
        let err = parse(&precedes_within("0.5 seconds")).expect_err("not a whole second");
        assert!(err.msg.contains("whole number"), "{}", err.msg);
        let err = parse(&precedes_within("1.5 seconds")).expect_err("not a whole second");
        assert!(err.msg.contains("whole number"), "{}", err.msg);
    }

    /// Overflow is an error under EVERY timebase, never a silent saturation to u32::MAX.
    #[test]
    fn an_overflowing_duration_is_refused_under_every_timebase() {
        for prefix in ["", "timebase milliseconds\n"] {
            let err = parse(&format!("{prefix}{}", precedes_within("5000000 hours")))
                .expect_err("5e6 hours does not fit");
            assert!(err.msg.contains("overflows"), "{prefix:?}: {}", err.msg);
            let err = parse(&format!("{prefix}{}", over_the_last("5000000 hours")))
                .expect_err("5e6 hours does not fit");
            assert!(err.msg.contains("overflows"), "{prefix:?}: {}", err.msg);
        }
    }

    /// A fraction is refused at any magnitude: the old tolerance grew with the value, so a large
    /// half-second rounded up to the next whole second in silence, and a tiny fraction vanished
    /// into zero.
    #[test]
    fn a_fractional_duration_is_refused_however_large_or_small() {
        for dur in ["600000000.5 seconds", "0.0000000001 seconds"] {
            let err = parse(&precedes_within(dur)).expect_err(dur);
            assert!(err.msg.contains("whole number"), "{dur}: {}", err.msg);
            let err = parse(&over_the_last(dur)).expect_err(dur);
            assert!(err.msg.contains("whole number"), "{dur}: {}", err.msg);
        }
        // A whole value of the same size is fine.
        assert_eq!(
            precedes_bound(&precedes_within("600000000 seconds")),
            Some(Bound::Within(600_000_000))
        );
        assert_eq!(
            window_span(&over_the_last("600000000 seconds")),
            Span::Units(600_000_000)
        );
    }

    /// A duration's errors point at the duration's own line, even when the token after it sits
    /// on the next line: the unit used to be consumed before the line was read.
    #[test]
    fn duration_errors_point_at_the_duration_line() {
        let split = |dur: &str| {
            format!(
                "rule r:\n  when becomes a high precedes within {dur}\n  becomes b high\n  then add 1 points\n  because \"x\"\n"
            )
        };
        let e = parse(&split("2 fortnights")).unwrap_err();
        assert_eq!(
            (e.line, e.msg.as_str()),
            (2, "unknown duration unit 'fortnights'")
        );
        let e = parse(&split("0.5 seconds")).unwrap_err();
        assert!(e.msg.contains("whole number"), "{}", e.msg);
        assert_eq!(e.line, 2);
        let e = parse(&split("3 units")).unwrap_err();
        assert!(e.msg.contains("needs `timebase units`"), "{}", e.msg);
        assert_eq!(e.line, 2);
        // A window's unit, with `then` on the next line.
        let e = parse(&over_the_last("3 fortnights")).unwrap_err();
        assert_eq!(
            (e.line, e.msg.as_str()),
            (2, "unknown time unit 'fortnights'")
        );
        let e = parse(&over_the_last("2.9 events")).unwrap_err();
        assert!(e.msg.contains("whole count"), "{}", e.msg);
        assert_eq!(e.line, 2);
    }

    /// A count is a count: `2.9 events` is refused rather than read as 2.
    #[test]
    fn a_fractional_window_count_is_refused() {
        for span in ["2.9 events", "1.5 days"] {
            let err = parse(&over_the_last(span)).expect_err(span);
            assert!(err.msg.contains("whole count"), "{span}: {}", err.msg);
        }
        let err = parse(
            "rule r:\n  when a high sustained over 2.5 days\n  then add 1 points\n  because \"x\"\n",
        )
        .expect_err("sustained over 2.5 days");
        assert!(err.msg.contains("whole count"), "{}", err.msg);
    }

    /// Windows and bounds read time units from the same table: singulars, seconds and
    /// milliseconds all work in a window too.
    #[test]
    fn window_units_match_bound_units() {
        assert_eq!(window_span(&over_the_last("1 hour")), Span::Units(3600));
        assert_eq!(window_span(&over_the_last("1 minute")), Span::Units(60));
        assert_eq!(window_span(&over_the_last("30 seconds")), Span::Units(30));
        assert_eq!(window_span(&over_the_last("1 second")), Span::Units(1));
        assert_eq!(window_span(&over_the_last("1 event")), Span::Events(1));
        assert_eq!(window_span(&over_the_last("1 day")), Span::Days(1));
        let src = format!(
            "timebase milliseconds\n{}",
            over_the_last("250 milliseconds")
        );
        assert_eq!(window_span(&src), Span::Units(250));
    }

    #[test]
    fn parses_becomes_and_occurs_while() {
        let prog = parse(
            "rule realert:\n  when becomes shot high occurs while searching high\n  then add 5 points\n  because \"gunfire during search\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::Occurs { event, state, .. }) => {
                match &**event {
                    EventExpr::Becomes(inner) => {
                        assert!(matches!(
                            inner.cond,
                            Condition::Pred(Predicate::Marker { .. })
                        ))
                    }
                    other => panic!("event should be a becomes: {other:?}"),
                }
                assert!(matches!(
                    state.cond,
                    Condition::Pred(Predicate::Marker { .. })
                ));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// `<state> occurs while <state>` is the two-state `Occurs` (partial superposition), distinct
    /// from the event-left form.
    #[test]
    fn parses_occurs_of_two_states() {
        let prog = parse(
            "rule o:\n  when searching high occurs while shot high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        assert!(matches!(
            prog.rules[0].when,
            Trigger::Event(EventExpr::OccursState { .. })
        ));
    }

    /// A bound on `occurs while` measures the overlap of two states. On the event-left form it
    /// used to be parsed and dropped; it is a parse error, pointing at the bound.
    #[test]
    fn a_bound_on_the_event_form_of_occurs_is_refused() {
        for bound in ["within 1 second", "for 1 second"] {
            let e = parse(&format!(
                "rule r:\n  when becomes b high occurs {bound} while a high\n  then add 1 points\n  because \"x\"\n"
            ))
            .unwrap_err();
            assert!(
                e.msg.contains("applies only to the state form"),
                "{}",
                e.msg
            );
            assert_eq!(e.line, 2);
        }
        // The state form keeps its bound; the event form without one still parses.
        assert!(matches!(
            when("b high occurs within 1 second while a high").unwrap(),
            Trigger::Event(EventExpr::OccursState {
                bound: Some(Bound::Within(1)),
                ..
            })
        ));
        assert!(matches!(
            when("becomes b high occurs while a high").unwrap(),
            Trigger::Event(EventExpr::Occurs { .. })
        ));
    }

    /// `less than <t>` is the second run-length filter, read wherever `for at least <t>` is and
    /// scaled like every duration.
    #[test]
    fn parses_the_less_than_duration_filter() {
        match when("becomes b high during a high less than 2 seconds").unwrap() {
            Trigger::Event(EventExpr::During { state, .. }) => {
                assert_eq!(state.duration, Some(Duration::LessThan(2)))
            }
            other => panic!("expected a during: {other:?}"),
        }
        let prog = parse(
            "timebase milliseconds\n\
             rule r:\n  when a high less than 1.5 seconds occurs while b high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::OccursState { first, .. }) => {
                assert_eq!(first.duration, Some(Duration::LessThan(1500)))
            }
            other => panic!("expected an occurs of two states: {other:?}"),
        }
    }

    /// A parenthesised state takes a duration filter like a bare one: `state = condition
    /// [duration]`, and a condition may be bracketed. The operand position used to stop at the
    /// closing parenthesis and leave the filter for `then` to trip over.
    #[test]
    fn a_parenthesised_state_takes_a_duration_filter() {
        match when("becomes b high during (a high or c high) for at least 2 seconds").unwrap() {
            Trigger::Event(EventExpr::During { state, .. }) => {
                assert!(matches!(state.cond, Condition::Any(_)), "{state:?}");
                assert_eq!(state.duration, Some(Duration::AtLeast(2)));
            }
            other => panic!("expected a during: {other:?}"),
        }
        match when("(a high) less than 3 seconds occurs while b high").unwrap() {
            Trigger::Event(EventExpr::OccursState { first, .. }) => {
                assert_eq!(first.duration, Some(Duration::LessThan(3)))
            }
            other => panic!("expected an occurs of two states: {other:?}"),
        }
        match when("no becomes b high during ((a high)) for at least 4 seconds").unwrap() {
            Trigger::Event(EventExpr::Absent { state, .. }) => {
                assert_eq!(state.duration, Some(Duration::AtLeast(4)))
            }
            other => panic!("expected an absence: {other:?}"),
        }
        // One filter per state.
        let e = when("becomes b high during (a high for at least 2 seconds) less than 5 seconds")
            .unwrap_err();
        assert!(e.msg.contains("one duration filter"), "{}", e.msg);
    }

    /// The sort check rejects `precedes` fed a state (it needs two events).
    #[test]
    fn precedes_rejects_a_state_operand() {
        let e = parse(
            "rule bad:\n  when a high precedes becomes b high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap_err();
        assert!(e.msg.contains("expected an event"), "{}", e.msg);
    }

    /// The operators and their bounds parse into the expected shapes.
    #[test]
    fn parses_the_operator_family() {
        let cases = [
            (
                "becomes a high during b high",
                "During",
                matches!(
                    parse("rule r:\n when becomes a high during b high\n then add 1 points\n because \"x\"\n").unwrap().rules[0].when,
                    Trigger::Event(EventExpr::During { .. })
                ),
            ),
            (
                "b high overlapping within 5 minutes c high",
                "Overlapping+bound",
                matches!(
                    parse("rule r:\n when b high overlapping within 5 minutes c high\n then add 1 points\n because \"x\"\n").unwrap().rules[0].when,
                    Trigger::Event(EventExpr::Overlapping { bound: Some(Bound::Within(300)), .. })
                ),
            ),
            (
                "becomes a high precedes by 2 seconds becomes b high",
                "Precedes+by",
                matches!(
                    parse("rule r:\n when becomes a high precedes by 2 seconds becomes b high\n then add 1 points\n because \"x\"\n").unwrap().rules[0].when,
                    Trigger::Event(EventExpr::Precedes { bound: Some(Bound::AtLeast(2)), .. })
                ),
            ),
            (
                "{ becomes a high or becomes b high }",
                "Or",
                matches!(
                    parse("rule r:\n when { becomes a high or becomes b high }\n then add 1 points\n because \"x\"\n").unwrap().rules[0].when,
                    Trigger::Event(EventExpr::Or(_))
                ),
            ),
        ];
        for (src, name, ok) in cases {
            assert!(ok, "{name} did not parse to the expected shape: {src}");
        }
    }

    /// `no <event> during <state>` parses to the absence operator, and a trailing `for at least N`
    /// binds to the STATE (its duration filter), not to a bound.
    #[test]
    fn parses_absence() {
        let prog = parse(
            "rule s:\n  when no becomes a high during b high for at least 3 seconds\n  then dampen by 0.5\n  because \"x\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::Absent { event, state, .. }) => {
                assert!(matches!(**event, EventExpr::Becomes(_)));
                assert_eq!(state.duration, Some(Duration::AtLeast(3)));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// The lookahead keeps `no` unreserved: not followed by an event, it is an ordinary marker name
    /// (here it fails later, on the missing comparator, NOT as an absence operator).
    #[test]
    fn no_stays_a_marker_when_not_leading_an_event() {
        let e = parse("rule r:\n  when no during b high\n  then add 1 points\n  because \"x\"\n")
            .unwrap_err();
        assert!(e.msg.contains("comparator"), "{}", e.msg);
    }

    #[test]
    fn reports_a_useful_error() {
        let e = parse("rule x:\n  when rapid-losses\n  then add 1 points\n  because \"y\"\n")
            .unwrap_err();
        assert!(e.msg.contains("comparator"), "{}", e.msg);
        // The missing comparator is detected at the next token (`then`, on line 3).
        assert_eq!(e.line, 3);
    }

    /// Rule text is untrusted (it reaches the core from hosts and from WASM), so nesting that would
    /// recurse past the stack must come back as a ParseError, not abort the process. Each shape
    /// below exercises a different recursive entry: `(` in a level condition, `(` around an event
    /// operand, `{ .. }` groups, the `no` prefix, and a left-deep chain of temporal infixes.
    #[test]
    fn deep_nesting_is_a_parse_error_not_a_stack_overflow() {
        let rule = |when: String| {
            format!("rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n")
        };
        let n = 20_000;
        let cases = [
            format!("{}a high{}", "(".repeat(n), ")".repeat(n)),
            format!("{}becomes a high{}", "(".repeat(n), ")".repeat(n)),
            format!("{}becomes a high{}", "{ ".repeat(n), " }".repeat(n)),
            format!(
                "{}becomes a high{}",
                "no (".repeat(n),
                ") during b high".repeat(n)
            ),
            format!("becomes a high{}", " precedes becomes a high".repeat(n)),
        ];
        for when in cases {
            let e = parse(&rule(when)).unwrap_err();
            assert!(e.msg.contains("nested too deeply"), "{}", e.msg);
        }
    }

    /// The limit is generous for anything a person writes: nesting right up to it still parses.
    #[test]
    fn nesting_up_to_the_limit_parses() {
        let rule = |when: String| {
            format!("rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n")
        };
        // A level condition: each `(` is one level, the predicate inside is the last.
        let n = MAX_NESTING - 1;
        parse(&rule(format!("{}a high{}", "(".repeat(n), ")".repeat(n)))).unwrap();
        let n = MAX_NESTING;
        let e = parse(&rule(format!("{}a high{}", "(".repeat(n), ")".repeat(n)))).unwrap_err();
        assert!(e.msg.contains("nested too deeply"), "{}", e.msg);
        // The event shapes, well inside the limit.
        let n = MAX_NESTING / 2;
        parse(&rule(format!(
            "{}becomes a high{}",
            "{ ".repeat(n),
            " }".repeat(n)
        )))
        .unwrap();
        parse(&rule(format!(
            "becomes a high{}",
            " precedes becomes a high".repeat(n)
        )))
        .unwrap();
        let n = MAX_NESTING / 4; // `no (` is two levels
        parse(&rule(format!(
            "{}becomes a high{}",
            "no (".repeat(n),
            ") during b high".repeat(n)
        )))
        .unwrap();
    }

    /// A failed sub-parse leaves the nesting level where it found it, so a caller that rewinds and
    /// tries another reading gets the full budget back rather than a leaked one.
    #[test]
    fn a_failed_sub_parse_restores_the_nesting_level() {
        let parser = |src: &str| Parser {
            toks: lex(src).unwrap(),
            pos: 0,
            timebase: Timebase::default(),
            depth: 0,
        };
        // Fails deep inside brackets (missing comparator), and inside an infix chain (sort error).
        for src in [
            "((((a",
            "{ { becomes a high precedes b high } }",
            "becomes a high precedes b high",
        ] {
            let mut p = parser(src);
            assert!(p.operand().is_err(), "{src}");
            assert_eq!(p.depth, 0, "{src}");
        }
        // A failed attempt followed by more nesting: as an event operand the bracket is one level
        // too deep, as a level condition it fits exactly. Rewinding after each failure must give
        // the condition its whole budget back, however many attempts failed before it.
        let n = MAX_NESTING - 1;
        let mut p = parser(&format!("{}a high{}", "(".repeat(n), ")".repeat(n)));
        for _ in 0..=MAX_NESTING {
            p.pos = 0;
            assert!(p.operand().is_err());
            p.pos = 0;
            p.condition().unwrap();
        }
        assert_eq!(p.depth, 0);
    }

    fn when(trigger: &str) -> Result<Trigger<Parsed>, ParseError> {
        parse(&format!(
            "rule r:\n  when {trigger}\n  then add 1 points\n  because \"x\"\n"
        ))
        .map(|mut p| p.rules.remove(0).when)
    }

    /// `event = "(" event ")"` holds at the head of a trigger too: a leading parenthesis may open
    /// an event, not only a level condition.
    #[test]
    fn a_trigger_may_lead_with_a_parenthesised_event() {
        match when("(becomes a high) during b high").unwrap() {
            Trigger::Event(EventExpr::During { event, .. }) => {
                assert!(matches!(*event, EventExpr::Becomes(_)), "{event:?}")
            }
            other => panic!("expected a during: {other:?}"),
        }
        assert!(matches!(
            when("((becomes a high)) precedes becomes b high").unwrap(),
            Trigger::Event(EventExpr::Precedes { .. })
        ));
        assert!(matches!(
            when("(a high overlapping b high) precedes becomes c high").unwrap(),
            Trigger::Event(EventExpr::Precedes { .. })
        ));
        assert!(matches!(
            when("(becomes a high)").unwrap(),
            Trigger::Event(EventExpr::Becomes(_))
        ));
    }

    /// The operand reading of a leading parenthesis must not change what a classic level pack
    /// means, including shapes the operand reading itself cannot parse (`((a) or b)`).
    #[test]
    fn a_leading_parenthesised_condition_stays_a_level() {
        for src in [
            "(a high or b high) and c high",
            "((a high) or b high) and c high",
            "(a high) over the last 5 events",
            "(not a high)",
        ] {
            assert!(
                matches!(when(src).unwrap(), Trigger::Level(_)),
                "{src} should stay a level condition"
            );
        }
        // `(a high) overlapping b high` was already an event (state-led) and still is.
        assert!(matches!(
            when("(a high) overlapping b high").unwrap(),
            Trigger::Event(EventExpr::Overlapping { .. })
        ));
    }

    /// When both readings of a leading parenthesis fail, the error is the one from the reading
    /// that got further, not a complaint about a marker called `becomes`.
    #[test]
    fn a_broken_parenthesised_event_reports_the_event_error() {
        let e = when("(becomes a high during b high").unwrap_err();
        assert!(e.msg.contains("')'"), "{}", e.msg);
        assert!(!e.msg.contains("marker 'becomes'"), "{}", e.msg);
    }

    /// Any member of an event group, not just the first, may be an absence or a parenthesised
    /// event: the level `or` / `and` of the member before must not swallow it.
    #[test]
    fn later_group_members_may_be_absences_or_parenthesised() {
        match when("{ becomes a high or no becomes b high during c high }").unwrap() {
            Trigger::Event(EventExpr::Or(items)) => {
                assert!(matches!(items[0], EventExpr::Becomes(_)), "{items:?}");
                assert!(matches!(items[1], EventExpr::Absent { .. }), "{items:?}");
            }
            other => panic!("expected an or: {other:?}"),
        }
        match when("{ becomes a high and (becomes b high) }").unwrap() {
            Trigger::Event(EventExpr::And(items)) => {
                assert_eq!(items.len(), 2);
                assert!(items.iter().all(|e| matches!(e, EventExpr::Becomes(_))));
            }
            other => panic!("expected an and: {other:?}"),
        }
        assert!(matches!(
            when("{ becomes a high or (becomes b high) }").unwrap(),
            Trigger::Event(EventExpr::Or(_))
        ));
        // A parenthesis that leads no event is still a level disjunct of the state before it.
        match when("{ becomes a high or (b high) }").unwrap() {
            Trigger::Event(EventExpr::Becomes(state)) => {
                assert!(matches!(state.cond, Condition::Any(_)), "{state:?}")
            }
            other => panic!("expected a single becomes: {other:?}"),
        }
    }

    /// `<marker> is <value>` is a predicate like any other: a level condition, a state under
    /// `becomes`, `not`, a window or a duration filter.
    #[test]
    fn parses_the_categorical_test_everywhere_a_state_goes() {
        let is = |c: &Condition<Parsed>, m: &str, v: &str| matches!(c, Condition::Pred(Predicate::Is { marker, value }) if marker == m && value == v);
        match when("state is engaged").unwrap() {
            Trigger::Level(c) => assert!(is(&c, "state", "engaged"), "{c:?}"),
            other => panic!("expected a level: {other:?}"),
        }
        match when("becomes state is destroyed").unwrap() {
            Trigger::Event(EventExpr::Becomes(s)) => assert!(is(&s.cond, "state", "destroyed")),
            other => panic!("expected a becomes: {other:?}"),
        }
        match when("not state is engaged over the last 3 events").unwrap() {
            Trigger::Level(Condition::Windowed { inner, .. }) => match *inner {
                Condition::Not(c) => assert!(is(&c, "state", "engaged")),
                other => panic!("expected a not: {other:?}"),
            },
            other => panic!("expected a window: {other:?}"),
        }
        match when("becomes hit high during state is engaged for at least 3 seconds").unwrap() {
            Trigger::Event(EventExpr::During { state, .. }) => {
                assert!(is(&state.cond, "state", "engaged"));
                assert_eq!(state.duration, Some(Duration::AtLeast(3)));
            }
            other => panic!("expected a during: {other:?}"),
        }
        match when("becomes state is engaged precedes within 5 seconds becomes state is fleeing")
            .unwrap()
        {
            Trigger::Event(EventExpr::Precedes { first, then, .. }) => {
                assert!(
                    matches!(*first, EventExpr::Becomes(ref s) if is(&s.cond, "state", "engaged"))
                );
                assert!(
                    matches!(*then, EventExpr::Becomes(ref s) if is(&s.cond, "state", "fleeing"))
                );
            }
            other => panic!("expected a precedes: {other:?}"),
        }
        // Combined with numeric tests by `and` / `or`.
        match when("state is engaged and hull high").unwrap() {
            Trigger::Level(Condition::All(items)) => {
                assert!(is(&items[0], "state", "engaged"));
                assert!(matches!(
                    items[1],
                    Condition::Pred(Predicate::Marker { .. })
                ));
            }
            other => panic!("expected an and: {other:?}"),
        }
    }

    /// The group aggregators keep their own `is high`: the new `is` does not capture them.
    #[test]
    fn the_group_aggregators_still_parse_as_before() {
        assert!(matches!(
            when("any of g is high").unwrap(),
            Trigger::Level(Condition::Pred(Predicate::AnyHigh(ref g))) if g == "g"
        ));
        assert!(matches!(
            when("none of g is high").unwrap(),
            Trigger::Level(Condition::Pred(Predicate::NoneHigh(ref g))) if g == "g"
        ));
        assert!(matches!(
            when("all of g are high").unwrap(),
            Trigger::Level(Condition::Pred(Predicate::AllHigh(ref g))) if g == "g"
        ));
        // A value spelled like a comparator is still a value: the resolver judges it.
        assert!(matches!(
            when("state is high").unwrap(),
            Trigger::Level(Condition::Pred(Predicate::Is { ref value, .. })) if value == "high"
        ));
    }

    fn sel(kind: &str, pick: Pick, marker: Option<&str>) -> Selector {
        Selector {
            kind: kind.into(),
            pick,
            marker: marker.map(str::to_string),
            filter: None,
        }
    }

    /// The selector predicate of a level trigger.
    fn selected(src: &str) -> (Selector, String) {
        match when(src).unwrap() {
            Trigger::Level(Condition::Pred(Predicate::Select { selector, test })) => {
                (selector, format!("{test:?}"))
            }
            other => panic!("{src}: expected a selector, got {other:?}"),
        }
    }

    #[test]
    fn parses_every_selector_form() {
        let attr = |n: &str, v: &str| Pick::Attribute {
            name: n.into(),
            value: v.into(),
        };
        for (src, selector, test) in [
            (
                "drone(any) state is engaged",
                sel("drone", Pick::Any, Some("state")),
                "Is(\"engaged\")",
            ),
            (
                "drone(all) hull high",
                sel("drone", Pick::All, Some("hull")),
                "Cmp(High)",
            ),
            (
                "drone(none) hull strong",
                sel("drone", Pick::None, Some("hull")),
                "Cmp(Strong)",
            ),
            (
                "drone(d1) hull above 0.5",
                sel("drone", Pick::Entity("d1".into()), Some("hull")),
                "Cmp(Above(0.5))",
            ),
            (
                "drone(role command) hull high",
                sel("drone", attr("role", "command"), Some("hull")),
                "Cmp(High)",
            ),
            // The one-marker shorthand: the test words end the (absent) marker name.
            (
                "presence(location kitchen) is on",
                sel("presence", attr("location", "kitchen"), None),
                "Is(\"on\")",
            ),
            (
                "beacon(any) high",
                sel("beacon", Pick::Any, None),
                "Cmp(High)",
            ),
            (
                "beacon(any) above 2",
                sel("beacon", Pick::Any, None),
                "Cmp(Above(2.0))",
            ),
            (
                "gauge(all) is high",
                sel("gauge", Pick::All, None),
                "Is(\"high\")",
            ),
            // A kind may be named like a keyword that a predicate otherwise starts with.
            (
                "score(any) high",
                sel("score", Pick::Any, None),
                "Cmp(High)",
            ),
            (
                "drift(any) high",
                sel("drift", Pick::Any, None),
                "Cmp(High)",
            ),
        ] {
            assert_eq!(selected(src), (selector, test.to_string()), "{src}");
        }
        // Selectors render back as written, for the messages.
        assert_eq!(
            sel("drone", attr("role", "command"), Some("hull")).to_string(),
            "drone(role command) hull"
        );
        assert_eq!(
            sel("presence", Pick::None, None).to_string(),
            "presence(none)"
        );
        // Inside booleans, windows and parentheses.
        assert!(matches!(
            when("not drone(any) state is destroyed and (kill-rate high or drone(d1) hull high) over the last 3 events").unwrap(),
            Trigger::Level(Condition::All(_))
        ));
    }

    /// `becomes` directly followed by a selector is the per-entity event; any other shape (a
    /// parenthesis, a compound state) stays the edge of the state as written.
    #[test]
    fn becomes_a_selector_is_an_event_over_the_entities() {
        match when("becomes drone(any) state is destroyed").unwrap() {
            Trigger::Event(EventExpr::BecomesSelected {
                selector,
                test,
                duration,
            }) => {
                assert_eq!(selector, sel("drone", Pick::Any, Some("state")));
                assert!(matches!(test, Test::Is(ref v) if v == "destroyed"));
                assert_eq!(duration, None);
            }
            other => panic!("expected a selected becomes: {other:?}"),
        }
        assert!(matches!(
            when("becomes drone(all) state is engaged for at least 2 seconds").unwrap(),
            Trigger::Event(EventExpr::BecomesSelected {
                duration: Some(Duration::AtLeast(2)),
                ..
            })
        ));
        for src in [
            "becomes (drone(any) state is destroyed)",
            "becomes drone(any) state is destroyed and kill-rate high",
            "becomes not drone(any) state is destroyed",
            "becomes drone(any) state is destroyed over the last 2 events",
        ] {
            assert!(
                matches!(when(src).unwrap(), Trigger::Event(EventExpr::Becomes(_))),
                "{src}"
            );
        }
        // As an operand of the temporal operators and inside an event group.
        assert!(matches!(
            when("becomes drone(any) state is destroyed precedes within 5 seconds becomes drone(d1) state is fleeing").unwrap(),
            Trigger::Event(EventExpr::Precedes { .. })
        ));
        match when("{ becomes drone(any) state is destroyed or becomes kill-rate high }").unwrap() {
            Trigger::Event(EventExpr::Or(items)) => {
                assert!(matches!(items[0], EventExpr::BecomesSelected { .. }))
            }
            other => panic!("expected an or: {other:?}"),
        }
    }

    #[test]
    fn parses_groups_from_selectors_and_categorical_group_tests() {
        let prog = parse(
            "group fleet = drone(any) hull\n\
             group rooms = presence(location kitchen)\n\
             group listed = [a, b]\n\
             rule r:\n  when any of fleet is high and all of rooms are on and none of listed is idle\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        assert_eq!(
            prog.groups[0].selector,
            Some(sel("drone", Pick::Any, Some("hull")))
        );
        assert!(prog.groups[0].members.is_empty());
        // No marker: the next statement is not swallowed as one.
        assert_eq!(
            prog.groups[1].selector,
            Some(sel(
                "presence",
                Pick::Attribute {
                    name: "location".into(),
                    value: "kitchen".into()
                },
                None
            ))
        );
        assert_eq!(prog.groups[2].selector, None);
        match &prog.rules[0].when {
            Trigger::Level(Condition::All(items)) => {
                assert!(matches!(items[0], Condition::Pred(Predicate::AnyHigh(_))));
                assert!(matches!(
                    &items[1],
                    Condition::Pred(Predicate::Quantified { quant: Quantifier::All, members, test: Test::Is(v) })
                        if members == "rooms" && v == "on"
                ));
                assert!(matches!(
                    &items[2],
                    Condition::Pred(Predicate::Quantified { quant: Quantifier::None, test: Test::Is(v), .. })
                        if v == "idle"
                ));
            }
            other => panic!("{other:?}"),
        }
        // A group selector without a marker before every kind of statement.
        for next in [
            "rule r:\n when a high\n then add 1 points\n because \"x\"\n",
            "group h = [a]\n",
            "channel c:\n weights { a 1 }\n actionable when score >= 1\n",
            "alert = c\n",
            "bonus cap 3\n",
        ] {
            let prog = parse(&format!("group g = presence(any)\n{next}")).unwrap();
            assert_eq!(
                prog.groups[0].selector.as_ref().unwrap().marker,
                None,
                "{next}"
            );
        }
        // ...while a marker merely NAMED like a statement keyword is the group's marker.
        let prog = parse("group g = kit(any) rule\n").unwrap();
        assert_eq!(
            prog.groups[0].selector.as_ref().unwrap().marker.as_deref(),
            Some("rule")
        );
    }

    #[test]
    fn selector_syntax_errors() {
        for (src, needle) in [
            (
                "drone() state is engaged",
                "expected a selector inside 'drone(...)'",
            ),
            ("drone(any state is engaged", "expected ')'"),
            ("drone(any x) state is engaged", "expected ')'"),
            ("drone(role command x) state is engaged", "expected ')'"),
            (
                "drone(any) state",
                "expected a comparator (high / strong / above N / below N / is <value>) after 'drone(any) state'",
            ),
            (
                "drone(any) state is 3",
                "expected a value after 'drone(any) state is'",
            ),
            (
                "drone(any) hull above population quantile 0.9",
                "'above population quantile' does not apply to a selector",
            ),
            ("any of g is 3", "expected 'high' or a value after 'is'"),
        ] {
            let e = when(src).unwrap_err();
            assert!(e.msg.contains(needle), "{src}: {}", e.msg);
            // A missing comparator is detected at the next token (`then`, line 3), as for a marker.
            let line = if needle.contains("comparator") { 3 } else { 2 };
            assert_eq!(e.line, line, "{src}");
        }
        let e = parse("\ngroup g = drone(none) hull\n").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(
            e.msg.contains("group 'g': 'drone(none)' selects no entity"),
            "{}",
            e.msg
        );
    }

    /// `where` inside the parentheses: `and` binds tighter than `or`, `not` tighter than both,
    /// parentheses group, and the selector renders back as written.
    #[test]
    fn parses_selector_filters() {
        let is = |m: &str, v: &str| Filter::Test {
            marker: m.into(),
            test: Test::Is(v.into()),
        };
        let (s, test) = selected("pilot(any where state is flying) damage above 0.7");
        assert_eq!(s.pick, Pick::Any);
        assert_eq!(s.marker.as_deref(), Some("damage"));
        assert_eq!(s.filter, Some(is("state", "flying")));
        assert_eq!(test, "Cmp(Above(0.7))");

        let (s, _) = selected(
            "pilot(all where state is flying or state is docked and not damage high) damage high",
        );
        assert_eq!(
            s.filter,
            Some(Filter::Any(vec![
                is("state", "flying"),
                Filter::All(vec![
                    is("state", "docked"),
                    Filter::Not(Box::new(Filter::Test {
                        marker: "damage".into(),
                        test: Test::Cmp(Comparator::High),
                    })),
                ]),
            ]))
        );
        assert_eq!(
            s.to_string(),
            "pilot(all where state is flying or (state is docked and not damage high)) damage"
        );
        let (s, _) =
            selected("pilot(none where not (state is absent or damage above 0.5)) is flying");
        assert_eq!(
            s.to_string(),
            "pilot(none where not (state is absent or damage above 0.5))"
        );

        // After an entity name or an attribute value; `where` closing the parenthesis is a value.
        let (s, _) = selected("pilot(p1 where damage strong) state is flying");
        assert_eq!(s.pick, Pick::Entity("p1".into()));
        let (s, _) = selected("pilot(role wing where state is flying) damage high");
        assert_eq!(
            (s.pick, s.filter.is_some()),
            (
                Pick::Attribute {
                    name: "role".into(),
                    value: "wing".into()
                },
                true
            )
        );
        let (s, _) = selected("pilot(role where) damage high");
        assert_eq!(
            (s.pick, s.filter),
            (
                Pick::Attribute {
                    name: "role".into(),
                    value: "where".into()
                },
                None
            )
        );

        // Under `becomes`, the filtered selector is still the per-entity event.
        assert!(matches!(
            when("becomes pilot(any where state is flying) damage high").unwrap(),
            Trigger::Event(EventExpr::BecomesSelected { selector, .. }) if selector.filter.is_some()
        ));

        for (src, needle) in [
            (
                "pilot(any where) damage high",
                "expected a filter after 'where'",
            ),
            (
                "pilot(any where 3) damage high",
                "expected a filter after 'where'",
            ),
            (
                "pilot(any where state) damage high",
                "expected a test (high / strong / above N / below N / is <value>) after 'state' in a filter",
            ),
            (
                "pilot(any where damage above population quantile 0.9) damage high",
                "'above population quantile' does not apply to a filter",
            ),
            (
                "pilot(any where state is flying damage high",
                "expected ')'",
            ),
            (
                "pilot(any where (state is flying) damage high",
                "expected ')'",
            ),
        ] {
            let e = when(src).unwrap_err();
            assert!(e.msg.contains(needle), "{src}: {}", e.msg);
        }
        let e = parse("group g = pilot(any where state is flying) damage\n").unwrap_err();
        assert_eq!(e.line, 1);
        assert!(
            e.msg.starts_with(
                "group 'g': 'where state is flying' changes from tick to tick, and a group names \
                 a fixed slot set"
            ),
            "{}",
            e.msg
        );
    }

    #[test]
    fn a_categorical_test_needs_a_value() {
        let e = when("state is 3").unwrap_err();
        assert_eq!(e.msg, "expected a value after 'state is'");
        assert_eq!(e.line, 2);
    }

    /// A token-reading error is reported on the line of the token that was read, not the next one.
    #[test]
    fn token_errors_point_at_the_offending_token() {
        let e = parse("group g = [a,\n 5\n\n\n b]").unwrap_err();
        assert_eq!((e.line, e.msg.as_str()), (2, "expected an identifier"));
        let e =
            parse("bonus cap x\n\n\nrule r:\n when a high\n then add 1 points\n because \"x\"\n")
                .unwrap_err();
        assert_eq!((e.line, e.msg.as_str()), (1, "expected a number"));
        let e = parse("rule r:\n when a high\n then add 1 points\n because 5\n\n\nrule s:\n")
            .unwrap_err();
        assert_eq!((e.line, e.msg.as_str()), (4, "expected a quoted string"));
        let e = parse("timebase fortnights\n\nrule r:\n when a high\n then add 1 points\n")
            .unwrap_err();
        assert_eq!(e.line, 1, "{}", e.msg);
    }

    /// A sort error is reported where the ill-sorted operand starts, although it is only detected
    /// once the operator (or the operand itself) has been read.
    #[test]
    fn sort_errors_point_at_the_operand() {
        // Left operand: a state fed to `precedes`, detected after `precedes` is read.
        let e = parse(
            "rule r:\n  when a high\n\n\n  precedes becomes b high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap_err();
        assert!(e.msg.contains("expected an event"), "{}", e.msg);
        assert_eq!(e.line, 2);
        // Right operand: an event fed to `during`, detected once the whole operand is read.
        let e = parse(
            "rule r:\n  when becomes a high during\n  becomes b high\n\n\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap_err();
        assert!(e.msg.contains("expected a state"), "{}", e.msg);
        assert_eq!(e.line, 3);
    }
}
