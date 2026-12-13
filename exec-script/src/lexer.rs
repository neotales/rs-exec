//! Lexer for portable `.vrun` scripts.

use crate::ast::{Block, MAX_NESTING_DEPTH, Word, WordPart};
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
    StderrToStdout,
    StdoutToStderr,
    BothCreate,
    BothAppend,
    HereString,
    HereDoc(Word),
    Lt,
    Le,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Semi,
    Newline,
}

pub(crate) const MAX_SOURCE_BYTES: usize = 1024 * 1024;

pub(crate) fn tokenize_at(
    source: &str,
    depth: usize,
    line: usize,
    column: usize,
) -> Result<Vec<Token>, Error> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Error::Parse {
            line,
            column,
            message: "maximum source size exceeded".to_owned(),
        });
    }
    if depth > MAX_NESTING_DEPTH {
        return Err(Error::Parse {
            line,
            column,
            message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
        });
    }
    let mut lexer = Lexer {
        src: source,
        pos: 0,
        line,
        column,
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
        let mut tokens: Vec<Token> = Vec::new();
        let mut pending: Vec<(usize, String, bool)> = Vec::new();
        while let Some(token) = self.next_token()? {
            if tokens.len() >= 65_536 {
                return Err(Error::Parse {
                    line: token.line,
                    column: token.column,
                    message: "maximum token count exceeded".to_owned(),
                });
            }
            if matches!(token.kind, TokenKind::Newline) {
                for (index, delimiter, quoted) in pending.drain(..) {
                    let body = self.read_heredoc_body(
                        &delimiter,
                        quoted,
                        tokens[index].line,
                        tokens[index].column,
                    )?;
                    tokens[index].kind = TokenKind::HereDoc(body);
                }
            }
            if matches!(token.kind, TokenKind::HereDoc(_)) {
                // The operator consumed and recorded its delimiter in the placeholder.
                let TokenKind::HereDoc(ref delimiter) = token.kind else {
                    unreachable!()
                };
                let mut text = String::new();
                for part in &delimiter.parts {
                    match part {
                        WordPart::Literal(s) | WordPart::Expandable(s) => text.push_str(s),
                        _ => {
                            return Err(Error::Parse {
                                line: token.line,
                                column: token.column,
                                message: "invalid here-document delimiter".to_owned(),
                            });
                        }
                    }
                }
                pending.push((tokens.len(), text, !delimiter.unquoted));
            }
            tokens.push(token);
        }
        if !pending.is_empty() {
            let opener = &tokens[pending[0].0];
            return Err(Error::Parse {
                line: opener.line,
                column: opener.column,
                message: "unterminated here-document".to_owned(),
            });
        }
        Ok(tokens)
    }

    fn read_heredoc_body(
        &mut self,
        delimiter: &str,
        quoted: bool,
        opener_line: usize,
        opener_column: usize,
    ) -> Result<Word, Error> {
        let body_start = self.pos;
        let body_line = self.line;
        let body_column = self.column;
        let body_end;
        loop {
            if self.peek().is_none() {
                return Err(Error::Parse {
                    line: opener_line,
                    column: opener_column,
                    message: "unterminated here-document".to_owned(),
                });
            }
            let start = self.pos;
            while self.peek().is_some_and(|c| c != '\n') {
                self.advance();
            }
            let end = self.pos;
            let line = self.src[start..end]
                .strip_suffix('\r')
                .unwrap_or(&self.src[start..end]);
            let newline = self.peek() == Some('\n');
            if newline {
                self.advance();
            }
            if line == delimiter {
                body_end = start;
                break;
            }
        }
        if quoted {
            return Ok(Word {
                parts: vec![WordPart::Literal(self.src[body_start..body_end].to_owned())],
                unquoted: false,
            });
        }
        let mut body = Lexer {
            src: &self.src[..body_end],
            pos: body_start,
            line: body_line,
            column: body_column,
            depth: self.depth,
        };
        body.read_expandable_heredoc()
    }

    fn read_expandable_heredoc(&mut self) -> Result<Word, Error> {
        let mut parts = Vec::new();
        let mut text = String::new();
        while let Some(ch) = self.peek() {
            if ch == '\\' {
                self.advance();
                match self.peek() {
                    Some('$' | '\\') => {
                        if !text.is_empty() {
                            push_part(&mut parts, WordPart::Expandable(std::mem::take(&mut text)));
                        }
                        let escaped = self.advance().expect("checked escape");
                        push_part(&mut parts, WordPart::Literal(escaped.to_string()));
                    }
                    Some('\n') => {
                        self.advance();
                    }
                    Some('\r') if self.peek_at(1) == Some('\n') => {
                        self.advance();
                        self.advance();
                    }
                    _ => text.push('\\'),
                }
            } else if ch == '$' && self.peek_at(1) == Some('$') {
                text.push_str("$$");
                self.advance();
                self.advance();
            } else if ch == '$' && self.peek_at(1) == Some('(') {
                if !text.is_empty() {
                    push_part(&mut parts, WordPart::Expandable(std::mem::take(&mut text)));
                }
                self.advance();
                if self.peek_at(1) == Some('(') {
                    push_part(&mut parts, WordPart::Arithmetic(self.read_arithmetic()?));
                } else {
                    push_part(
                        &mut parts,
                        WordPart::CommandSubst(self.read_command_subst_from_lparen()?),
                    );
                }
            } else if ch == '$' && self.peek_at(1) == Some('@') {
                return Err(Error::Parse {
                    line: self.line,
                    column: self.column,
                    message: "$@ must be a standalone double-quoted word".to_owned(),
                });
            } else {
                text.push(ch);
                self.advance();
            }
        }
        if !text.is_empty() || parts.is_empty() {
            push_part(&mut parts, WordPart::Expandable(text));
        }
        Ok(Word {
            parts,
            unquoted: true,
        })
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
            '&' if self.peek_at(1) == Some('>') => {
                self.advance();
                self.advance();
                if self.peek() == Some('>') {
                    self.advance();
                    TokenKind::BothAppend
                } else {
                    TokenKind::BothCreate
                }
            }
            '&' => {
                return Err(Error::Parse {
                    line,
                    column,
                    message: "unexpected '&'; use '&&' for logical AND".to_owned(),
                });
            }
            '<' => self.lex_input_operator(line, column)?,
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
            '1' if self.src[self.pos..].starts_with("1>&2") => {
                for _ in 0..4 {
                    self.advance();
                }
                TokenKind::StdoutToStderr
            }
            '2' if self.peek_at(1) == Some('>') => {
                self.advance();
                self.advance();
                if self.src[self.pos..].starts_with("&1") {
                    self.advance();
                    self.advance();
                    TokenKind::StderrToStdout
                } else if self.peek() == Some('>') {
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

    fn lex_input_operator(&mut self, line: usize, column: usize) -> Result<TokenKind, Error> {
        self.advance();
        if self.peek() == Some('<') {
            self.advance();
            if self.peek() == Some('<') {
                self.advance();
                Ok(TokenKind::HereString)
            } else {
                while matches!(self.peek(), Some(' ' | '\t')) {
                    self.advance();
                }
                if self.peek().is_none_or(is_word_delimiter) {
                    return Err(Error::Parse {
                        line,
                        column,
                        message: "missing here-document delimiter".to_owned(),
                    });
                }
                Ok(TokenKind::HereDoc(self.read_word()?))
            }
        } else if self.peek() == Some('=') {
            self.advance();
            Ok(TokenKind::Le)
        } else {
            Ok(TokenKind::Lt)
        }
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
        let mut unquoted = true;
        if self.src[self.pos..].starts_with("\"$@\"")
            && self.src[self.pos + 4..]
                .chars()
                .next()
                .is_none_or(is_word_delimiter)
        {
            for _ in 0..4 {
                self.advance();
            }
            return Ok(Word {
                parts: vec![WordPart::AllArgs],
                unquoted: false,
            });
        }

        while let Some(ch) = self.peek() {
            if is_word_delimiter(ch) {
                break;
            }
            if ch == '\\' && self.is_line_continuation() {
                unquoted = false;
                self.consume_line_continuation();
                continue;
            }

            match ch {
                '\'' => {
                    unquoted = false;
                    let text = self.read_single_quoted()?;
                    push_part(&mut parts, WordPart::Literal(text));
                }
                '"' => {
                    unquoted = false;
                    self.read_double_quoted(&mut parts)?;
                }
                '$' if self.peek_at(1) == Some('(') => {
                    if self.peek_at(2) == Some('(') {
                        self.advance();
                        push_part(&mut parts, WordPart::Arithmetic(self.read_arithmetic()?));
                    } else {
                        let script = self.read_command_subst()?;
                        push_part(&mut parts, WordPart::CommandSubst(script));
                    }
                }
                '\\' => {
                    unquoted = false;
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
                    if ch == '$' && self.peek_at(1) == Some('@') {
                        return Err(Error::Parse {
                            line: self.line,
                            column: self.column,
                            message: "$@ must be a standalone double-quoted word".to_owned(),
                        });
                    }
                    let mut buf = String::new();
                    while let Some(c) = self.peek() {
                        if c == '$' && self.peek_at(1) == Some('$') {
                            buf.push_str("$$");
                            self.advance();
                            self.advance();
                            continue;
                        }
                        if is_word_delimiter(c)
                            || matches!(c, '\'' | '"' | '\\')
                            || (c == '$' && self.peek_at(1) == Some('('))
                            || (c == '$' && self.peek_at(1) == Some('@'))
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

        Ok(Word { parts, unquoted })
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
                '$' if self.peek() == Some('$') => {
                    self.advance();
                    expandable.push_str("$$");
                }
                '$' if self.peek() == Some('(') => {
                    if !expandable.is_empty() {
                        push_part(parts, WordPart::Expandable(std::mem::take(&mut expandable)));
                    }
                    if self.peek_at(1) == Some('(') {
                        push_part(parts, WordPart::Arithmetic(self.read_arithmetic()?));
                    } else {
                        let script = self.read_command_subst_from_lparen()?;
                        push_part(parts, WordPart::CommandSubst(script));
                    }
                }
                '$' if self.peek() == Some('@') => {
                    return Err(Error::Parse {
                        line: self.line,
                        column: self.column.saturating_sub(1),
                        message: "$@ must be a standalone double-quoted word".to_owned(),
                    });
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

    fn read_command_subst(&mut self) -> Result<Block, Error> {
        self.advance(); // '$'
        self.read_command_subst_from_lparen()
    }

    // The dollar sign has already been consumed.
    fn read_arithmetic(&mut self) -> Result<crate::arithmetic::Arithmetic, Error> {
        let line = self.line;
        let column = self.column;
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error::Parse {
                line,
                column,
                message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
            });
        }
        self.advance();
        self.advance();
        let base = crate::arithmetic::Span {
            line: self.line,
            column: self.column,
        };
        let start = self.pos;
        let mut nested = 0usize;
        while let Some(ch) = self.peek() {
            if ch == ')' {
                if nested == 0 && self.peek_at(1) == Some(')') {
                    let end = self.pos;
                    self.advance();
                    self.advance();
                    return crate::arithmetic::Arithmetic::parse(
                        &self.src[start..end],
                        base,
                        MAX_NESTING_DEPTH - self.depth - 1,
                    )
                    .map_err(Error::Arithmetic);
                }
                nested = nested.saturating_sub(1);
            } else if ch == '(' {
                nested += 1;
            }
            self.advance();
        }
        Err(Error::Parse {
            line,
            column,
            message: "unterminated arithmetic expansion".to_owned(),
        })
    }

    fn read_command_subst_from_lparen(&mut self) -> Result<Block, Error> {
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
        let inner_start = self.pos;
        let inner_line = self.line;
        let inner_column = self.column;
        let mut heredocs: Vec<(String, usize, usize)> = Vec::new();

        while let Some(ch) = self.advance() {
            match stack.last_mut().expect("non-empty stack") {
                Frame::Plain { depth } => match ch {
                    '<' if self.peek() == Some('<') && self.peek_at(1) != Some('<') => {
                        heredocs.push(self.scan_heredoc_header()?);
                    }
                    '<' if self.peek() == Some('<') && self.peek_at(1) == Some('<') => {
                        self.advance();
                        self.advance();
                    }
                    '\n' => {
                        for (delimiter, opener_line, opener_column) in heredocs.drain(..) {
                            self.skip_heredoc(&delimiter, opener_line, opener_column)?;
                        }
                    }
                    '(' => {
                        *depth += 1;
                    }
                    ')' => {
                        *depth -= 1;
                        if *depth == 0 {
                            stack.pop();
                            if stack.is_empty() {
                                check_heredocs_complete(&heredocs)?;
                                return Block::parse_at(
                                    &self.src[inner_start..self.pos - 1],
                                    self.depth + 1,
                                    inner_line,
                                    inner_column,
                                );
                            }
                        }
                    }
                    '\'' => {
                        self.skip_single_quote();
                    }
                    '"' => {
                        stack.push(Frame::DoubleQuote);
                    }
                    '\\' => {
                        self.advance();
                    }
                    '#' if self.pos - 1 == inner_start
                        || self
                            .src
                            .as_bytes()
                            .get(self.pos - 2)
                            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b';')) =>
                    {
                        self.skip_comment();
                    }
                    _ => {}
                },
                Frame::DoubleQuote => match ch {
                    '"' => {
                        stack.pop();
                    }
                    '\\' => {
                        self.advance();
                    }
                    '$' if self.peek() == Some('$') => {
                        self.advance();
                    }
                    '$' if self.peek() == Some('(') => {
                        self.advance();
                        stack.push(Frame::Plain { depth: 1 });
                    }
                    _ => {}
                },
            }
        }

        check_heredocs_complete(&heredocs)?;
        Err(Error::Parse {
            line: start_line,
            column: start_col,
            message: "unterminated command substitution '$('".to_owned(),
        })
    }

    fn scan_heredoc_header(&mut self) -> Result<(String, usize, usize), Error> {
        let opener_line = self.line;
        let opener_column = self.column - 1;
        self.advance();
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.advance();
        }
        if self.peek().is_none_or(is_word_delimiter) {
            return Err(Error::Parse {
                line: self.line,
                column: self.column,
                message: "missing here-document delimiter".to_owned(),
            });
        }
        let delimiter = self.read_word()?;
        let mut text = String::new();
        for part in delimiter.parts {
            match part {
                WordPart::Literal(s) | WordPart::Expandable(s) => text.push_str(&s),
                _ => {
                    return Err(Error::Parse {
                        line: self.line,
                        column: self.column,
                        message: "invalid here-document delimiter".to_owned(),
                    });
                }
            }
        }
        Ok((text, opener_line, opener_column))
    }

    fn skip_single_quote(&mut self) {
        while let Some(c) = self.advance() {
            if c == '\'' {
                break;
            }
        }
    }

    fn skip_comment(&mut self) {
        while self.peek().is_some_and(|c| c != '\n') {
            self.advance();
        }
    }

    fn skip_heredoc(&mut self, delimiter: &str, line: usize, column: usize) -> Result<(), Error> {
        loop {
            if self.peek().is_none() {
                return Err(Error::Parse {
                    line,
                    column,
                    message: "unterminated here-document".to_owned(),
                });
            }
            let start = self.pos;
            while self.peek().is_some_and(|c| c != '\n') {
                self.advance();
            }
            let end = self.pos;
            if self.peek() == Some('\n') {
                self.advance();
            }
            let body_line = self.src[start..end]
                .strip_suffix('\r')
                .unwrap_or(&self.src[start..end]);
            if body_line == delimiter {
                return Ok(());
            }
        }
    }
}

fn check_heredocs_complete(heredocs: &[(String, usize, usize)]) -> Result<(), Error> {
    if let Some((_, line, column)) = heredocs.first() {
        return Err(Error::Parse {
            line: *line,
            column: *column,
            message: "unterminated here-document".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
fn tokenize_with_depth(source: &str, depth: usize) -> Result<Vec<Token>, Error> {
    tokenize_at(source, depth, 1, 1)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_and_queued_heredocs() {
        let tokens = tokenize_with_depth(
            "cmd 2>&1 &>out &>>log <<<x <<A <<'B'\r\none $x\r\nA\r\ntwo $x\r\nB\r\n",
            0,
        )
        .unwrap();
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t.kind, TokenKind::StderrToStdout))
        );
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t.kind, TokenKind::BothCreate))
        );
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t.kind, TokenKind::BothAppend))
        );
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t.kind, TokenKind::HereString))
        );
        let bodies: Vec<_> = tokens
            .iter()
            .filter_map(|t| match &t.kind {
                TokenKind::HereDoc(word) => Some(&word.parts),
                _ => None,
            })
            .collect();
        assert_eq!(
            bodies,
            vec![
                &vec![WordPart::Expandable("one $x\r\n".into())],
                &vec![WordPart::Literal("two $x\r\n".into())]
            ]
        );
    }

    #[test]
    fn all_args_requires_its_own_quoted_word() {
        assert!(matches!(&tokenize_with_depth("\"$@\"", 0).unwrap()[0].kind,
            TokenKind::Word(Word { parts, .. }) if matches!(parts.as_slice(), [WordPart::AllArgs])));
        for input in ["$@", "\"x$@\"", "${x:-$@}"] {
            assert!(tokenize_with_depth(input, 0).is_err(), "{input}");
        }
        for input in ["'$@'", r"\$@"] {
            assert!(tokenize_with_depth(input, 0).is_ok(), "{input}");
        }
    }

    #[test]
    fn arithmetic_and_unterminated_heredoc() {
        assert!(
            matches!(&tokenize_with_depth("echo $((1+(2)))", 0).unwrap()[1].kind,
            TokenKind::Word(Word { parts, .. }) if matches!(parts.as_slice(), [WordPart::Arithmetic(_)]))
        );
        assert!(tokenize_with_depth("cat <<EOF\nbody\n", 0).is_err());
    }

    #[test]
    fn nested_heredoc_does_not_close_substitution() {
        let tokens =
            tokenize_with_depth("echo $(cat <<EOF # header\n) inside\nEOF\n)\n", 0).unwrap();
        assert!(
            matches!(&tokens[1].kind, TokenKind::Word(Word { parts, .. })
            if matches!(parts.as_slice(), [WordPart::CommandSubst(_)]))
        );
    }

    #[test]
    fn heredoc_expands_without_word_splitting() {
        let tokens =
            tokenize_with_depth("cat <<EOF\n a \\$x $(echo hi) $((1+2)) \\\nnext\nEOF\n", 0)
                .unwrap();
        let word = tokens
            .iter()
            .find_map(|t| match &t.kind {
                TokenKind::HereDoc(word) => Some(word),
                _ => None,
            })
            .unwrap();
        assert!(
            word.parts
                .iter()
                .any(|p| matches!(p, WordPart::Literal(s) if s == "$"))
        );
        assert!(
            word.parts
                .iter()
                .any(|p| matches!(p, WordPart::CommandSubst(_)))
        );
        assert!(
            word.parts
                .iter()
                .any(|p| matches!(p, WordPart::Arithmetic(_)))
        );
        assert!(matches!(word.parts.last(), Some(WordPart::Expandable(s)) if s == " next\n"));
    }

    #[test]
    fn heredoc_errors_point_to_their_opener() {
        for (source, expected) in [
            ("echo <<END", (1, 6)),
            ("echo <<END\nbody\n", (1, 6)),
            ("a\n  cat <<A <<B\nx\nA\n", (2, 11)),
            ("echo $(cat <<END\nbody\n", (1, 12)),
            ("a\n echo $(cat <<END\nbody\n", (2, 13)),
        ] {
            match tokenize_with_depth(source, 0).unwrap_err() {
                Error::Parse {
                    line,
                    column,
                    message,
                } => {
                    assert_eq!((line, column), expected, "{source:?}");
                    assert_eq!(message, "unterminated here-document");
                }
                other => panic!("unexpected error: {other}"),
            }
        }
    }

    #[test]
    fn nested_parse_errors_have_outer_positions() {
        for (source, expected) in [
            ("echo $(echo $((1+)))", (1, 18)),
            ("echo $(\n echo $((1+))\n)", (2, 12)),
        ] {
            match tokenize_with_depth(source, 0).unwrap_err() {
                Error::Arithmetic(error) => {
                    assert_eq!((error.span.line, error.span.column), expected);
                }
                other => panic!("unexpected error: {other}"),
            }
        }
    }

    #[test]
    fn quote_provenance_and_escaped_special_parameters() {
        let tokens =
            tokenize_with_depth(r#"raw "raw" 'raw' r\aw \$@ "$#" \$# "$@" $#"#, 0).unwrap();
        let words: Vec<_> = tokens
            .iter()
            .filter_map(|token| match &token.kind {
                TokenKind::Word(word) => Some(word),
                _ => None,
            })
            .collect();
        assert_eq!(
            words.iter().map(|w| w.unquoted).collect::<Vec<_>>(),
            vec![true, false, false, false, false, false, false, false, true]
        );
        assert!(matches!(words[4].parts.first(), Some(WordPart::Literal(s)) if s == "$"));
        assert!(matches!(words[5].parts.first(), Some(WordPart::Expandable(s)) if s == "$#"));
        assert!(matches!(words[6].parts.first(), Some(WordPart::Literal(s)) if s == "$"));
        assert!(matches!(words[7].parts.as_slice(), [WordPart::AllArgs]));
        assert!(matches!(words[8].parts.first(), Some(WordPart::Expandable(s)) if s == "$#"));
    }
}
