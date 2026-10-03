//! A tiny hand tokenizer for the rules DSL. It does NOT recognise keyword phrases (like
//! "over the last" or "above population quantile"): keywords are not reserved, so a marker
//! may be named after one, and the parser matches phrases against the word stream. The lexer
//! only distinguishes words, numbers, double-quoted strings and a handful of symbols, and
//! tracks line numbers for error messages, and the column of each token so the `.domain` parser
//! can tell an indented `marker` line from a top-level one. Comments run from `#` to end of line. A
//! line ends at `\n`, `\r\n` or a lone `\r`. The same lexer reads `.rules` packs and `.domain`
//! declarations ([`super::domain_spec`]).

/// A lexical token (without its source position).
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// An identifier or keyword: `[A-Za-z][A-Za-z0-9_-]*`, optionally followed by `.`-separated
    /// segments of the same shape (`d1.state`, the slot of an entity's marker). A `.` continues a
    /// word only when a letter follows it, so `0.3` stays a number and `a.` is an error.
    Word(String),
    Num(f64),
    Str(String),
    Eq,
    Ge,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    LParen,
    RParen,
    Comma,
    Colon,
    /// A `-` that does not continue a word: the sign of a `set .. to` value, or the subtraction
    /// of a `.domain` formula.
    Minus,
    /// `+`, `*`, `/`, `>`: the operators of a `.domain` formula (`marker x = a * b`, `pings > 0`).
    /// The `.rules` parser never expects them, so a `+` in a pack is a parse error there, as
    /// before (it used to be a lexing error).
    Plus,
    Star,
    Slash,
    Gt,
}

/// A token with the 1-based source line and column (in characters) it started on.
#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    /// 1-based column of the token's first character. A tab counts as one column, like any
    /// character: only the `.domain` parser reads it, to compare a line's indentation with the
    /// `kind` above it.
    pub col: usize,
}

/// A lexing failure (an unterminated string or an unexpected character).
#[derive(Clone, Debug)]
pub struct LexError {
    pub msg: String,
    pub line: usize,
}

impl core::fmt::Display for LexError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "lex error (line {}): {}", self.line, self.msg)
    }
}

/// Tokenizes `src` into a flat token stream.
pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let mut out = Vec::new();
    let mut line = 1usize;
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let n = bytes.len();
    // The column is counted incrementally from the last position it was computed at on the current
    // line, so a long line costs linear time, not quadratic.
    let mut col_mark = (0usize, 1usize);

    while i < n {
        // Decode the real character: `i` only ever stops on a char boundary, and a byte cast would
        // report the first byte of a multi-byte character (`é` as 'Ã').
        let c = src[i..]
            .chars()
            .next()
            .expect("i < n is on a char boundary");
        col_mark.1 += src[col_mark.0..i].chars().count();
        col_mark.0 = i;
        let col = col_mark.1;
        match c {
            '\n' => {
                line += 1;
                i += 1;
                col_mark = (i, 1);
            }
            '\r' => {
                // CRLF counts once; a lone CR (classic Mac) ends a line too.
                line += 1;
                i += 1;
                if i < n && bytes[i] == b'\n' {
                    i += 1;
                }
                col_mark = (i, 1);
            }
            c if c.is_whitespace() => i += c.len_utf8(),
            '#' => {
                // Comment to end of line.
                while i < n && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                let start = i;
                while i < n && bytes[i] != b'"' {
                    if bytes[i] == b'\n' || bytes[i] == b'\r' {
                        return Err(LexError {
                            msg: "unterminated string".into(),
                            line,
                        });
                    }
                    i += 1;
                }
                if i >= n {
                    return Err(LexError {
                        msg: "unterminated string".into(),
                        line,
                    });
                }
                let s = src[start..i].to_string();
                i += 1; // closing quote
                out.push(Token {
                    tok: Tok::Str(s),
                    line,
                    col,
                });
            }
            '=' => {
                out.push(Token {
                    tok: Tok::Eq,
                    line,
                    col,
                });
                i += 1;
            }
            '>' if i + 1 < n && bytes[i + 1] == b'=' => {
                out.push(Token {
                    tok: Tok::Ge,
                    line,
                    col,
                });
                i += 2;
            }
            '>' => {
                out.push(Token {
                    tok: Tok::Gt,
                    line,
                    col,
                });
                i += 1;
            }
            '+' | '*' | '/' => {
                out.push(Token {
                    tok: match c {
                        '+' => Tok::Plus,
                        '*' => Tok::Star,
                        _ => Tok::Slash,
                    },
                    line,
                    col,
                });
                i += 1;
            }
            '[' => {
                out.push(Token {
                    tok: Tok::LBracket,
                    line,
                    col,
                });
                i += 1;
            }
            ']' => {
                out.push(Token {
                    tok: Tok::RBracket,
                    line,
                    col,
                });
                i += 1;
            }
            '{' => {
                out.push(Token {
                    tok: Tok::LBrace,
                    line,
                    col,
                });
                i += 1;
            }
            '}' => {
                out.push(Token {
                    tok: Tok::RBrace,
                    line,
                    col,
                });
                i += 1;
            }
            '(' => {
                out.push(Token {
                    tok: Tok::LParen,
                    line,
                    col,
                });
                i += 1;
            }
            ')' => {
                out.push(Token {
                    tok: Tok::RParen,
                    line,
                    col,
                });
                i += 1;
            }
            ',' => {
                out.push(Token {
                    tok: Tok::Comma,
                    line,
                    col,
                });
                i += 1;
            }
            ':' => {
                out.push(Token {
                    tok: Tok::Colon,
                    line,
                    col,
                });
                i += 1;
            }
            '-' => {
                out.push(Token {
                    tok: Tok::Minus,
                    line,
                    col,
                });
                i += 1;
            }
            c if c.is_ascii_digit() => {
                let start = i;
                let mut seen_dot = false;
                while i < n {
                    let d = bytes[i] as char;
                    if d.is_ascii_digit() {
                        i += 1;
                    } else if d == '.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                // A number must end at a boundary: `5points` or `0.7then` is a typo, not a number
                // followed by a word. `1e5` gets its own message, since exponents are unsupported.
                if let Some(&b) = bytes.get(i) {
                    if b == b'e' || b == b'E' {
                        return Err(LexError {
                            msg: format!(
                                "exponent notation is not supported in '{}{}..': write the number out",
                                &src[start..i],
                                b as char
                            ),
                            line,
                        });
                    }
                    if b.is_ascii_alphanumeric() || b == b'_' {
                        return Err(LexError {
                            msg: format!(
                                "number '{}' must be followed by a space or a symbol, found '{}'",
                                &src[start..i],
                                b as char
                            ),
                            line,
                        });
                    }
                }
                let num: f64 = src[start..i].parse().map_err(|_| LexError {
                    msg: format!("invalid number '{}'", &src[start..i]),
                    line,
                })?;
                // Enough digits overflow to `inf`, which would poison the score (inf * 0 = NaN).
                if !num.is_finite() {
                    return Err(LexError {
                        msg: format!("number '{}' is out of range", &src[start..i]),
                        line,
                    });
                }
                out.push(Token {
                    tok: Tok::Num(num),
                    line,
                    col,
                });
            }
            c if c.is_ascii_alphabetic() => {
                let start = i;
                while i < n {
                    let d = bytes[i] as char;
                    if d.is_ascii_alphanumeric() || d == '-' || d == '_' {
                        i += 1;
                    } else if d == '.' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic())
                    {
                        // A dotted name (`d1.state`): the dot joins two segments.
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(Token {
                    tok: Tok::Word(src[start..i].to_string()),
                    line,
                    col,
                });
            }
            other => {
                return Err(LexError {
                    msg: format!("unexpected character '{other}'"),
                    line,
                });
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_words_numbers_symbols_and_skips_comments() {
        let toks = lex("# a comment\nrule acute_loss:\n  when rapid-losses above 0.70\n").unwrap();
        let kinds: Vec<Tok> = toks.into_iter().map(|t| t.tok).collect();
        assert_eq!(
            kinds,
            vec![
                Tok::Word("rule".into()),
                Tok::Word("acute_loss".into()),
                Tok::Colon,
                Tok::Word("when".into()),
                Tok::Word("rapid-losses".into()),
                Tok::Word("above".into()),
                Tok::Num(0.70),
            ]
        );
    }

    #[test]
    fn lexes_strings_and_ge() {
        let toks = lex("score >= 45 because \"why not\"").unwrap();
        let kinds: Vec<Tok> = toks.into_iter().map(|t| t.tok).collect();
        assert_eq!(
            kinds,
            vec![
                Tok::Word("score".into()),
                Tok::Ge,
                Tok::Num(45.0),
                Tok::Word("because".into()),
                Tok::Str("why not".into()),
            ]
        );
    }

    #[test]
    fn rejects_non_finite_numbers() {
        let nines = "9".repeat(400);
        let err = lex(&format!("a above {nines}")).unwrap_err();
        assert!(err.msg.contains("out of range"), "{err}");
    }

    #[test]
    fn rejects_a_number_glued_to_a_word() {
        let err = lex("a above 0.7then add 5 points").unwrap_err();
        assert!(
            err.msg.contains("'0.7'") && err.msg.contains("'t'"),
            "{err}"
        );
        let err = lex("add 5points").unwrap_err();
        assert!(err.msg.contains("'5'"), "{err}");
        let err = lex("add 5_x").unwrap_err();
        assert!(err.msg.contains("'_'"), "{err}");
        // Symbols and whitespace are still valid boundaries.
        assert!(lex("[a 1,b 2]{c 3}(d 4):5").is_ok());
    }

    #[test]
    fn rejects_exponents_with_a_clear_message() {
        let err = lex("add 1e5 points").unwrap_err();
        assert!(err.msg.contains("exponent"), "{err}");
        assert!(
            lex("add 2.5E3 points")
                .unwrap_err()
                .msg
                .contains("exponent")
        );
    }

    #[test]
    fn reports_the_real_unicode_character() {
        let err = lex("é high").unwrap_err();
        assert_eq!(err.msg, "unexpected character 'é'");
        // A multi-byte character after valid tokens, and multi-byte text in strings and comments.
        let err = lex("a → b").unwrap_err();
        assert_eq!(err.msg, "unexpected character '→'");
        assert!(lex("# café\nbecause \"déjà vu\"").is_ok());
        // Non-ASCII whitespace is skipped whole, not byte by byte.
        let toks = lex("a\u{00a0}b").unwrap();
        assert_eq!(toks.len(), 2);
    }

    #[test]
    fn counts_lf_crlf_and_lone_cr_line_endings() {
        let lines =
            |src: &str| -> Vec<usize> { lex(src).unwrap().iter().map(|t| t.line).collect() };
        assert_eq!(lines("a\nb\nc"), vec![1, 2, 3]);
        assert_eq!(lines("a\r\nb\r\nc"), vec![1, 2, 3]);
        assert_eq!(lines("a\rb\rc"), vec![1, 2, 3]);
        assert_eq!(lines("a\r\n\rb\n\r\nc"), vec![1, 3, 5]);
        // A comment ends at a lone CR too.
        assert_eq!(lines("# x\rb"), vec![2]);
        // A string may not span a line, whatever the line ending.
        let err = lex("x\r\"ab\rc\"").unwrap_err();
        assert_eq!((err.msg.as_str(), err.line), ("unterminated string", 2));
    }

    #[test]
    fn a_dot_joins_name_segments_and_leaves_numbers_alone() {
        let kinds =
            |src: &str| -> Vec<Tok> { lex(src).unwrap().into_iter().map(|t| t.tok).collect() };
        assert_eq!(
            kinds("d1.state is engaged"),
            vec![
                Tok::Word("d1.state".into()),
                Tok::Word("is".into()),
                Tok::Word("engaged".into()),
            ]
        );
        assert_eq!(
            kinds("leader.kill-rate above 0.3"),
            vec![
                Tok::Word("leader.kill-rate".into()),
                Tok::Word("above".into()),
                Tok::Num(0.3),
            ]
        );
        assert_eq!(kinds("a.b.c"), vec![Tok::Word("a.b.c".into())]);
        // A dot not followed by a letter is not part of a name, and is still an error.
        for bad in ["a.", "a.1", "a..b", "a. b", ".a", "a._b"] {
            let err = lex(bad).unwrap_err();
            assert_eq!(err.msg, "unexpected character '.'", "{bad}");
        }
        assert_eq!(kinds("3."), vec![Tok::Num(3.0)]);
    }

    #[test]
    fn records_the_column_of_each_token() {
        let cols = |src: &str| -> Vec<(usize, usize)> {
            lex(src).unwrap().iter().map(|t| (t.line, t.col)).collect()
        };
        assert_eq!(
            cols("kind a:\n  marker b"),
            vec![(1, 1), (1, 6), (1, 7), (2, 3), (2, 10)]
        );
        // CRLF and lone CR reset the column; a tab is one column; multi-byte text counts as one.
        assert_eq!(cols("a\r\n\tb\rc"), vec![(1, 1), (2, 2), (3, 1)]);
        assert_eq!(cols("\"é\" x"), vec![(1, 1), (1, 5)]);
        assert_eq!(cols("# é\n x"), vec![(2, 2)]);
    }

    #[test]
    fn lexes_a_leading_minus_as_its_own_token() {
        let toks = lex("set x to -5 rapid-losses").unwrap();
        let kinds: Vec<Tok> = toks.into_iter().map(|t| t.tok).collect();
        assert_eq!(
            kinds,
            vec![
                Tok::Word("set".into()),
                Tok::Word("x".into()),
                Tok::Word("to".into()),
                Tok::Minus,
                Tok::Num(5.0),
                Tok::Word("rapid-losses".into()),
            ]
        );
    }
}
