//! A recursive-descent parser for the rules DSL. Produces a [`Program<Parsed>`] (names still
//! text) from the token stream; [`super::resolve`] binds the names afterwards. No external
//! crate, no parser generator. Keywords are not reserved: multi-word phrases ("over the last",
//! "above population quantile") are matched here against the word stream, and a marker named
//! after a keyword still parses because the parser disambiguates by lookahead.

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
    let mut p = Parser { toks, pos: 0 };
    p.program()
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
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
        Err(ParseError {
            msg: msg.into(),
            line: self.line(),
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
        match self.bump() {
            Some(Tok::Word(w)) => Ok(w),
            _ => self.err("expected an identifier"),
        }
    }

    fn number(&mut self) -> Result<f64, ParseError> {
        match self.bump() {
            Some(Tok::Num(n)) => Ok(n),
            _ => self.err("expected a number"),
        }
    }

    fn string(&mut self) -> Result<String, ParseError> {
        match self.bump() {
            Some(Tok::Str(s)) => Ok(s),
            _ => self.err("expected a quoted string"),
        }
    }

    // ---- top level ----------------------------------------------------------------------

    fn program(&mut self) -> Result<Program<Parsed>, ParseError> {
        let mut prog = Program {
            groups: Vec::new(),
            rules: Vec::new(),
            channels: Vec::new(),
            alert: None,
            bonus_cap: f64::INFINITY,
        };
        while self.peek().is_some() {
            match self.peek_word() {
                Some("group") => prog.groups.push(self.group()?),
                Some("rule") => prog.rules.push(self.rule()?),
                Some("channel") => prog.channels.push(self.channel()?),
                Some("alert") => prog.alert = Some(self.alert()?),
                Some("bonus") => {
                    self.expect_word("bonus")?;
                    self.expect_word("cap")?;
                    prog.bonus_cap = self.number()?;
                }
                _ => {
                    return self.err(format!(
                        "expected a statement (group / rule / channel / alert / bonus cap), found {}",
                        self.describe()
                    ));
                }
            }
        }
        Ok(prog)
    }

    fn group(&mut self) -> Result<Group, ParseError> {
        self.expect_word("group")?;
        let name = self.ident()?;
        self.expect_tok(Tok::Eq, "=")?;
        self.expect_tok(Tok::LBracket, "[")?;
        let mut members = vec![self.ident()?];
        while self.peek() == Some(&Tok::Comma) {
            self.pos += 1;
            members.push(self.ident()?);
        }
        self.expect_tok(Tok::RBracket, "]")?;
        Ok(Group { name, members })
    }

    fn rule(&mut self) -> Result<Rule<Parsed>, ParseError> {
        self.expect_word("rule")?;
        let id = self.ident()?;
        self.expect_tok(Tok::Colon, ":")?;
        self.expect_word("when")?;
        let when = self.trigger()?;
        self.expect_word("then")?;
        let then = self.effect()?;
        self.expect_word("because")?;
        let because = self.string()?;
        Ok(Rule {
            id,
            when,
            then,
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
        } else {
            self.err(format!(
                "expected an effect (add / dampen by / flag on), found {}",
                self.describe()
            ))
        }
    }

    // ---- conditions ---------------------------------------------------------------------

    /// A rule's `when`: a Maloya EVENT (starts with a temporal keyword) or a LEVEL condition. The
    /// sorts are kept separate here: `occurs while` to the left of a level condition is rejected
    /// (its left operand must be an event).
    fn trigger(&mut self) -> Result<Trigger<Parsed>, ParseError> {
        if self.at_word("becomes") {
            return Ok(Trigger::Event(self.event()?));
        }
        let cond = self.condition()?;
        if self.at_word("occurs") {
            return self.err("the left of 'occurs while' must be an event, e.g. 'becomes <state>'");
        }
        Ok(Trigger::Level(cond))
    }

    /// An EVENT expression. Phase 1: `becomes <state>`, optionally continued by `occurs while
    /// <state>` (the Maloya `Occurs`). Later phases add `precedes` / `during` / `overlapping`.
    fn event(&mut self) -> Result<EventExpr<Parsed>, ParseError> {
        self.expect_word("becomes")?;
        let base = EventExpr::Becomes(self.state()?);
        if self.eat_word("occurs") {
            self.expect_word("while")?;
            let state = self.state()?;
            return Ok(EventExpr::Occurs {
                event: Box::new(base),
                state,
            });
        }
        Ok(base)
    }

    /// A STATE expression. Phase 1: a level condition (duration filters `for at least` / `less
    /// than` come in a later phase).
    fn state(&mut self) -> Result<StateExpr<Parsed>, ParseError> {
        Ok(StateExpr {
            cond: self.condition()?,
        })
    }

    fn condition(&mut self) -> Result<Condition<Parsed>, ParseError> {
        self.disjunction()
    }

    fn disjunction(&mut self) -> Result<Condition<Parsed>, ParseError> {
        let mut items = vec![self.conjunction()?];
        while self.eat_word("or") {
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
        while self.eat_word("and") {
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
        if let Some(span) = self.window()? {
            cond = Condition::Windowed {
                inner: Box::new(cond),
                span,
            };
        }
        Ok(cond)
    }

    /// `over the last N <unit>` | `sustained over N days` | (none).
    fn window(&mut self) -> Result<Option<Span>, ParseError> {
        if self.eat_word("over") {
            self.expect_word("the")?;
            self.expect_word("last")?;
            let n = self.number()? as u32;
            self.unit(n).map(Some)
        } else if self.at_word("sustained") {
            self.pos += 1;
            self.expect_word("over")?;
            let n = self.number()? as u32;
            self.expect_word("days")?;
            Ok(Some(Span::Days(n)))
        } else {
            Ok(None)
        }
    }

    fn unit(&mut self, n: u32) -> Result<Span, ParseError> {
        match self.bump() {
            Some(Tok::Word(w)) => match w.as_str() {
                "events" => Ok(Span::Events(n)),
                "days" => Ok(Span::Days(n)),
                "hours" => Ok(Span::Seconds(n * 3600)),
                "minutes" => Ok(Span::Seconds(n * 60)),
                other => self.err(format!("unknown time unit '{other}'")),
            },
            _ => self.err("expected a time unit (events / days / hours / minutes)"),
        }
    }

    fn atom(&mut self) -> Result<Condition<Parsed>, ParseError> {
        if self.peek() == Some(&Tok::LParen) {
            self.pos += 1;
            let c = self.condition()?;
            self.expect_tok(Tok::RParen, ")")?;
            Ok(c)
        } else {
            Ok(Condition::Pred(self.predicate()?))
        }
    }

    fn predicate(&mut self) -> Result<Predicate<Parsed>, ParseError> {
        // Group aggregators.
        if self.eat_word("any") {
            self.expect_word("of")?;
            let g = self.ident()?;
            self.expect_word("is")?;
            self.expect_word("high")?;
            return Ok(Predicate::AnyHigh(g));
        }
        if self.eat_word("all") {
            self.expect_word("of")?;
            let g = self.ident()?;
            self.expect_word("are")?;
            self.expect_word("high")?;
            return Ok(Predicate::AllHigh(g));
        }
        if self.eat_word("none") {
            self.expect_word("of")?;
            let g = self.ident()?;
            self.expect_word("is")?;
            self.expect_word("high")?;
            return Ok(Predicate::NoneHigh(g));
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
        self.err(format!(
            "expected a comparator (high / strong / above N) after marker '{marker}', found {}",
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

    #[test]
    fn parses_becomes_and_occurs_while() {
        let prog = parse(
            "rule realert:\n  when becomes shot high occurs while searching high\n  then add 5 points\n  because \"gunfire during search\"\n",
        )
        .unwrap();
        match &prog.rules[0].when {
            Trigger::Event(EventExpr::Occurs { event, state }) => {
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

    /// The left of `occurs while` must be an EVENT (`becomes ...`), not a level condition: the sort
    /// check rejects it at parse time.
    #[test]
    fn occurs_while_rejects_a_level_left_operand() {
        let e = parse(
            "rule bad:\n  when searching high occurs while shot high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap_err();
        assert!(e.msg.contains("must be an event"), "{}", e.msg);
    }

    #[test]
    fn reports_a_useful_error() {
        let e = parse("rule x:\n  when rapid-losses\n  then add 1 points\n  because \"y\"\n")
            .unwrap_err();
        assert!(e.msg.contains("comparator"), "{}", e.msg);
        // The missing comparator is detected at the next token (`then`, on line 3).
        assert_eq!(e.line, 3);
    }
}
