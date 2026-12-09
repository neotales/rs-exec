//! Recursive-descent parser for portable `.vrun` scripts.

use std::collections::BTreeSet;

use crate::ast::{
    CatchArm, CommandExpr, CompareOp, Condition, IfBranch, IfExpr, List, ListOp, MAX_NESTING_DEPTH,
    Node, Pipeline, Redirect, Script, SwitchArm, SwitchExpr, TestOp, TryExpr, Word, WordPart,
};
use crate::error::Error;
use crate::lexer::{Token, TokenKind};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopAt {
    Eof,
    RParen,
    RBrace,
}

pub(crate) fn parse_tokens_with_depth(tokens: &[Token], depth: usize) -> Result<Script, Error> {
    if depth > MAX_NESTING_DEPTH {
        return Err(Error::Parse {
            line: 1,
            column: 1,
            message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
        });
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth,
        switch_depth: 0,
    };
    let script = parser.parse_script(StopAt::Eof)?;
    if let Some(token) = parser.peek() {
        return Err(Error::Parse {
            line: token.line,
            column: token.column,
            message: format!("unexpected token {}", describe_token(&token.kind)),
        });
    }
    Ok(script)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
    switch_depth: usize,
}

impl<'a> Parser<'a> {
    fn enter_nesting(&mut self, line: usize, column: usize) -> Result<(), Error> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Error::Parse {
                line,
                column,
                message: format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"),
            });
        }
        self.depth += 1;
        Ok(())
    }

    const fn leave_nesting(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn skip_separators(&mut self) {
        while matches!(
            self.peek().map(|tok| &tok.kind),
            Some(TokenKind::Newline | TokenKind::Semi)
        ) {
            self.advance();
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek().map(|tok| &tok.kind), Some(TokenKind::Newline)) {
            self.advance();
        }
    }

    fn peek_after_newlines(&self) -> Option<&'a Token> {
        let mut idx = self.pos;
        while let Some(tok) = self.tokens.get(idx) {
            if tok.kind != TokenKind::Newline {
                return Some(tok);
            }
            idx += 1;
        }
        None
    }

    fn parse_script(&mut self, stop: StopAt) -> Result<Script, Error> {
        let mut statements = Vec::new();

        loop {
            self.skip_separators();
            match self.peek() {
                None => break,
                Some(tok) if tok.kind == TokenKind::RParen => {
                    if stop == StopAt::RParen {
                        break;
                    }
                    return Err(Error::Parse {
                        line: tok.line,
                        column: tok.column,
                        message: "unexpected ')'".to_owned(),
                    });
                }
                Some(tok) if tok.kind == TokenKind::RBrace => {
                    if stop == StopAt::RBrace {
                        break;
                    }
                    return Err(Error::Parse {
                        line: tok.line,
                        column: tok.column,
                        message: "unexpected '}'".to_owned(),
                    });
                }
                _ => {
                    statements.push(self.parse_list()?);
                }
            }
        }

        Ok(Script { statements })
    }

    fn parse_list(&mut self) -> Result<List, Error> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();

        loop {
            let op = match self.peek().map(|tok| &tok.kind) {
                Some(TokenKind::And) => ListOp::And,
                Some(TokenKind::Or) => ListOp::Or,
                _ => break,
            };
            self.advance();
            self.skip_newlines();
            let rhs = self.parse_pipeline()?;
            rest.push((op, rhs));
        }

        Ok(List { first, rest })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, Error> {
        let mut stages = vec![self.parse_node()?];

        while matches!(self.peek().map(|tok| &tok.kind), Some(TokenKind::Pipe)) {
            self.advance();
            self.skip_newlines();
            stages.push(self.parse_node()?);
        }

        Ok(Pipeline { stages })
    }

    fn parse_node(&mut self) -> Result<Node, Error> {
        let Some(token) = self.peek() else {
            return Err(self.eof_error("expected a command or '('"));
        };

        if token.kind == TokenKind::LParen {
            return self.parse_group();
        }

        if let TokenKind::Word(word) = &token.kind {
            match word_as_keyword(word) {
                Some("if") => return self.parse_if(),
                Some("try") => return self.parse_try(),
                Some("switch") => return self.parse_switch(),
                Some("break") => return self.parse_break(),
                _ => {}
            }
        }

        let mut words = Vec::new();
        let mut redirects = Vec::new();

        loop {
            if self.is_redirect_start() {
                redirects.push(self.parse_redirect()?);
            } else if let Some(tok) = self.peek()
                && let TokenKind::Word(word) = &tok.kind
            {
                words.push(word.clone());
                self.advance();
            } else {
                break;
            }
        }

        if words.is_empty() {
            let Some(tok) = self.peek() else {
                return Err(self.eof_error("expected a command"));
            };
            return Err(Error::Parse {
                line: tok.line,
                column: tok.column,
                message: format!("expected a command, found {}", describe_token(&tok.kind)),
            });
        }

        Ok(Node::Command(CommandExpr { words, redirects }))
    }

    fn parse_group(&mut self) -> Result<Node, Error> {
        let open = self.advance().expect("checked LParen");
        let open_line = open.line;
        let open_col = open.column;
        self.enter_nesting(open_line, open_col)?;

        // `break` only applies to a switch in the same script, not to a subshell group.
        let saved_switch_depth = self.switch_depth;
        self.switch_depth = 0;
        let script = self.parse_script(StopAt::RParen);
        self.switch_depth = saved_switch_depth;
        let script = script?;
        self.leave_nesting();
        let Some(close) = self.peek() else {
            return Err(Error::Parse {
                line: open_line,
                column: open_col,
                message: "unclosed '('".to_owned(),
            });
        };
        if close.kind != TokenKind::RParen {
            return Err(Error::Parse {
                line: close.line,
                column: close.column,
                message: format!("expected ')', found {}", describe_token(&close.kind)),
            });
        }
        self.advance();

        if script.statements.is_empty() {
            return Err(Error::Parse {
                line: open_line,
                column: open_col,
                message: "empty command group '()'".to_owned(),
            });
        }

        let redirects = self.parse_trailing_redirects()?;
        Ok(Node::Group { script, redirects })
    }

    fn parse_if(&mut self) -> Result<Node, Error> {
        let if_tok = self.advance().expect("checked if keyword");
        self.enter_nesting(if_tok.line, if_tok.column)?;
        let first = self.parse_if_branch(if_tok.line, if_tok.column)?;
        let mut branches = vec![first];
        let mut else_branch = None;

        while let Some(next_tok) = self.peek_after_newlines() {
            let TokenKind::Word(word) = &next_tok.kind else {
                break;
            };
            match word_as_keyword(word) {
                Some("elseif" | "elif") => {
                    self.skip_newlines();
                    let kw = self.advance().expect("checked elseif");
                    branches.push(self.parse_if_branch(kw.line, kw.column)?);
                }
                Some("else") => {
                    self.skip_newlines();
                    let kw = self.advance().expect("checked else");
                    if let Some(after_else) = self.peek()
                        && let TokenKind::Word(next_word) = &after_else.kind
                        && word_as_keyword(next_word) == Some("if")
                    {
                        let if_kw = self.advance().expect("checked else if");
                        branches.push(self.parse_if_branch(if_kw.line, if_kw.column)?);
                        continue;
                    }
                    else_branch = Some(self.parse_brace_block(kw.line, kw.column)?);
                    break;
                }
                _ => break,
            }
        }

        self.leave_nesting();
        let redirects = self.parse_trailing_redirects()?;
        Ok(Node::If(IfExpr {
            branches,
            else_branch,
            redirects,
        }))
    }

    fn parse_if_branch(&mut self, kw_line: usize, kw_col: usize) -> Result<IfBranch, Error> {
        let condition = self.parse_condition()?;
        let body = self.parse_brace_block(kw_line, kw_col)?;
        Ok(IfBranch { condition, body })
    }

    fn parse_try(&mut self) -> Result<Node, Error> {
        let try_tok = self.advance().expect("checked try keyword");
        self.enter_nesting(try_tok.line, try_tok.column)?;
        let body = self.parse_brace_block(try_tok.line, try_tok.column)?;
        if body.statements.is_empty() {
            return Err(Error::Parse {
                line: try_tok.line,
                column: try_tok.column,
                message: "empty try block".to_owned(),
            });
        }

        let mut catches: Vec<CatchArm> = Vec::new();
        let mut seen_codes: BTreeSet<i32> = BTreeSet::new();
        let mut bare_seen = false;

        loop {
            self.skip_newlines();
            let Some(next_tok) = self.peek() else {
                break;
            };
            if !token_is_keyword(next_tok, "catch") {
                break;
            }
            let catch_tok = self.advance().expect("checked catch keyword");
            if bare_seen {
                return Err(Error::Parse {
                    line: catch_tok.line,
                    column: catch_tok.column,
                    message: "bare 'catch' must be last".to_owned(),
                });
            }

            let arm = self.parse_catch_arm(catch_tok, &mut seen_codes)?;
            if arm.codes.is_empty() {
                bare_seen = true;
            }
            catches.push(arm);
        }

        if catches.is_empty() {
            return Err(Error::Parse {
                line: try_tok.line,
                column: try_tok.column,
                message: "expected 'catch' after try block".to_owned(),
            });
        }

        self.leave_nesting();
        let redirects = self.parse_trailing_redirects()?;
        Ok(Node::Try(TryExpr {
            body,
            catches,
            redirects,
        }))
    }

    fn parse_catch_arm(
        &mut self,
        catch_tok: &Token,
        seen_codes: &mut BTreeSet<i32>,
    ) -> Result<CatchArm, Error> {
        let mut codes = Vec::new();
        loop {
            let Some(tok) = self.peek() else {
                return Err(Error::Parse {
                    line: catch_tok.line,
                    column: catch_tok.column,
                    message: "expected '{' after 'catch'".to_owned(),
                });
            };
            if matches!(tok.kind, TokenKind::LBrace | TokenKind::Newline) {
                break;
            }
            let TokenKind::Word(word) = &tok.kind else {
                return Err(Error::Parse {
                    line: tok.line,
                    column: tok.column,
                    message: format!(
                        "expected an exit code or '{{' after 'catch', found {}",
                        describe_token(&tok.kind)
                    ),
                });
            };
            let Some(raw) = word_as_keyword(word) else {
                return Err(Error::Parse {
                    line: tok.line,
                    column: tok.column,
                    message: "expected an integer exit code after 'catch'".to_owned(),
                });
            };
            let code = raw.parse::<i32>().map_err(|_| Error::Parse {
                line: tok.line,
                column: tok.column,
                message: format!("invalid exit code '{raw}' after 'catch'"),
            })?;
            if code == 0 {
                return Err(Error::Parse {
                    line: tok.line,
                    column: tok.column,
                    message: "catch cannot match exit code 0".to_owned(),
                });
            }
            if !seen_codes.insert(code) {
                return Err(Error::Parse {
                    line: tok.line,
                    column: tok.column,
                    message: format!("duplicate catch exit code {code}"),
                });
            }
            codes.push(code);
            self.advance();
        }

        let body = self.parse_brace_block(catch_tok.line, catch_tok.column)?;
        if body.statements.is_empty() {
            return Err(Error::Parse {
                line: catch_tok.line,
                column: catch_tok.column,
                message: "empty catch block".to_owned(),
            });
        }
        Ok(CatchArm { codes, body })
    }

    fn parse_break(&mut self) -> Result<Node, Error> {
        let tok = self.advance().expect("checked break keyword");
        if self.switch_depth == 0 {
            return Err(Error::Parse {
                line: tok.line,
                column: tok.column,
                message: "'break' outside a switch".to_owned(),
            });
        }
        if let Some(next) = self.peek()
            && matches!(next.kind, TokenKind::Word(_))
        {
            return Err(Error::Parse {
                line: next.line,
                column: next.column,
                message: "'break' takes no arguments".to_owned(),
            });
        }
        Ok(Node::Break)
    }

    fn parse_switch(&mut self) -> Result<Node, Error> {
        let switch_tok = self.advance().expect("checked switch keyword");
        self.enter_nesting(switch_tok.line, switch_tok.column)?;
        self.switch_depth += 1;
        let result = self.parse_switch_inner(switch_tok);
        self.switch_depth = self.switch_depth.saturating_sub(1);
        self.leave_nesting();
        result
    }

    fn parse_switch_inner(&mut self, switch_tok: &Token) -> Result<Node, Error> {
        let (subject, brace_line, brace_col) = self.parse_switch_header(switch_tok)?;

        let mut arms: Vec<SwitchArm> = Vec::new();
        let mut default_seen = false;

        loop {
            self.skip_separators();
            let Some(tok) = self.peek() else {
                return Err(Error::Parse {
                    line: brace_line,
                    column: brace_col,
                    message: "unclosed switch '{'".to_owned(),
                });
            };
            if tok.kind == TokenKind::RBrace {
                self.advance();
                break;
            }
            arms.push(self.parse_switch_arm(tok, brace_line, brace_col, &mut default_seen)?);
        }

        if arms.is_empty() {
            return Err(Error::Parse {
                line: brace_line,
                column: brace_col,
                message: "empty switch block".to_owned(),
            });
        }
        if let Some(last) = arms.last()
            && last.fallthrough
        {
            return Err(Error::Parse {
                line: switch_tok.line,
                column: switch_tok.column,
                message: "'fallthrough' in the last switch arm".to_owned(),
            });
        }

        let redirects = self.parse_trailing_redirects()?;
        Ok(Node::Switch(SwitchExpr {
            subject,
            arms,
            redirects,
        }))
    }

    /// Parses `( WORD ) {` and returns the subject plus the opening brace position.
    fn parse_switch_header(&mut self, switch_tok: &Token) -> Result<(Word, usize, usize), Error> {
        let Some(open) = self.peek() else {
            return Err(Error::Parse {
                line: switch_tok.line,
                column: switch_tok.column,
                message: "expected '(' after 'switch'".to_owned(),
            });
        };
        if open.kind != TokenKind::LParen {
            return Err(Error::Parse {
                line: open.line,
                column: open.column,
                message: format!(
                    "expected '(' after 'switch', found {}",
                    describe_token(&open.kind)
                ),
            });
        }
        self.advance();

        let Some(subject_tok) = self.peek() else {
            return Err(Error::Parse {
                line: switch_tok.line,
                column: switch_tok.column,
                message: "expected a switch subject".to_owned(),
            });
        };
        let TokenKind::Word(subject) = &subject_tok.kind else {
            return Err(Error::Parse {
                line: subject_tok.line,
                column: subject_tok.column,
                message: format!(
                    "expected a switch subject, found {}",
                    describe_token(&subject_tok.kind)
                ),
            });
        };
        let subject = subject.clone();
        self.advance();

        let Some(close) = self.peek() else {
            return Err(Error::Parse {
                line: switch_tok.line,
                column: switch_tok.column,
                message: "expected ')' after the switch subject".to_owned(),
            });
        };
        if close.kind != TokenKind::RParen {
            return Err(Error::Parse {
                line: close.line,
                column: close.column,
                message: format!(
                    "expected ')' after the switch subject, found {}",
                    describe_token(&close.kind)
                ),
            });
        }
        self.advance();

        self.skip_newlines();
        let Some(brace) = self.peek() else {
            return Err(Error::Parse {
                line: switch_tok.line,
                column: switch_tok.column,
                message: "expected '{' after the switch subject".to_owned(),
            });
        };
        if brace.kind != TokenKind::LBrace {
            return Err(Error::Parse {
                line: brace.line,
                column: brace.column,
                message: format!(
                    "expected '{{' after the switch subject, found {}",
                    describe_token(&brace.kind)
                ),
            });
        }
        let brace_line = brace.line;
        let brace_col = brace.column;
        self.advance();
        Ok((subject, brace_line, brace_col))
    }

    fn parse_switch_arm(
        &mut self,
        tok: &Token,
        brace_line: usize,
        brace_col: usize,
        default_seen: &mut bool,
    ) -> Result<SwitchArm, Error> {
        match token_keyword_trimmed(tok) {
            Some("case") => {
                if *default_seen {
                    return Err(Error::Parse {
                        line: tok.line,
                        column: tok.column,
                        message: "'case' after 'default'".to_owned(),
                    });
                }
                let case_tok = self.advance().expect("checked case keyword");
                let labels = self.parse_case_labels(case_tok)?;
                let mut body = self.parse_switch_arm_body(brace_line, brace_col)?;
                let fallthrough = take_fallthrough(&mut body, case_tok.line, case_tok.column)?;
                Ok(SwitchArm {
                    labels,
                    is_default: false,
                    body,
                    fallthrough,
                })
            }
            Some("default") => {
                if *default_seen {
                    return Err(Error::Parse {
                        line: tok.line,
                        column: tok.column,
                        message: "duplicate 'default'".to_owned(),
                    });
                }
                *default_seen = true;
                let default_tok = self.advance().expect("checked default keyword");
                self.parse_default_colon(default_tok)?;
                let mut body = self.parse_switch_arm_body(brace_line, brace_col)?;
                let fallthrough =
                    take_fallthrough(&mut body, default_tok.line, default_tok.column)?;
                Ok(SwitchArm {
                    labels: Vec::new(),
                    is_default: true,
                    body,
                    fallthrough,
                })
            }
            _ => Err(Error::Parse {
                line: tok.line,
                column: tok.column,
                message: format!(
                    "expected 'case', 'default', or '}}', found {}",
                    describe_token(&tok.kind)
                ),
            }),
        }
    }

    fn parse_default_colon(&mut self, default_tok: &Token) -> Result<(), Error> {
        let glued_colon = matches!(
            &default_tok.kind,
            TokenKind::Word(word) if word_has_trailing_colon(word)
        );
        if glued_colon {
            return Ok(());
        }
        let Some(colon) = self.peek() else {
            return Err(Error::Parse {
                line: default_tok.line,
                column: default_tok.column,
                message: "expected ':' after 'default'".to_owned(),
            });
        };
        if !matches!(&colon.kind, TokenKind::Word(word) if word_is_punct(word, ":")) {
            return Err(Error::Parse {
                line: colon.line,
                column: colon.column,
                message: "expected ':' after 'default'".to_owned(),
            });
        }
        self.advance();
        Ok(())
    }

    fn parse_case_labels(&mut self, case_tok: &Token) -> Result<Vec<Word>, Error> {
        let mut labels = Vec::new();
        loop {
            let Some(tok) = self.peek() else {
                return Err(Error::Parse {
                    line: case_tok.line,
                    column: case_tok.column,
                    message: "expected ':' after 'case'".to_owned(),
                });
            };
            let TokenKind::Word(word) = &tok.kind else {
                return Err(Error::Parse {
                    line: tok.line,
                    column: tok.column,
                    message: format!(
                        "expected a case label or ':', found {}",
                        describe_token(&tok.kind)
                    ),
                });
            };
            let mut parts = word.parts.clone();
            self.advance();

            let colon = word_has_trailing_colon(word);
            if colon {
                parts.pop();
            }
            if parts.len() == 1 && matches!(&parts[0], WordPart::Literal(text) if text == ",") {
                if colon {
                    break;
                }
                continue;
            }
            if parts.is_empty() {
                // The label list ended with a standalone ':'.
                break;
            }
            if matches!(parts.last(), Some(WordPart::Literal(text)) if text == ",") {
                parts.pop();
            }
            if parts.is_empty() {
                continue;
            }
            labels.push(Word { parts });
            if colon {
                break;
            }
        }

        if labels.is_empty() {
            return Err(Error::Parse {
                line: case_tok.line,
                column: case_tok.column,
                message: "'case' needs at least one label".to_owned(),
            });
        }
        Ok(labels)
    }

    fn parse_switch_arm_body(
        &mut self,
        brace_line: usize,
        brace_col: usize,
    ) -> Result<Script, Error> {
        let mut statements = Vec::new();
        loop {
            self.skip_separators();
            let Some(tok) = self.peek() else {
                return Err(Error::Parse {
                    line: brace_line,
                    column: brace_col,
                    message: "unclosed switch '{'".to_owned(),
                });
            };
            if tok.kind == TokenKind::RBrace {
                break;
            }
            if matches!(token_keyword_trimmed(tok), Some("case" | "default")) {
                break;
            }
            statements.push(self.parse_list()?);
        }
        Ok(Script { statements })
    }

    fn parse_brace_block(&mut self, kw_line: usize, kw_col: usize) -> Result<Script, Error> {
        self.skip_newlines();
        let Some(open) = self.peek() else {
            return Err(Error::Parse {
                line: kw_line,
                column: kw_col,
                message: "expected '{' after condition or 'else'".to_owned(),
            });
        };
        if open.kind != TokenKind::LBrace {
            return Err(Error::Parse {
                line: open.line,
                column: open.column,
                message: format!("expected '{{', found {}", describe_token(&open.kind)),
            });
        }
        let open_line = open.line;
        let open_col = open.column;
        self.advance();

        let body = self.parse_script(StopAt::RBrace)?;
        let Some(close) = self.peek() else {
            return Err(Error::Parse {
                line: open_line,
                column: open_col,
                message: "unclosed '{'".to_owned(),
            });
        };
        if close.kind != TokenKind::RBrace {
            return Err(Error::Parse {
                line: close.line,
                column: close.column,
                message: format!("expected '}}', found {}", describe_token(&close.kind)),
            });
        }
        self.advance();
        Ok(body)
    }

    fn parse_condition(&mut self) -> Result<Condition, Error> {
        let Some(tok) = self.peek() else {
            return Err(self.eof_error("expected condition after 'if'"));
        };
        if matches!(
            tok.kind,
            TokenKind::LBrace | TokenKind::Newline | TokenKind::Semi
        ) {
            return Err(Error::Parse {
                line: tok.line,
                column: tok.column,
                message: "expected condition before '{'".to_owned(),
            });
        }
        self.parse_cond_or()
    }

    fn parse_cond_or(&mut self) -> Result<Condition, Error> {
        let mut expr = self.parse_cond_and()?;
        let mut added_depth = 0_usize;
        while let Some(tok) = self.peek()
            && tok.kind == TokenKind::Or
        {
            if let Err(err) = self.enter_nesting(tok.line, tok.column) {
                self.depth = self.depth.saturating_sub(added_depth);
                return Err(err);
            }
            added_depth += 1;
            self.advance();
            self.skip_newlines();
            match self.parse_cond_and() {
                Ok(rhs) => expr = Condition::Or(Box::new(expr), Box::new(rhs)),
                Err(err) => {
                    self.depth = self.depth.saturating_sub(added_depth);
                    return Err(err);
                }
            }
        }
        self.depth = self.depth.saturating_sub(added_depth);
        Ok(expr)
    }

    fn parse_cond_and(&mut self) -> Result<Condition, Error> {
        let mut expr = self.parse_cond_unary()?;
        let mut added_depth = 0_usize;
        while let Some(tok) = self.peek()
            && tok.kind == TokenKind::And
        {
            if let Err(err) = self.enter_nesting(tok.line, tok.column) {
                self.depth = self.depth.saturating_sub(added_depth);
                return Err(err);
            }
            added_depth += 1;
            self.advance();
            self.skip_newlines();
            match self.parse_cond_unary() {
                Ok(rhs) => expr = Condition::And(Box::new(expr), Box::new(rhs)),
                Err(err) => {
                    self.depth = self.depth.saturating_sub(added_depth);
                    return Err(err);
                }
            }
        }
        self.depth = self.depth.saturating_sub(added_depth);
        Ok(expr)
    }

    fn parse_cond_unary(&mut self) -> Result<Condition, Error> {
        if let Some(tok) = self.peek()
            && let TokenKind::Word(word) = &tok.kind
            && word_as_keyword(word) == Some("!")
        {
            self.enter_nesting(tok.line, tok.column)?;
            self.advance();
            let inner = self.parse_cond_unary();
            self.leave_nesting();
            return Ok(Condition::Not(Box::new(inner?)));
        }
        self.parse_cond_primary()
    }

    fn parse_cond_primary(&mut self) -> Result<Condition, Error> {
        let saved_pos = self.pos;
        let saved_depth = self.depth;

        if let Some(tok) = self.peek()
            && tok.kind == TokenKind::LParen
        {
            let open_line = tok.line;
            let open_col = tok.column;
            self.enter_nesting(open_line, open_col)?;
            self.advance();
            if let Ok(inner) = self.parse_cond_or()
                && let Some(close) = self.peek()
                && close.kind == TokenKind::RParen
            {
                self.advance();
                if !matches!(
                    self.peek().map(|t| &t.kind),
                    Some(
                        TokenKind::Pipe
                            | TokenKind::Gt
                            | TokenKind::GtGt
                            | TokenKind::ErrGt
                            | TokenKind::ErrGtGt
                            | TokenKind::Lt
                    )
                ) {
                    self.leave_nesting();
                    return Ok(inner);
                }
            }
            self.pos = saved_pos;
            self.depth = saved_depth;
        }

        if let Some(cond) = self.try_parse_unary_test() {
            return Ok(cond);
        }

        if let Some(cond) = self.try_parse_comparison() {
            return Ok(cond);
        }

        if let Some(tok) = self.peek()
            && let TokenKind::Word(word) = &tok.kind
            && self.is_cond_terminator(1)
        {
            match word_as_keyword(word) {
                Some("true") => {
                    self.advance();
                    return Ok(Condition::Bool(true));
                }
                Some("false") => {
                    self.advance();
                    return Ok(Condition::Bool(false));
                }
                _ => {}
            }
        }

        let pipeline = self.parse_pipeline()?;
        Ok(Condition::Command(pipeline))
    }

    fn try_parse_unary_test(&mut self) -> Option<Condition> {
        let first = self.peek()?;
        let TokenKind::Word(op_word) = &first.kind else {
            return None;
        };
        let op = match word_as_keyword(op_word)? {
            "-e" => TestOp::Exists,
            "-f" => TestOp::File,
            "-d" => TestOp::Dir,
            "-z" => TestOp::Empty,
            "-n" => TestOp::NonEmpty,
            _ => return None,
        };
        let second = self.peek_at(1)?;
        let TokenKind::Word(operand) = &second.kind else {
            return None;
        };
        if !self.is_cond_terminator(2) {
            return None;
        }
        let operand = operand.clone();
        self.advance();
        self.advance();
        Some(Condition::Test { op, operand })
    }

    fn try_parse_comparison(&mut self) -> Option<Condition> {
        let TokenKind::Word(left) = &self.peek()?.kind else {
            return None;
        };
        let op = token_compare_op(&self.peek_at(1)?.kind)?;
        let TokenKind::Word(right) = &self.peek_at(2)?.kind else {
            return None;
        };
        if !self.is_cond_terminator(3) {
            return None;
        }
        let left = left.clone();
        let right = right.clone();
        self.advance();
        self.advance();
        self.advance();
        Some(Condition::Compare { left, op, right })
    }

    fn is_cond_terminator(&self, offset: usize) -> bool {
        matches!(
            self.peek_at(offset).map(|tok| &tok.kind),
            None | Some(
                TokenKind::LBrace
                    | TokenKind::And
                    | TokenKind::Or
                    | TokenKind::RParen
                    | TokenKind::Newline
            )
        )
    }

    fn parse_trailing_redirects(&mut self) -> Result<Vec<Redirect>, Error> {
        let mut redirects = Vec::new();
        while self.is_redirect_start() {
            redirects.push(self.parse_redirect()?);
        }
        Ok(redirects)
    }

    fn is_redirect_start(&self) -> bool {
        matches!(
            self.peek().map(|tok| &tok.kind),
            Some(
                TokenKind::Gt
                    | TokenKind::GtGt
                    | TokenKind::ErrGt
                    | TokenKind::ErrGtGt
                    | TokenKind::Lt
            )
        )
    }

    fn parse_redirect(&mut self) -> Result<Redirect, Error> {
        let op = self.advance().expect("checked redirect start");
        match op.kind {
            TokenKind::Gt => Ok(Redirect::StdoutCreate(self.expect_word(">")?)),
            TokenKind::GtGt => Ok(Redirect::StdoutAppend(self.expect_word(">>")?)),
            TokenKind::ErrGt => Ok(Redirect::StderrCreate(self.expect_word("2>")?)),
            TokenKind::ErrGtGt => Ok(Redirect::StderrAppend(self.expect_word("2>>")?)),
            TokenKind::Lt => {
                if let Some(tok) = self.peek()
                    && tok.kind == TokenKind::LParen
                {
                    let open_line = tok.line;
                    let open_col = tok.column;
                    self.enter_nesting(open_line, open_col)?;
                    self.advance();
                    let script = self.parse_script(StopAt::RParen);
                    self.leave_nesting();
                    let script = script?;
                    let Some(close) = self.peek() else {
                        return Err(Error::Parse {
                            line: open_line,
                            column: open_col,
                            message: "unclosed '< (' process substitution".to_owned(),
                        });
                    };
                    if close.kind != TokenKind::RParen {
                        return Err(Error::Parse {
                            line: close.line,
                            column: close.column,
                            message: format!(
                                "expected ')' after '< (', found {}",
                                describe_token(&close.kind)
                            ),
                        });
                    }
                    self.advance();
                    if script.statements.is_empty() {
                        return Err(Error::Parse {
                            line: open_line,
                            column: open_col,
                            message: "empty '< ()' process substitution".to_owned(),
                        });
                    }
                    Ok(Redirect::StdinCommand(Box::new(script)))
                } else {
                    Ok(Redirect::StdinFile(self.expect_word("<")?))
                }
            }
            _ => unreachable!("non-redirect token"),
        }
    }

    fn expect_word(&mut self, operator: &str) -> Result<Word, Error> {
        let Some(tok) = self.peek() else {
            return Err(self.eof_error(&format!("expected path after '{operator}'")));
        };
        if let TokenKind::Word(word) = &tok.kind {
            let word = word.clone();
            self.advance();
            Ok(word)
        } else {
            Err(Error::Parse {
                line: tok.line,
                column: tok.column,
                message: format!(
                    "expected path after '{operator}', found {}",
                    describe_token(&tok.kind)
                ),
            })
        }
    }

    fn eof_error(&self, message: &str) -> Error {
        if let Some(last) = self.tokens.last() {
            Error::Parse {
                line: last.line,
                column: last.column,
                message: message.to_owned(),
            }
        } else {
            Error::Parse {
                line: 1,
                column: 1,
                message: message.to_owned(),
            }
        }
    }
}

fn word_as_keyword(word: &Word) -> Option<&str> {
    match word.parts.as_slice() {
        [WordPart::Expandable(text)] => Some(text.as_str()),
        _ => None,
    }
}

fn token_is_keyword(token: &Token, keyword: &str) -> bool {
    matches!(&token.kind, TokenKind::Word(word) if word_as_keyword(word) == Some(keyword))
}

/// Returns the keyword text of a word token, ignoring a trailing glued `:` or `,` part.
fn token_keyword_trimmed(token: &Token) -> Option<&str> {
    let TokenKind::Word(word) = &token.kind else {
        return None;
    };
    match word.parts.as_slice() {
        [WordPart::Expandable(text)] => Some(text.as_str()),
        [WordPart::Expandable(text), WordPart::Literal(punct)] if punct == ":" || punct == "," => {
            Some(text.as_str())
        }
        _ => None,
    }
}

fn word_has_trailing_colon(word: &Word) -> bool {
    matches!(word.parts.last(), Some(WordPart::Literal(text)) if text == ":")
}

fn word_is_punct(word: &Word, punct: &str) -> bool {
    matches!(word.parts.as_slice(), [WordPart::Literal(text)] if text == punct)
}

fn is_fallthrough_statement(list: &List) -> bool {
    list.rest.is_empty()
        && list.first.stages.len() == 1
        && matches!(&list.first.stages[0], Node::Command(expr)
            if expr.redirects.is_empty()
                && expr.words.len() == 1
                && is_fallthrough_word(&expr.words[0]))
}

fn is_fallthrough_word(word: &Word) -> bool {
    match word.parts.as_slice() {
        [WordPart::Expandable(text)] => text == "fallthrough",
        [WordPart::Expandable(text), WordPart::Literal(punct)] => {
            text == "fallthrough" && punct == ":"
        }
        _ => false,
    }
}

/// Removes a trailing `fallthrough` statement from an arm body and reports whether it was there.
fn take_fallthrough(body: &mut Script, line: usize, column: usize) -> Result<bool, Error> {
    let positions: Vec<usize> = body
        .statements
        .iter()
        .enumerate()
        .filter(|(_, statement)| is_fallthrough_statement(statement))
        .map(|(index, _)| index)
        .collect();

    match positions.as_slice() {
        [] => Ok(false),
        [only] if *only + 1 == body.statements.len() => {
            body.statements.pop();
            Ok(true)
        }
        _ => Err(Error::Parse {
            line,
            column,
            message: "'fallthrough' must be the last statement of the case".to_owned(),
        }),
    }
}

fn token_compare_op(kind: &TokenKind) -> Option<CompareOp> {
    match kind {
        TokenKind::Word(word) => match word_as_keyword(word)? {
            "==" => Some(CompareOp::Eq),
            "!=" => Some(CompareOp::Ne),
            _ => None,
        },
        TokenKind::Lt => Some(CompareOp::Lt),
        TokenKind::Le => Some(CompareOp::Le),
        TokenKind::Gt => Some(CompareOp::Gt),
        TokenKind::Ge => Some(CompareOp::Ge),
        _ => None,
    }
}

fn describe_token(kind: &TokenKind) -> &'static str {
    match kind {
        TokenKind::Word(_) => "word",
        TokenKind::Pipe => "'|'",
        TokenKind::And => "'&&'",
        TokenKind::Or => "'||'",
        TokenKind::Gt => "'>'",
        TokenKind::GtGt => "'>>'",
        TokenKind::Ge => "'>='",
        TokenKind::ErrGt => "'2>'",
        TokenKind::ErrGtGt => "'2>>'",
        TokenKind::Lt => "'<'",
        TokenKind::Le => "'<='",
        TokenKind::LParen => "'('",
        TokenKind::RParen => "')'",
        TokenKind::LBrace => "'{'",
        TokenKind::RBrace => "'}'",
        TokenKind::Semi => "';'",
        TokenKind::Newline => "newline",
    }
}
