//! A tiny hand tokenizer for the rules DSL. It does NOT recognise keyword phrases (like
//! "over the last" or "above population quantile"): keywords are not reserved, so a marker
//! may be named after one, and the parser matches phrases against the word stream. The lexer
//! only distinguishes words, numbers, double-quoted strings and a handful of symbols, and
//! tracks line numbers for error messages. Comments run from `#` to end of line.

/// A lexical token (without its source position).
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// An identifier or keyword: `[A-Za-z][A-Za-z0-9_-]*` (kebab markers, snake ids, words).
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
}

/// A token with the 1-based source line it started on.
#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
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

    while i < n {
        let c = bytes[i] as char;
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            c if c.is_whitespace() => i += 1,
            '#' => {
                // Comment to end of line.
                while i < n && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                let start = i;
                while i < n && bytes[i] != b'"' {
                    if bytes[i] == b'\n' {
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
                });
            }
            '=' => {
                out.push(Token { tok: Tok::Eq, line });
                i += 1;
            }
            '>' if i + 1 < n && bytes[i + 1] == b'=' => {
                out.push(Token { tok: Tok::Ge, line });
                i += 2;
            }
            '[' => {
                out.push(Token {
                    tok: Tok::LBracket,
                    line,
                });
                i += 1;
            }
            ']' => {
                out.push(Token {
                    tok: Tok::RBracket,
                    line,
                });
                i += 1;
            }
            '{' => {
                out.push(Token {
                    tok: Tok::LBrace,
                    line,
                });
                i += 1;
            }
            '}' => {
                out.push(Token {
                    tok: Tok::RBrace,
                    line,
                });
                i += 1;
            }
            '(' => {
                out.push(Token {
                    tok: Tok::LParen,
                    line,
                });
                i += 1;
            }
            ')' => {
                out.push(Token {
                    tok: Tok::RParen,
                    line,
                });
                i += 1;
            }
            ',' => {
                out.push(Token {
                    tok: Tok::Comma,
                    line,
                });
                i += 1;
            }
            ':' => {
                out.push(Token {
                    tok: Tok::Colon,
                    line,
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
                let num: f64 = src[start..i].parse().map_err(|_| LexError {
                    msg: format!("invalid number '{}'", &src[start..i]),
                    line,
                })?;
                out.push(Token {
                    tok: Tok::Num(num),
                    line,
                });
            }
            c if c.is_ascii_alphabetic() => {
                let start = i;
                while i < n {
                    let d = bytes[i] as char;
                    if d.is_ascii_alphanumeric() || d == '-' || d == '_' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(Token {
                    tok: Tok::Word(src[start..i].to_string()),
                    line,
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
}
