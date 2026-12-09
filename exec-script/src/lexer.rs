//! Lexer for portable `.vrun` scripts.

use crate::ast::{MAX_NESTING_DEPTH, Script, Word, WordPart};
use crate::error::Error;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TokenKind {
    Word(Word),
    Pipe,
    And,
    Or,
    Gt,
    GtGt,
    Ge,
    ErrGt,
    ErrGtGt,
    Lt,
    Le,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Semi,
    Newline,
}

pub(crate) fn tokenize_with_depth(source: &str, depth: usize) -> Result<Vec<Token>, Error> {
    if depth > MAX_NESTING_DEPTH {
        return Err(Error::Parse {
            line: 1,
            column: 1,
            message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
        });
    }
    let mut lexer = Lexer {
        src: source,
        pos: 0,
        line: 1,
        column: 1,
        depth,
    };
    lexer.run()
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    column: usize,
    depth: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(offset)
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn run(&mut self) -> Result<Vec<Token>, Error> {
        let mut tokens = Vec::new();
        while let Some(token) = self.next_token()? {
            tokens.push(token);
        }
        Ok(tokens)
    }

    fn next_token(&mut self) -> Result<Option<Token>, Error> {
        loop {
            let Some(ch) = self.peek() else {
                return Ok(None);
            };

            let line = self.line;
            let column = self.column;
            match ch {
                ' ' | '\t' | '\r' => {
                    self.advance();
                }
                '\n' => {
                    self.advance();
                    return Ok(Some(Token {
                        kind: TokenKind::Newline,
                        line,
                        column,
                    }));
                }
                '#' => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                }
                '\\' if self.is_line_continuation() => {
                    self.consume_line_continuation();
                }
                _ => {
                    if let Some(token) = self.lex_operator(ch, line, column)? {
                        return Ok(Some(token));
                    }
                    let word = self.read_word()?;
                    return Ok(Some(Token {
                        kind: TokenKind::Word(word),
                        line,
                        column,
                    }));
                }
            }
        }
    }

    fn lex_operator(
        &mut self,
        ch: char,
        line: usize,
        column: usize,
    ) -> Result<Option<Token>, Error> {
        let kind = match ch {
            ';' => {
                self.advance();
                TokenKind::Semi
            }
            '(' => {
                self.advance();
                TokenKind::LParen
            }
            ')' => {
                self.advance();
                TokenKind::RParen
            }
            '{' if self
                .peek_at(1)
                .is_none_or(|c| matches!(c, ' ' | '\t' | '\r' | '\n' | ';' | '#')) =>
            {
                self.advance();
                TokenKind::LBrace
            }
            '}' if self.peek_at(1).is_none_or(|c| {
                matches!(
                    c,
                    ' ' | '\t' | '\r' | '\n' | ';' | '#' | '|' | '&' | '>' | '<' | ')'
                )
            }) =>
            {
                self.advance();
                TokenKind::RBrace
            }
            '|' => {
                self.advance();
                if self.peek() == Some('|') {
                    self.advance();
                    TokenKind::Or
                } else {
                    TokenKind::Pipe
                }
            }
            '&' if self.peek_at(1) == Some('&') => {
                self.advance();
                self.advance();
                TokenKind::And
            }
            '&' => {
                return Err(Error::Parse {
                    line,
                    column,
                    message: "unexpected '&'; use '&&' for logical AND".to_owned(),
                });
            }
            '<' => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::Le
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                self.advance();
                if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::GtGt
                } else if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::Ge
                } else {
                    TokenKind::Gt
                }
            }
            '2' if self.peek_at(1) == Some('>') => {
                self.advance();
                self.advance();
                if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::ErrGtGt
                } else {
                    TokenKind::ErrGt
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(Token { kind, line, column }))
    }

    fn is_line_continuation(&self) -> bool {
        self.peek() == Some('\\')
            && (self.peek_at(1) == Some('\n')
                || (self.peek_at(1) == Some('\r') && self.peek_at(2) == Some('\n')))
    }

    fn consume_line_continuation(&mut self) {
        self.advance(); // '\'
        if self.peek() == Some('\r') {
            self.advance();
        }
        if self.peek() == Some('\n') {
            self.advance();
        }
    }

    fn read_word(&mut self) -> Result<Word, Error> {
        let mut parts: Vec<WordPart> = Vec::new();

        while let Some(ch) = self.peek() {
            if is_word_delimiter(ch) {
                break;
            }
            if ch == '\\' && self.is_line_continuation() {
                self.consume_line_continuation();
                continue;
            }

            match ch {
                '\'' => {
                    let text = self.read_single_quoted()?;
                    push_part(&mut parts, WordPart::Literal(text));
                }
                '"' => {
                    self.read_double_quoted(&mut parts)?;
                }
                '$' if self.peek_at(1) == Some('(') => {
                    let script = self.read_command_subst()?;
                    push_part(&mut parts, WordPart::CommandSubst(script));
                }
                '\\' => {
                    self.advance();
                    if let Some(next) = self.peek()
                        && is_escapable_unquoted(next)
                    {
                        self.advance();
                        push_part(&mut parts, WordPart::Literal(next.to_string()));
                    } else {
                        push_part(&mut parts, WordPart::Literal("\\".to_owned()));
                    }
                }
                _ => {
                    let mut buf = String::new();
                    while let Some(c) = self.peek() {
                        if is_word_delimiter(c)
                            || matches!(c, '\'' | '"' | '\\')
                            || (c == '$' && self.peek_at(1) == Some('('))
                        {
                            break;
                        }
                        buf.push(c);
                        self.advance();
                    }
                    // Keep a trailing unquoted ':' or ',' as its own part so `case` labels can
                    // strip it without touching punctuation inside quotes.
                    let at_word_end = self.peek().is_none_or(is_word_delimiter);
                    if at_word_end && matches!(buf.chars().last(), Some(':' | ',')) {
                        let punct = buf.pop().expect("checked trailing punctuation");
                        if !buf.is_empty() {
                            push_part(&mut parts, WordPart::Expandable(buf));
                        }
                        parts.push(WordPart::Literal(punct.to_string()));
                    } else if !buf.is_empty() {
                        push_part(&mut parts, WordPart::Expandable(buf));
                    }
                }
            }
        }

        Ok(Word { parts })
    }

    fn read_single_quoted(&mut self) -> Result<String, Error> {
        let start_line = self.line;
        let start_col = self.column;
        self.advance(); // opening '\''

        let mut buf = String::new();
        while let Some(ch) = self.advance() {
            if ch == '\'' {
                return Ok(buf);
            }
            buf.push(ch);
        }

        Err(Error::Parse {
            line: start_line,
            column: start_col,
            message: "unterminated single-quoted string".to_owned(),
        })
    }

    fn read_double_quoted(&mut self, parts: &mut Vec<WordPart>) -> Result<(), Error> {
        let start_line = self.line;
        let start_col = self.column;
        self.advance(); // opening '"'

        let mut expandable = String::new();
        while let Some(ch) = self.advance() {
            match ch {
                '"' => {
                    if !expandable.is_empty() {
                        push_part(parts, WordPart::Expandable(expandable));
                    } else if parts.is_empty() {
                        push_part(parts, WordPart::Literal(String::new()));
                    }
                    return Ok(());
                }
                '\\' => {
                    let Some(escaped) = self.advance() else {
                        return Err(Error::Parse {
                            line: start_line,
                            column: start_col,
                            message: "unterminated double-quoted string".to_owned(),
                        });
                    };
                    match escaped {
                        '"' | '\\' | '$' => {
                            if !expandable.is_empty() {
                                push_part(
                                    parts,
                                    WordPart::Expandable(std::mem::take(&mut expandable)),
                                );
                            }
                            push_part(parts, WordPart::Literal(escaped.to_string()));
                        }
                        'n' => expandable.push('\n'),
                        't' => expandable.push('\t'),
                        'r' => expandable.push('\r'),
                        '\r' if self.peek() == Some('\n') => {
                            self.advance();
                        }
                        '\n' => {}
                        other => {
                            expandable.push('\\');
                            expandable.push(other);
                        }
                    }
                }
                '$' if self.peek() == Some('(') => {
                    if !expandable.is_empty() {
                        push_part(parts, WordPart::Expandable(std::mem::take(&mut expandable)));
                    }
                    let script = self.read_command_subst_from_lparen()?;
                    push_part(parts, WordPart::CommandSubst(script));
                }
                other => expandable.push(other),
            }
        }

        Err(Error::Parse {
            line: start_line,
            column: start_col,
            message: "unterminated double-quoted string".to_owned(),
        })
    }

    fn read_command_subst(&mut self) -> Result<Script, Error> {
        self.advance(); // '$'
        self.read_command_subst_from_lparen()
    }

    fn read_command_subst_from_lparen(&mut self) -> Result<Script, Error> {
        #[derive(Clone, Copy)]
        enum Frame {
            Plain { depth: usize },
            DoubleQuote,
        }

        let start_line = self.line;
        let start_col = self.column;
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error::Parse {
                line: start_line,
                column: start_col,
                message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
            });
        }
        self.advance(); // '('

        let mut stack = vec![Frame::Plain { depth: 1 }];
        let mut inner = String::new();

        while let Some(ch) = self.advance() {
            match stack.last_mut().expect("non-empty stack") {
                Frame::Plain { depth } => match ch {
                    '(' => {
                        *depth += 1;
                        inner.push(ch);
                    }
                    ')' => {
                        *depth -= 1;
                        if *depth == 0 {
                            stack.pop();
                            if stack.is_empty() {
                                return Script::parse_with_depth(&inner, self.depth + 1);
                            }
                        }
                        inner.push(ch);
                    }
                    '\'' => {
                        inner.push(ch);
                        while let Some(c) = self.advance() {
                            inner.push(c);
                            if c == '\'' {
                                break;
                            }
                        }
                    }
                    '"' => {
                        inner.push(ch);
                        stack.push(Frame::DoubleQuote);
                    }
                    '\\' => {
                        inner.push(ch);
                        if let Some(next) = self.advance() {
                            inner.push(next);
                        }
                    }
                    '#' if inner.is_empty()
                        || inner
                            .as_bytes()
                            .last()
                            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b';')) =>
                    {
                        inner.push(ch);
                        while let Some(c) = self.advance() {
                            inner.push(c);
                            if c == '\n' {
                                break;
                            }
                        }
                    }
                    _ => inner.push(ch),
                },
                Frame::DoubleQuote => match ch {
                    '"' => {
                        inner.push(ch);
                        stack.pop();
                    }
                    '\\' => {
                        inner.push(ch);
                        if let Some(next) = self.advance() {
                            inner.push(next);
                        }
                    }
                    '$' if self.peek() == Some('(') => {
                        inner.push(ch);
                        let lparen = self.advance().expect("checked '('");
                        inner.push(lparen);
                        stack.push(Frame::Plain { depth: 1 });
                    }
                    _ => inner.push(ch),
                },
            }
        }

        Err(Error::Parse {
            line: start_line,
            column: start_col,
            message: "unterminated command substitution '$('".to_owned(),
        })
    }
}

fn is_escapable_unquoted(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\'' | '"' | '$' | '\\' | '|' | '&' | '>' | '<' | '(' | ')' | ';' | '#'
    )
}

fn is_word_delimiter(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\r' | '\n' | '|' | '&' | '>' | '<' | '(' | ')' | ';'
    )
}

fn push_part(parts: &mut Vec<WordPart>, part: WordPart) {
    match (parts.last_mut(), &part) {
        (Some(WordPart::Literal(existing)), WordPart::Literal(next))
        | (Some(WordPart::Expandable(existing)), WordPart::Expandable(next)) => {
            existing.push_str(next);
        }
        _ => parts.push(part),
    }
}
