//! Checked arithmetic expansion. Parsing and evaluation use explicit stacks so long
//! operator chains do not consume the process stack.

use std::fmt;

/// Source position, in one-based lines and character columns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Span {
    /// One-based line.
    pub line: usize,
    /// One-based character column.
    pub column: usize,
}

/// The category and location of an arithmetic failure. No source text is retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ArithmeticError {
    /// Reason evaluation or parsing failed.
    pub kind: ArithmeticErrorKind,
    /// Location of the failing reference, token, or operation.
    pub span: Span,
}

/// Category of an arithmetic parsing or evaluation failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ArithmeticErrorKind {
    /// Malformed arithmetic expression.
    Syntax,
    /// Too many nested parentheses.
    NestingLimit,
    /// The result is outside the `i64` range.
    Overflow,
    /// The right operand of division or remainder is zero.
    DivisionByZero,
    /// A referenced variable is missing or is not an `i64`.
    InvalidVariable,
}

/// A parsed, checked integer expression.
#[derive(Clone, Eq, PartialEq)]
pub struct Arithmetic {
    code: Vec<Instruction>,
    nesting_depth: usize,
}

// Variable names and expression contents must not appear in Debug output.
impl fmt::Debug for Arithmetic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Arithmetic([REDACTED])")
    }
}

#[derive(Clone, Eq, PartialEq)]
enum Instruction {
    Number(u64, Span),
    Variable(String, Span),
    Op(Op, Span),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pos,
    Neg,
    Open,
}
impl Op {
    fn precedence(self) -> u8 {
        match self {
            Self::Open => 0,
            Self::Add | Self::Sub => 1,
            Self::Mul | Self::Div | Self::Rem => 2,
            Self::Pos | Self::Neg => 3,
        }
    }
    fn unary(self) -> bool {
        matches!(self, Self::Pos | Self::Neg)
    }
}

impl Arithmetic {
    /// Parse the text inside `$((` and `))`. `base` is the position of its first
    /// character; `remaining_depth` is the number of additional parentheses allowed.
    pub(crate) fn parse(
        text: &str,
        base: Span,
        remaining_depth: usize,
    ) -> Result<Self, ArithmeticError> {
        let mut code = Vec::new();
        let mut ops: Vec<(Op, Span)> = Vec::new();
        let mut chars = text.char_indices().peekable();
        let mut pos = base;
        let mut want_operand = true;
        let mut depth = 0usize;
        let mut nesting_depth = 0usize;
        while let Some((start, ch)) = chars.next() {
            let at = pos;
            advance(&mut pos, ch);
            if ch.is_whitespace() {
                continue;
            }
            if want_operand && ch.is_ascii_digit() {
                let mut end = start + 1;
                while let Some(&(i, c)) = chars.peek() {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    chars.next();
                    advance(&mut pos, c);
                    end = i + 1;
                }
                let value = text[start..end]
                    .parse::<u64>()
                    .map_err(|_| err(ArithmeticErrorKind::Overflow, at))?;
                if value > (i64::MAX as u64) + 1 {
                    return Err(err(ArithmeticErrorKind::Overflow, at));
                }
                code.push(Instruction::Number(value, at));
                want_operand = false;
            } else if want_operand && ch == '$' {
                let name_start = start + 1;
                let end = variable_end(&mut chars, &mut pos, at)?;
                code.push(Instruction::Variable(text[name_start..end].to_owned(), at));
                want_operand = false;
            } else if want_operand && ch == '(' {
                if depth >= remaining_depth {
                    return Err(err(ArithmeticErrorKind::NestingLimit, at));
                }
                depth += 1;
                nesting_depth = nesting_depth.max(depth);
                ops.push((Op::Open, at));
            } else if !want_operand && ch == ')' {
                if depth == 0 {
                    return Err(err(ArithmeticErrorKind::Syntax, at));
                }
                while ops.last().is_some_and(|(op, _)| *op != Op::Open) {
                    let (op, span) = ops.pop().unwrap();
                    code.push(Instruction::Op(op, span));
                }
                ops.pop();
                depth -= 1;
            } else {
                let op = match (want_operand, ch) {
                    (true, '+') => Op::Pos,
                    (true, '-') => Op::Neg,
                    (false, '+') => Op::Add,
                    (false, '-') => Op::Sub,
                    (false, '*') => Op::Mul,
                    (false, '/') => Op::Div,
                    (false, '%') => Op::Rem,
                    _ => return Err(err(ArithmeticErrorKind::Syntax, at)),
                };
                while ops.last().is_some_and(|(top, _)| {
                    *top != Op::Open
                        && (top.precedence() > op.precedence()
                            || (!op.unary() && top.precedence() == op.precedence()))
                }) {
                    let (top, span) = ops.pop().unwrap();
                    code.push(Instruction::Op(top, span));
                }
                ops.push((op, at));
                want_operand = true;
            }
        }
        if want_operand {
            return Err(err(ArithmeticErrorKind::Syntax, pos));
        }
        while let Some((op, span)) = ops.pop() {
            if op == Op::Open {
                return Err(err(ArithmeticErrorKind::Syntax, span));
            }
            code.push(Instruction::Op(op, span));
        }
        Ok(Self {
            code,
            nesting_depth,
        })
    }

    pub(crate) const fn nesting_depth(&self) -> usize {
        self.nesting_depth
    }

    pub(crate) fn instruction_count(&self) -> usize {
        self.code.len()
    }

    /// Evaluate using numeric variable values. Missing or non-numeric values are errors.
    /// Names exclude `$`; decimal names are positional parameters and `#` is the count.
    pub(crate) fn evaluate<'a>(
        &self,
        mut lookup: impl FnMut(&str) -> Option<&'a str>,
    ) -> Result<i64, ArithmeticError> {
        // The sole value outside i64 is the literal magnitude of i64::MIN, which
        // can only become valid by applying unary minus directly to it.
        let mut stack: Vec<(i128, Span)> = Vec::new();
        for item in &self.code {
            match item {
                Instruction::Number(n, span) => stack.push((i128::from(*n), *span)),
                Instruction::Variable(name, span) => {
                    let n = lookup(name)
                        .and_then(|s| s.parse::<i64>().ok())
                        .ok_or_else(|| err(ArithmeticErrorKind::InvalidVariable, *span))?;
                    stack.push((i128::from(n), *span));
                }
                Instruction::Op(op, span) => {
                    let (rhs, rhs_span) = stack.pop().expect("validated arithmetic");
                    let result = if *op == Op::Neg {
                        if rhs > i128::from(i64::MAX) + 1 {
                            return Err(err(ArithmeticErrorKind::Overflow, rhs_span));
                        }
                        -rhs
                    } else if *op == Op::Pos {
                        i128::from(
                            i64::try_from(rhs)
                                .map_err(|_| err(ArithmeticErrorKind::Overflow, rhs_span))?,
                        )
                    } else {
                        let rhs = i64::try_from(rhs)
                            .map_err(|_| err(ArithmeticErrorKind::Overflow, rhs_span))?;
                        let (lhs, lhs_span) = stack.pop().expect("validated arithmetic");
                        let lhs = i64::try_from(lhs)
                            .map_err(|_| err(ArithmeticErrorKind::Overflow, lhs_span))?;
                        if matches!(op, Op::Div | Op::Rem) && rhs == 0 {
                            return Err(err(ArithmeticErrorKind::DivisionByZero, *span));
                        }
                        let value = match op {
                            Op::Add => lhs.checked_add(rhs),
                            Op::Sub => lhs.checked_sub(rhs),
                            Op::Mul => lhs.checked_mul(rhs),
                            Op::Div => lhs.checked_div(rhs),
                            Op::Rem => lhs.checked_rem(rhs),
                            _ => unreachable!(),
                        }
                        .ok_or_else(|| err(ArithmeticErrorKind::Overflow, *span))?;
                        i128::from(value)
                    };
                    if result < i128::from(i64::MIN) || result > i128::from(i64::MAX) {
                        return Err(err(ArithmeticErrorKind::Overflow, *span));
                    }
                    stack.push((result, *span));
                }
            }
        }
        let (value, span) = stack.pop().expect("validated arithmetic");
        i64::try_from(value).map_err(|_| err(ArithmeticErrorKind::Overflow, span))
    }
}

fn variable_end(
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    pos: &mut Span,
    at: Span,
) -> Result<usize, ArithmeticError> {
    let Some(&(start, first)) = chars.peek() else {
        return Err(err(ArithmeticErrorKind::Syntax, at));
    };
    if first == '#' {
        chars.next();
        advance(pos, first);
        return Ok(start + first.len_utf8());
    }
    let digits = first.is_ascii_digit();
    if !digits && !first.is_ascii_alphabetic() && first != '_' {
        return Err(err(ArithmeticErrorKind::Syntax, at));
    }
    let mut end = start;
    while let Some(&(i, c)) = chars.peek() {
        if !(if digits {
            c.is_ascii_digit()
        } else {
            c.is_ascii_alphanumeric() || c == '_'
        }) {
            break;
        }
        chars.next();
        advance(pos, c);
        end = i + c.len_utf8();
    }
    Ok(end)
}

fn err(kind: ArithmeticErrorKind, span: Span) -> ArithmeticError {
    ArithmeticError { kind, span }
}
fn advance(span: &mut Span, ch: char) {
    if ch == '\n' {
        span.line += 1;
        span.column = 1;
    } else {
        span.column += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Result<Arithmetic, ArithmeticError> {
        Arithmetic::parse(s, Span { line: 2, column: 3 }, 64)
    }
    fn eval(s: &str) -> Result<i64, ArithmeticError> {
        parse(s)?.evaluate(|name| match name {
            "x" => Some("12"),
            "#" => Some("2"),
            _ => None,
        })
    }
    #[test]
    fn precedence_and_variables() {
        assert_eq!(eval("$x + 2 * ($# - 5)"), Ok(6));
    }
    #[test]
    fn variable_names_and_positions() {
        let expression = parse("$12 + $_name2 + $#").unwrap();
        assert_eq!(
            expression.evaluate(|name| match name {
                "12" => Some("10"),
                "_name2" => Some("3"),
                "#" => Some("2"),
                _ => None,
            }),
            Ok(15)
        );
        assert_eq!(parse("$12x").unwrap_err().kind, ArithmeticErrorKind::Syntax);
        assert_eq!(parse("$").unwrap_err().kind, ArithmeticErrorKind::Syntax);
        assert_eq!(parse("$!").unwrap_err().kind, ArithmeticErrorKind::Syntax);
    }
    #[test]
    fn limits() {
        assert_eq!(eval("-9223372036854775808"), Ok(i64::MIN));
        assert_eq!(
            eval("--9223372036854775808").unwrap_err().kind,
            ArithmeticErrorKind::Overflow
        );
        assert_eq!(
            eval("-9223372036854775808 / -1").unwrap_err().kind,
            ArithmeticErrorKind::Overflow
        );
        assert_eq!(
            eval("1 / 0").unwrap_err().kind,
            ArithmeticErrorKind::DivisionByZero
        );
        assert_eq!(
            eval("$missing").unwrap_err().kind,
            ArithmeticErrorKind::InvalidVariable
        );
    }
    #[test]
    fn syntax_and_depth() {
        assert_eq!(parse("1 +").unwrap_err().kind, ArithmeticErrorKind::Syntax);
        assert_eq!(
            Arithmetic::parse("((1))", Span { line: 1, column: 1 }, 1)
                .unwrap_err()
                .kind,
            ArithmeticErrorKind::NestingLimit
        );
        assert_eq!(
            parse("1 +\n /").unwrap_err().span,
            Span { line: 3, column: 2 }
        );
    }
    #[test]
    fn long_chains_are_iterative() {
        assert_eq!(eval(&format!("{}1", "1+".repeat(10000))), Ok(10001));
    }
    #[test]
    fn debug_is_redacted() {
        assert!(!format!("{:?}", parse("$SECRET + 42").unwrap()).contains("SECRET"));
    }
}
