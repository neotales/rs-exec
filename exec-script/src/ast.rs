//! Abstract syntax tree for portable `.vrun` scripts.

use crate::error::Error;
use crate::lexer;
use crate::parser;

pub(crate) const MAX_NESTING_DEPTH: usize = 64;

/// A validated, independently executable portable script.
///
/// Construct scripts with [`Self::parse`]. Traversal borrows the validated tree, never
/// mutable statements:
///
/// ```compile_fail
/// use neotales_exec_script::Script;
///
/// let mut script = Script::parse("echo ok").unwrap();
/// script.statements().reverse();
/// ```
///
/// A nested block is not independently executable: its control transfers may depend on
/// its enclosing construct.
///
/// ```compile_fail
/// use neotales_exec_script::{Node, Runner, Script};
///
/// let script = Script::parse("for item in value { break }").unwrap();
/// let Node::For(expr) = &script.statements()[0].first.stages[0] else { unreachable!() };
/// Runner::new().output_parsed(&expr.body).unwrap();
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Script {
    statements: Block,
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
        Ok(Self {
            statements: Block::parse_at(source, 0, 1, 1)?,
        })
    }

    /// Borrows the top-level `&&` / `||` command lists in source order.
    #[must_use]
    pub fn statements(&self) -> &[List] {
        self.statements.statements()
    }

    pub(crate) fn block(&self) -> &Block {
        &self.statements
    }
}

/// A nested statement block. Unlike [`Script`], it may depend on enclosing control flow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Block {
    statements: Vec<List>,
}

impl Block {
    pub(crate) const fn new(statements: Vec<List>) -> Self {
        Self { statements }
    }

    pub(crate) fn parse_at(
        source: &str,
        depth: usize,
        line: usize,
        column: usize,
    ) -> Result<Self, Error> {
        let tokens = lexer::tokenize_at(source, depth, line, column)?;
        let block = parser::parse_tokens_with_depth(tokens, depth)?;
        validate(&block, depth)?;
        Ok(block)
    }

    /// Borrows the block's `&&` / `||` command lists in source order.
    #[must_use]
    pub fn statements(&self) -> &[List] {
        &self.statements
    }
}

// Validate the completed tree rather than relying on separate lexer and parser counters: a
// substitution lexed inside a syntactic block must consume the same nesting budget.
#[allow(clippy::too_many_lines)] // Keep all AST edges together so additions cannot hide from the audit.
fn validate(script: &Block, depth: usize) -> Result<(), Error> {
    enum Item<'a> {
        Block(&'a Block, usize),
        Pipeline(&'a Pipeline, usize),
        Node(&'a Node, usize),
        Condition(&'a Condition, usize),
        Word(&'a Word, usize, bool),
        Redirect(&'a Redirect, usize),
    }
    const MAX_AST_NODES: usize = 100_000;
    let mut stack = vec![Item::Block(script, depth)];
    let mut count = 0usize;
    while let Some(item) = stack.pop() {
        count += 1;
        let d = match &item {
            Item::Block(_, d)
            | Item::Pipeline(_, d)
            | Item::Node(_, d)
            | Item::Condition(_, d)
            | Item::Word(_, d, _)
            | Item::Redirect(_, d) => *d,
        };
        if d > MAX_NESTING_DEPTH || count > MAX_AST_NODES {
            return Err(Error::Parse {
                line: 1,
                column: 1,
                message: if d > MAX_NESTING_DEPTH {
                    format!("maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded")
                } else {
                    format!("maximum AST size ({MAX_AST_NODES}) exceeded")
                },
            });
        }
        match item {
            Item::Block(s, d) => {
                for list in s.statements() {
                    count = count.saturating_add(1);
                    stack.push(Item::Pipeline(&list.first, d));
                    for (_, pipeline) in &list.rest {
                        stack.push(Item::Pipeline(pipeline, d));
                    }
                }
            }
            Item::Pipeline(p, d) => {
                for node in &p.stages {
                    stack.push(Item::Node(node, d));
                }
            }
            Item::Node(n, d) => match n {
                Node::Command(c) => {
                    let program = c
                        .words
                        .iter()
                        .take_while(|word| word.is_assignment())
                        .count();
                    for (index, word) in c.words.iter().enumerate() {
                        stack.push(Item::Word(word, d, index > program));
                    }
                    for r in &c.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::Group { script, redirects } => {
                    stack.push(Item::Block(script, d + 1));
                    for r in redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::If(i) => {
                    for b in &i.branches {
                        stack.push(Item::Condition(&b.condition, d + 1));
                        stack.push(Item::Block(&b.body, d + 1));
                    }
                    if let Some(body) = &i.else_branch {
                        stack.push(Item::Block(body, d + 1));
                    }
                    for r in &i.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::Try(t) => {
                    stack.push(Item::Block(&t.body, d + 1));
                    for c in &t.catches {
                        stack.push(Item::Block(&c.body, d + 1));
                    }
                    for r in &t.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::Switch(s) => {
                    stack.push(Item::Word(&s.subject, d + 1, false));
                    for arm in &s.arms {
                        for w in &arm.labels {
                            stack.push(Item::Word(w, d + 1, false));
                        }
                        stack.push(Item::Block(&arm.body, d + 1));
                    }
                    for r in &s.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::For(f) => {
                    match &f.source {
                        ForSource::Words(words) => {
                            for w in words {
                                stack.push(Item::Word(w, d + 1, true));
                            }
                        }
                        ForSource::LinesCommand(s) => stack.push(Item::Block(s, d + 2)),
                        ForSource::LinesFile(w) | ForSource::Glob(w) => {
                            stack.push(Item::Word(w, d + 1, false));
                        }
                        ForSource::Range { .. } => {}
                    }
                    stack.push(Item::Block(&f.body, d + 1));
                    for r in &f.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::While(w) => {
                    stack.push(Item::Condition(&w.condition, d + 1));
                    stack.push(Item::Block(&w.body, d + 1));
                    for r in &w.redirects {
                        stack.push(Item::Redirect(r, d));
                    }
                }
                Node::Break | Node::Continue => {}
            },
            Item::Condition(c, d) => match c {
                Condition::Bool(_) => {}
                Condition::Compare { left, right, .. } => {
                    stack.push(Item::Word(left, d, false));
                    stack.push(Item::Word(right, d, false));
                }
                Condition::Test { operand, .. } => stack.push(Item::Word(operand, d, false)),
                Condition::Not(inner) => stack.push(Item::Condition(inner, d + 1)),
                Condition::And(left, right) | Condition::Or(left, right) => {
                    stack.push(Item::Condition(left, d + 1));
                    stack.push(Item::Condition(right, d + 1));
                }
                Condition::Command(p) => stack.push(Item::Pipeline(p, d)),
            },
            Item::Word(w, d, list) => {
                for part in &w.parts {
                    count = count.saturating_add(1);
                    match part {
                        WordPart::AllArgs if !list || w.parts.len() != 1 => {
                            return Err(Error::Parse {
                                line: 1,
                                column: 1,
                                message: "\"$@\" is only valid as a list element".to_owned(),
                            });
                        }
                        WordPart::CommandSubst(s) => stack.push(Item::Block(s, d + 1)),
                        WordPart::Arithmetic(a) => {
                            count = count.saturating_add(a.instruction_count());
                            if d.saturating_add(1).saturating_add(a.nesting_depth())
                                > MAX_NESTING_DEPTH
                            {
                                return Err(Error::Parse {
                                    line: 1,
                                    column: 1,
                                    message: format!(
                                        "maximum nesting depth ({MAX_NESTING_DEPTH}) exceeded"
                                    ),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            Item::Redirect(r, d) => match r {
                Redirect::StdoutCreate(w)
                | Redirect::StdoutAppend(w)
                | Redirect::StderrCreate(w)
                | Redirect::StderrAppend(w)
                | Redirect::StdinFile(w)
                | Redirect::BothCreate(w)
                | Redirect::BothAppend(w)
                | Redirect::HereString(w)
                | Redirect::HereDoc(w) => stack.push(Item::Word(w, d, false)),
                Redirect::StdinCommand(s) => stack.push(Item::Block(s, d + 1)),
                Redirect::StderrToStdout | Redirect::StdoutToStderr => {}
            },
        }
    }
    if count > MAX_AST_NODES {
        return Err(Error::Parse {
            line: 1,
            column: 1,
            message: format!("maximum AST size ({MAX_AST_NODES}) exceeded"),
        });
    }
    Ok(())
}

/// A chain of pipelines combined with `&&` or `||`.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct List {
    /// The initial pipeline in the list.
    pub first: Pipeline,
    /// Subsequent `(operator, pipeline)` pairs evaluated left-to-right with short-circuiting.
    pub rest: Vec<(ListOp, Pipeline)>,
}

/// Short-circuiting boolean operator between pipelines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ListOp {
    /// `&&`: run the next pipeline only when the previous exit code is `0`.
    And,
    /// `||`: run the next pipeline only when the previous exit code is non-zero.
    Or,
}

/// One or more commands, conditionals, or groups wired together with `|`.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Pipeline {
    /// Whether the pipeline's status is logically inverted.
    pub negated: bool,
    /// Stages executed in sequence with each stage's stdout connected to the next stage's stdin.
    pub stages: Vec<Node>,
}

/// A single pipeline stage: a command, an `if` conditional, or a parenthesized group.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Node {
    /// A command invocation with optional redirections.
    Command(CommandExpr),
    /// A parenthesized subshell script `( ... )` with optional redirections.
    Group {
        /// The inner script run inside the subshell group.
        script: Block,
        /// Redirections attached after the closing `)`.
        redirects: Vec<Redirect>,
    },
    /// An `if` / `elseif` / `else` conditional block using `{ ... }`.
    If(IfExpr),
    /// A `try { ... } catch ... { ... }` block that handles a bad exit code.
    Try(TryExpr),
    /// A `switch` statement with `case` / `default` arms.
    Switch(SwitchExpr),
    /// A loop over values.
    For(ForExpr),
    /// A conditional loop.
    While(WhileExpr),
    /// Leaves the innermost loop or switch.
    Break,
    /// Continues the innermost loop.
    Continue,
}

/// A loop over an explicitly specified source.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ForExpr {
    /// Loop variable.
    pub name: String,
    /// Values to iterate.
    pub source: ForSource,
    /// Loop body.
    pub body: Block,
    /// Redirections applied to the loop.
    pub redirects: Vec<Redirect>,
}

/// The source of values for a `for` loop.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ForSource {
    /// Explicit words.
    Words(Vec<Word>),
    /// Integer range.
    Range {
        /// First value.
        start: i64,
        /// Last value or exclusive bound.
        end: i64,
        /// Whether the end is included.
        inclusive: bool,
    },
    /// Lines from a command.
    LinesCommand(Block),
    /// Lines from a file.
    LinesFile(Word),
    /// Files matched by a pattern.
    Glob(Word),
}

/// A loop whose condition is evaluated before each iteration.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct WhileExpr {
    /// Loop condition.
    pub condition: Condition,
    /// Loop body.
    pub body: Block,
    /// Redirections applied to the loop.
    pub redirects: Vec<Redirect>,
}

/// A conditional `if` / `elseif` / `else` statement with `{ ... }` blocks.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct IfExpr {
    /// Ordered `if` and `elseif` / `elif` / `else if` branches.
    pub branches: Vec<IfBranch>,
    /// Optional trailing `else { ... }` block.
    pub else_branch: Option<Block>,
    /// Redirections attached after the final `}`.
    pub redirects: Vec<Redirect>,
}

/// One condition-and-body branch in an [`IfExpr`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct IfBranch {
    /// Condition tested before running `body`.
    pub condition: Condition,
    /// Statements run when `condition` evaluates to true.
    pub body: Block,
}

/// A `try { ... } catch ... { ... }` block that handles a bad exit code.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct TryExpr {
    /// Statements run until the first one finishes with a non-zero status.
    pub body: Block,
    /// Catch arms, tried in order. The first match handles the failure.
    pub catches: Vec<CatchArm>,
    /// Redirections attached after the final `}`.
    pub redirects: Vec<Redirect>,
}

/// One `catch [CODE ...] { ... }` arm in a [`TryExpr`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct CatchArm {
    /// Exit codes this arm matches. Empty for a bare `catch`, which matches any non-zero status.
    pub codes: Vec<i32>,
    /// Statements run when this arm matches.
    pub body: Block,
}

/// A `switch ( WORD ) { case ... }` statement.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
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
#[non_exhaustive]
pub struct SwitchArm {
    /// Labels compared against the subject. Empty for `default`.
    pub labels: Vec<Word>,
    /// Whether this arm is `default`.
    pub is_default: bool,
    /// Statements run when this arm matches or is fallen into.
    pub body: Block,
    /// Whether the body ended with `fallthrough`, continuing into the next arm.
    pub fallthrough: bool,
}

/// A condition evaluated by an `if` or `elseif` branch.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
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
#[non_exhaustive]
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
#[non_exhaustive]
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
    /// `-s path`: file exists and has nonzero size.
    NonEmptyFile,
    /// `-L path`: path is a symbolic link.
    Symlink,
    /// `-x path`: path is executable.
    Executable,
}

/// A command name, its arguments, and its I/O redirections.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct CommandExpr {
    /// Command name followed by arguments.
    pub words: Vec<Word>,
    /// File or process-substitution redirections attached to this command.
    pub redirects: Vec<Redirect>,
}

/// An I/O redirection attached to a command, conditional, or group.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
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
    StdinCommand(Box<Block>),
    /// `2>&1`: duplicate standard output to standard error.
    StderrToStdout,
    /// `1>&2`: duplicate standard error to standard output.
    StdoutToStderr,
    /// `&> path`: redirect both output streams to a new file.
    BothCreate(Word),
    /// `&>> path`: append both output streams to a file.
    BothAppend(Word),
    /// `<<< word`: use a word as standard input.
    HereString(Word),
    /// `<< delimiter`: use a here-document as standard input.
    HereDoc(Word),
}

/// A single shell word composed of literal and expandable segments.
#[derive(Clone, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Word {
    /// Ordered parts concatenated after expansion.
    pub parts: Vec<WordPart>,
    /// Whether the source word contained no quoting or escaping.
    pub(crate) unquoted: bool,
}

impl Word {
    pub(crate) fn is_assignment(&self) -> bool {
        let Some(WordPart::Expandable(text)) = self.parts.first() else {
            return false;
        };
        let Some((name, _)) = text.split_once('=') else {
            return false;
        };
        let mut bytes = name.bytes();
        bytes
            .next()
            .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
            && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
    }
}

impl std::fmt::Debug for Word {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Word(<redacted>)")
    }
}

/// One segment of a [`Word`].
#[derive(Clone, Eq, PartialEq)]
#[non_exhaustive]
pub enum WordPart {
    /// Verbatim text (from single quotes or backslash escapes) that must not be expanded.
    Literal(String),
    /// Text (unquoted or double-quoted) subject to `$VAR` / `${VAR}` expansion at runtime.
    Expandable(String),
    /// A `$( ... )` command substitution executed in a subshell with trailing newlines stripped.
    CommandSubst(Block),
    /// All positional arguments as separate list elements.
    AllArgs,
    /// A parsed arithmetic expression.
    Arithmetic(crate::arithmetic::Arithmetic),
}

impl std::fmt::Debug for WordPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WordPart(<redacted>)")
    }
}

#[cfg(test)]
mod validation_tests {
    use super::Script;

    #[test]
    fn all_args_only_in_lists() {
        assert!(Script::parse("echo \"$@\"").is_ok());
        assert!(Script::parse("for x in \"$@\" { echo ok; }").is_ok());
        assert!(Script::parse("\"$@\"").is_err());
        assert!(Script::parse("echo hi > \"$@\"").is_err());
        assert!(Script::parse("if -z \"$@\" { echo ok; }").is_err());
    }

    #[test]
    fn combined_block_and_substitution_depth_is_bounded() {
        let source = format!("{}echo $(echo ok){}", "( ".repeat(64), " )".repeat(64));
        assert!(Script::parse(&source).is_err());
    }

    #[test]
    fn condition_trees_are_bounded() {
        let source = format!("if {}true {{ echo ok; }}", "! ".repeat(65));
        assert!(Script::parse(&source).is_err());
    }

    #[test]
    fn debug_does_not_expose_word_contents() {
        let script = Script::parse("echo secret_marker").unwrap();
        assert!(!format!("{script:?}").contains("secret_marker"));
    }

    #[test]
    fn parenthesized_condition_preview_preserves_substitutions() {
        let script = Script::parse("if ( $(echo left) == $(echo right) ) { echo ok; }").unwrap();
        let super::Node::If(branches) = &script.statements()[0].first.stages[0] else {
            panic!("expected if");
        };
        let super::Condition::Compare { left, right, .. } = &branches.branches[0].condition else {
            panic!("expected comparison");
        };
        for word in [left, right] {
            let [super::WordPart::CommandSubst(inner)] = word.parts.as_slice() else {
                panic!("expected command substitution");
            };
            assert_eq!(inner.statements().len(), 1);
        }
    }

    #[test]
    fn group_condition_fallback_preserves_words() {
        let script = Script::parse("if (echo $(echo nested)) | cat { echo ok; }").unwrap();
        let super::Node::If(branches) = &script.statements()[0].first.stages[0] else {
            panic!("expected if");
        };
        let super::Condition::Command(pipeline) = &branches.branches[0].condition else {
            panic!("expected command condition");
        };
        assert_eq!(pipeline.stages.len(), 2);
        let super::Node::Group { script, .. } = &pipeline.stages[0] else {
            panic!("expected group");
        };
        let super::Node::Command(command) = &script.statements()[0].first.stages[0] else {
            panic!("expected command");
        };
        assert!(matches!(command.words[1].parts.as_slice(),
            [super::WordPart::CommandSubst(inner)] if inner.statements().len() == 1));
    }
}
