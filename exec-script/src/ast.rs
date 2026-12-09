//! Abstract syntax tree for portable `.vrun` scripts.

use crate::error::Error;
use crate::lexer;
use crate::parser;

pub(crate) const MAX_NESTING_DEPTH: usize = 64;

/// A parsed portable script consisting of sequential command lists.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Script {
    /// Top-level `&&` / `||` command lists executed in order.
    pub statements: Vec<List>,
}

impl Script {
    /// Parses a portable script from source text.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Parse`] when the script contains a syntax error such as an unterminated
    /// quote, an unclosed parenthesis or brace, a missing redirection target, or excessive
    /// nesting depth.
    pub fn parse(source: &str) -> Result<Self, Error> {
        Self::parse_with_depth(source, 0)
    }

    pub(crate) fn parse_with_depth(source: &str, depth: usize) -> Result<Self, Error> {
        let tokens = lexer::tokenize_with_depth(source, depth)?;
        parser::parse_tokens_with_depth(&tokens, depth)
    }
}

/// A chain of pipelines combined with `&&` or `||`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct List {
    /// The initial pipeline in the list.
    pub first: Pipeline,
    /// Subsequent `(operator, pipeline)` pairs evaluated left-to-right with short-circuiting.
    pub rest: Vec<(ListOp, Pipeline)>,
}

/// Short-circuiting boolean operator between pipelines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListOp {
    /// `&&`: run the next pipeline only when the previous exit code is `0`.
    And,
    /// `||`: run the next pipeline only when the previous exit code is non-zero.
    Or,
}

/// One or more commands, conditionals, or groups wired together with `|`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pipeline {
    /// Stages executed in sequence with each stage's stdout connected to the next stage's stdin.
    pub stages: Vec<Node>,
}

/// A single pipeline stage: a command, an `if` conditional, or a parenthesized group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Node {
    /// A command invocation with optional redirections.
    Command(CommandExpr),
    /// A parenthesized subshell script `( ... )` with optional redirections.
    Group {
        /// The inner script run inside the subshell group.
        script: Script,
        /// Redirections attached after the closing `)`.
        redirects: Vec<Redirect>,
    },
    /// An `if` / `elseif` / `else` conditional block using `{ ... }`.
    If(IfExpr),
    /// A `try { ... } catch ... { ... }` block that handles a bad exit code.
    Try(TryExpr),
    /// A `switch` statement with `case` / `default` arms.
    Switch(SwitchExpr),
    /// `break`: leaves the innermost `switch`.
    Break,
}

/// A conditional `if` / `elseif` / `else` statement with `{ ... }` blocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IfExpr {
    /// Ordered `if` and `elseif` / `elif` / `else if` branches.
    pub branches: Vec<IfBranch>,
    /// Optional trailing `else { ... }` block.
    pub else_branch: Option<Script>,
    /// Redirections attached after the final `}`.
    pub redirects: Vec<Redirect>,
}

/// One condition-and-body branch in an [`IfExpr`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IfBranch {
    /// Condition tested before running `body`.
    pub condition: Condition,
    /// Statements run when `condition` evaluates to true.
    pub body: Script,
}

/// A `try { ... } catch ... { ... }` block that handles a bad exit code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TryExpr {
    /// Statements run until the first one finishes with a non-zero status.
    pub body: Script,
    /// Catch arms, tried in order. The first match handles the failure.
    pub catches: Vec<CatchArm>,
    /// Redirections attached after the final `}`.
    pub redirects: Vec<Redirect>,
}

/// One `catch [CODE ...] { ... }` arm in a [`TryExpr`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatchArm {
    /// Exit codes this arm matches. Empty for a bare `catch`, which matches any non-zero status.
    pub codes: Vec<i32>,
    /// Statements run when this arm matches.
    pub body: Script,
}

/// A `switch ( WORD ) { case ... }` statement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwitchExpr {
    /// Subject word, expanded once before matching.
    pub subject: Word,
    /// Arms in source order; a `default` arm, when present, is last.
    pub arms: Vec<SwitchArm>,
    /// Redirections attached after the closing `}`.
    pub redirects: Vec<Redirect>,
}

/// One `case` or `default` arm in a [`SwitchExpr`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwitchArm {
    /// Labels compared against the subject. Empty for `default`.
    pub labels: Vec<Word>,
    /// Whether this arm is `default`.
    pub is_default: bool,
    /// Statements run when this arm matches or is fallen into.
    pub body: Script,
    /// Whether the body ended with `fallthrough`, continuing into the next arm.
    pub fallthrough: bool,
}

/// A condition evaluated by an `if` or `elseif` branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Condition {
    /// A literal boolean (`true` or `false`).
    Bool(bool),
    /// A comparison between two expanded words (`==`, `!=`, `<`, `<=`, `>`, `>=`).
    Compare {
        /// Left-hand operand.
        left: Word,
        /// Comparison operator.
        op: CompareOp,
        /// Right-hand operand.
        right: Word,
    },
    /// A portable unary file or string test (`-e`, `-f`, `-d`, `-z`, `-n`).
    Test {
        /// Unary test operator.
        op: TestOp,
        /// Operand path or string.
        operand: Word,
    },
    /// Logical negation (`! cond`).
    Not(Box<Condition>),
    /// Short-circuit logical AND (`left && right`).
    And(Box<Condition>, Box<Condition>),
    /// Short-circuit logical OR (`left || right`).
    Or(Box<Condition>, Box<Condition>),
    /// A command or pipeline whose exit code (`0` = true) determines the branch.
    Command(Pipeline),
}

/// Comparison operators supported in [`Condition::Compare`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompareOp {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Portable unary tests supported in [`Condition::Test`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TestOp {
    /// `-e path`: true if the path exists.
    Exists,
    /// `-f path`: true if the path exists and is a regular file.
    File,
    /// `-d path`: true if the path exists and is a directory.
    Dir,
    /// `-z text`: true if the expanded string is empty.
    Empty,
    /// `-n text`: true if the expanded string is non-empty.
    NonEmpty,
}

/// A command name, its arguments, and its I/O redirections.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandExpr {
    /// Command name followed by arguments.
    pub words: Vec<Word>,
    /// File or process-substitution redirections attached to this command.
    pub redirects: Vec<Redirect>,
}

/// An I/O redirection attached to a command, conditional, or group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Redirect {
    /// `> path`: create or truncate standard output to a file.
    StdoutCreate(Word),
    /// `>> path`: append standard output to a file.
    StdoutAppend(Word),
    /// `2> path`: create or truncate standard error to a file.
    StderrCreate(Word),
    /// `2>> path`: append standard error to a file.
    StderrAppend(Word),
    /// `< path`: read standard input from a file.
    StdinFile(Word),
    /// `< (command)`: execute `command` and feed its standard output into standard input.
    StdinCommand(Box<Script>),
}

/// A single shell word composed of literal and expandable segments.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Word {
    /// Ordered parts concatenated after expansion.
    pub parts: Vec<WordPart>,
}

/// One segment of a [`Word`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WordPart {
    /// Verbatim text (from single quotes or backslash escapes) that must not be expanded.
    Literal(String),
    /// Text (unquoted or double-quoted) subject to `$VAR` / `${VAR}` expansion at runtime.
    Expandable(String),
    /// A `$( ... )` command substitution executed in a subshell with trailing newlines stripped.
    CommandSubst(Script),
}
