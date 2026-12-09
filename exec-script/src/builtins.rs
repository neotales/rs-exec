//! Portable fallback implementations for common shell utilities when unavailable on `PATH`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use crate::path::{resolve_all_in_env_path, resolve_in_env_path};
use crate::runner::env_get;

const MAX_PRINTF_WIDTH: usize = 65_536;

/// Output returned by a fallback utility builtin.
pub(crate) struct FallbackOutput {
    pub(crate) code: i32,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl FallbackOutput {
    const fn ok(stdout: Vec<u8>) -> Self {
        Self {
            code: 0,
            stdout,
            stderr: Vec::new(),
        }
    }
}

/// Reports whether `program` has a built-in fallback implementation when missing from `PATH`.
pub(crate) fn is_fallback_builtin(program: &str) -> bool {
    matches!(
        program,
        "echo" | "cat" | "print" | "printf" | "which" | "mkdir"
    )
}

/// Runs the fallback implementation of `name`.
pub(crate) fn run_fallback(
    name: &str,
    args: &[String],
    stdin: Option<&[u8]>,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    interactive_stdin: bool,
) -> FallbackOutput {
    match name {
        "echo" => fallback_echo(args),
        "print" => fallback_print(args),
        "printf" => fallback_printf(args),
        "cat" => fallback_cat(args, stdin, cwd, interactive_stdin),
        "which" => fallback_which(args, env, cwd),
        "mkdir" => fallback_mkdir(args, cwd),
        _ => unreachable!("is_fallback_builtin checked"),
    }
}

fn fallback_echo(args: &[String]) -> FallbackOutput {
    let mut no_newline = false;
    let mut interpret_escapes = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        let Some(flags) = arg.strip_prefix('-') else {
            break;
        };
        if flags.is_empty() || !flags.chars().all(|ch| matches!(ch, 'n' | 'e' | 'E')) {
            break;
        }
        for ch in flags.chars() {
            match ch {
                'n' => no_newline = true,
                'e' => interpret_escapes = true,
                'E' => interpret_escapes = false,
                _ => {}
            }
        }
        index += 1;
    }

    let joined = args[index..].join(" ");
    let (mut stdout, stopped) = if interpret_escapes {
        unescape_bytes(&joined, true)
    } else {
        (joined.into_bytes(), false)
    };

    if !no_newline && !stopped {
        stdout.push(b'\n');
    }

    FallbackOutput::ok(stdout)
}

fn fallback_print(args: &[String]) -> FallbackOutput {
    let mut no_newline = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "--" => {
                index += 1;
                break;
            }
            "-n" | "-nr" | "-rn" => {
                no_newline = true;
                index += 1;
            }
            "-r" => {
                index += 1;
            }
            _ => break,
        }
    }

    let mut stdout = args[index..].join(" ").into_bytes();
    if !no_newline {
        stdout.push(b'\n');
    }
    FallbackOutput::ok(stdout)
}

fn fallback_cat(
    args: &[String],
    stdin: Option<&[u8]>,
    cwd: &Path,
    interactive_stdin: bool,
) -> FallbackOutput {
    let mut opts = CatOptions::default();
    let mut operands: Vec<&str> = Vec::new();
    let mut parsing_opts = true;

    for arg in args {
        if parsing_opts && arg == "--" {
            parsing_opts = false;
            continue;
        }
        if parsing_opts && arg == "-" {
            operands.push("-");
            continue;
        }
        if parsing_opts
            && let Some(flags) = arg.strip_prefix('-')
            && !flags.is_empty()
        {
            if let Some(unknown) = opts.apply_flags(flags) {
                return FallbackOutput {
                    code: 1,
                    stdout: Vec::new(),
                    stderr: format!("cat: invalid option -- '{unknown}'\n").into_bytes(),
                };
            }
            continue;
        }
        parsing_opts = false;
        operands.push(arg.as_str());
    }

    let mut cached_stdin: Option<Vec<u8>> = None;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code = 0;
    let mut formatter = CatFormatter::new(opts);

    if operands.is_empty() {
        let bytes = read_stdin_bytes(stdin, &mut cached_stdin, interactive_stdin);
        formatter.push(bytes, &mut stdout);
        return FallbackOutput {
            code,
            stdout,
            stderr,
        };
    }

    for operand in operands {
        if operand == "-" {
            let bytes = read_stdin_bytes(stdin, &mut cached_stdin, interactive_stdin);
            formatter.push(bytes, &mut stdout);
        } else {
            let path = resolve_script_path(cwd, operand);
            match std::fs::read(&path) {
                Ok(bytes) => formatter.push(&bytes, &mut stdout),
                Err(err) => {
                    let _ = writeln!(stderr_string(&mut stderr), "cat: {operand}: {err}");
                    code = 1;
                }
            }
        }
    }

    FallbackOutput {
        code,
        stdout,
        stderr,
    }
}

fn resolve_script_path(cwd: &Path, raw: &str) -> std::path::PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn read_stdin_bytes<'a>(
    stdin: Option<&'a [u8]>,
    cached: &'a mut Option<Vec<u8>>,
    interactive_stdin: bool,
) -> &'a [u8] {
    if let Some(bytes) = stdin {
        return bytes;
    }
    if cached.is_none() {
        let mut buf = Vec::new();
        if interactive_stdin {
            let _ = std::io::stdin().read_to_end(&mut buf);
        }
        *cached = Some(buf);
    }
    cached.as_deref().unwrap_or(&[])
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum NumberMode {
    #[default]
    None,
    All,
    NonBlank,
}

#[derive(Clone, Copy, Default)]
struct CatOptions {
    numbering: NumberMode,
    squeeze_blank: bool,
    show_ends: bool,
}

impl CatOptions {
    fn apply_flags(&mut self, flags: &str) -> Option<char> {
        for ch in flags.chars() {
            match ch {
                'n' => {
                    if self.numbering == NumberMode::None {
                        self.numbering = NumberMode::All;
                    }
                }
                'b' => self.numbering = NumberMode::NonBlank,
                's' => self.squeeze_blank = true,
                'E' | 'A' | 'e' => self.show_ends = true,
                'u' => {}
                other => return Some(other),
            }
        }
        None
    }

    const fn needs_line_formatting(self) -> bool {
        !matches!(self.numbering, NumberMode::None) || self.squeeze_blank || self.show_ends
    }
}

struct CatFormatter {
    opts: CatOptions,
    line_no: usize,
    prev_blank: bool,
}

impl CatFormatter {
    const fn new(opts: CatOptions) -> Self {
        Self {
            opts,
            line_no: 1,
            prev_blank: false,
        }
    }

    fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        if !self.opts.needs_line_formatting() {
            out.extend_from_slice(bytes);
            return;
        }

        for segment in bytes.split_inclusive(|b| *b == b'\n') {
            let has_newline = segment.ends_with(b"\n");
            let body = if has_newline {
                &segment[..segment.len() - 1]
            } else {
                segment
            };
            let is_blank = body.is_empty();

            if self.opts.squeeze_blank && has_newline && is_blank {
                if self.prev_blank {
                    continue;
                }
                self.prev_blank = true;
            } else {
                self.prev_blank = false;
            }

            match self.opts.numbering {
                NumberMode::NonBlank if !is_blank => {
                    let _ = write!(out_string(out), "{:>6}\t", self.line_no);
                    self.line_no += 1;
                }
                NumberMode::All => {
                    let _ = write!(out_string(out), "{:>6}\t", self.line_no);
                    self.line_no += 1;
                }
                NumberMode::None | NumberMode::NonBlank => {}
            }

            out.extend_from_slice(body);
            if self.opts.show_ends && has_newline {
                out.push(b'$');
            }
            if has_newline {
                out.push(b'\n');
            }
        }
    }
}

fn fallback_which(args: &[String], env: &BTreeMap<String, String>, cwd: &Path) -> FallbackOutput {
    let mut all = false;
    let mut silent = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-') else {
            break;
        };
        if flags.is_empty() || !flags.chars().all(|ch| matches!(ch, 'a' | 's')) {
            return FallbackOutput {
                code: 1,
                stdout: Vec::new(),
                stderr: format!("which: invalid option: {arg}\n").into_bytes(),
            };
        }
        for ch in flags.chars() {
            match ch {
                'a' => all = true,
                's' => silent = true,
                _ => {}
            }
        }
        index += 1;
    }

    let queries = &args[index..];
    if queries.is_empty() {
        return FallbackOutput {
            code: 1,
            stdout: Vec::new(),
            stderr: b"which: missing operand\n".to_vec(),
        };
    }

    let search_path = env_get(env, "PATH").map_or("", String::as_str);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code = 0;

    for query in queries {
        let matches = if all {
            resolve_all_in_env_path(query, env, cwd)
        } else {
            resolve_in_env_path(query, env, cwd)
                .into_iter()
                .collect::<Vec<_>>()
        };

        if matches.is_empty() {
            code = 1;
            if !silent {
                let _ = writeln!(
                    stderr_string(&mut stderr),
                    "which: no {query} in ({search_path})"
                );
            }
        } else if !silent {
            for path in matches {
                stdout.extend_from_slice(path.to_string_lossy().as_bytes());
                stdout.push(b'\n');
            }
        }
    }

    FallbackOutput {
        code,
        stdout,
        stderr,
    }
}

fn fallback_mkdir(args: &[String], cwd: &Path) -> FallbackOutput {
    let mut parents = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-') else {
            break;
        };
        if flags.is_empty() {
            break;
        }
        if flags != "p" {
            return FallbackOutput {
                code: 1,
                stdout: Vec::new(),
                stderr: format!("mkdir: invalid option -- '{flags}'\n").into_bytes(),
            };
        }
        parents = true;
        index += 1;
    }

    let operands = &args[index..];
    if operands.is_empty() {
        return FallbackOutput {
            code: 1,
            stdout: Vec::new(),
            stderr: b"mkdir: missing operand\n".to_vec(),
        };
    }

    let mut stderr = Vec::new();
    let mut code = 0;

    for operand in operands {
        let path = resolve_script_path(cwd, operand);
        let result = if parents {
            std::fs::create_dir_all(&path)
        } else {
            std::fs::create_dir(&path)
        };
        if let Err(err) = result {
            let _ = writeln!(
                stderr_string(&mut stderr),
                "mkdir: cannot create directory '{operand}': {err}"
            );
            code = 1;
        }
    }

    FallbackOutput {
        code,
        stdout: Vec::new(),
        stderr,
    }
}

fn fallback_printf(args: &[String]) -> FallbackOutput {
    let Some(format) = args.first() else {
        return FallbackOutput {
            code: 1,
            stdout: Vec::new(),
            stderr: b"printf: missing format operand\n".to_vec(),
        };
    };

    let operands = &args[1..];
    let mut arg_idx = 0;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code = 0;

    loop {
        let start_idx = arg_idx;
        let stopped = format_pass(
            format,
            operands,
            &mut arg_idx,
            &mut stdout,
            &mut stderr,
            &mut code,
        );
        if stopped || arg_idx >= operands.len() || arg_idx == start_idx {
            break;
        }
    }

    FallbackOutput {
        code,
        stdout,
        stderr,
    }
}

fn format_pass(
    format: &str,
    operands: &[String],
    arg_idx: &mut usize,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
    code: &mut i32,
) -> bool {
    let bytes = format.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                let (chunk, consumed, stopped) = parse_escape_at(&bytes[pos..], false);
                stdout.extend_from_slice(&chunk);
                pos += consumed;
                if stopped {
                    return true;
                }
            }
            b'%' => {
                if bytes.get(pos + 1) == Some(&b'%') {
                    stdout.push(b'%');
                    pos += 2;
                    continue;
                }
                let Some((spec, consumed)) = parse_spec(&bytes[pos..]) else {
                    stdout.push(b'%');
                    pos += 1;
                    continue;
                };
                pos += consumed;
                if apply_spec(&spec, operands, arg_idx, stdout, stderr, code) {
                    return true;
                }
            }
            byte => {
                stdout.push(byte);
                pos += 1;
            }
        }
    }

    false
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum SignMode {
    #[default]
    Default,
    Plus,
    Space,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum AlignMode {
    #[default]
    Right,
    ZeroPad,
    Left,
}

#[derive(Default)]
struct FormatSpec {
    align: AlignMode,
    sign: SignMode,
    alt: bool,
    width: Option<SpecDim>,
    precision: Option<SpecDim>,
    conv: u8,
}

#[derive(Clone, Copy)]
enum SpecDim {
    Fixed(usize),
    Star,
}

fn parse_spec(bytes: &[u8]) -> Option<(FormatSpec, usize)> {
    let mut pos = 1;
    let mut spec = FormatSpec::default();

    while pos < bytes.len() {
        match bytes[pos] {
            b'-' => spec.align = AlignMode::Left,
            b'+' => spec.sign = SignMode::Plus,
            b' ' => {
                if spec.sign == SignMode::Default {
                    spec.sign = SignMode::Space;
                }
            }
            b'0' => {
                if spec.align == AlignMode::Right {
                    spec.align = AlignMode::ZeroPad;
                }
            }
            b'#' => spec.alt = true,
            _ => break,
        }
        pos += 1;
    }

    if bytes.get(pos) == Some(&b'*') {
        spec.width = Some(SpecDim::Star);
        pos += 1;
    } else {
        let (width, next) = parse_digits(bytes, pos);
        if next > pos {
            spec.width = Some(SpecDim::Fixed(width));
            pos = next;
        }
    }

    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        if bytes.get(pos) == Some(&b'*') {
            spec.precision = Some(SpecDim::Star);
            pos += 1;
        } else {
            let (prec, next) = parse_digits(bytes, pos);
            spec.precision = Some(SpecDim::Fixed(prec));
            pos = next;
        }
    }

    let &conv = bytes.get(pos)?;
    if !matches!(
        conv,
        b's' | b'b'
            | b'c'
            | b'd'
            | b'i'
            | b'u'
            | b'o'
            | b'x'
            | b'X'
            | b'f'
            | b'F'
            | b'e'
            | b'E'
            | b'g'
            | b'G'
    ) {
        return None;
    }
    spec.conv = conv;
    Some((spec, pos + 1))
}

fn parse_digits(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut pos = start;
    let mut value = 0_usize;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(usize::from(bytes[pos] - b'0'))
            .min(MAX_PRINTF_WIDTH);
        pos += 1;
    }
    (value, pos)
}

fn resolve_dim(
    dim: Option<SpecDim>,
    operands: &[String],
    arg_idx: &mut usize,
    stderr: &mut Vec<u8>,
    code: &mut i32,
) -> Option<usize> {
    match dim? {
        SpecDim::Fixed(val) => Some(val),
        SpecDim::Star => {
            let raw = next_operand(operands, arg_idx);
            let parsed = parse_printf_int(raw, stderr, code);
            usize::try_from(parsed.max(0))
                .ok()
                .map(|val| val.min(MAX_PRINTF_WIDTH))
        }
    }
}

fn apply_spec(
    spec: &FormatSpec,
    operands: &[String],
    arg_idx: &mut usize,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
    code: &mut i32,
) -> bool {
    let width = resolve_dim(spec.width, operands, arg_idx, stderr, code);
    let precision = resolve_dim(spec.precision, operands, arg_idx, stderr, code);
    let left_align = spec.align == AlignMode::Left;
    let zero_pad = spec.align == AlignMode::ZeroPad;
    let raw = next_operand(operands, arg_idx);

    match spec.conv {
        b's' => {
            let text = precision.map_or(raw, |limit| truncate_utf8(raw, limit));
            push_padded_bytes(stdout, text.as_bytes(), width, left_align, b' ');
        }
        b'b' => {
            let (mut bytes, stopped) = unescape_bytes(raw, true);
            if let Some(limit) = precision
                && bytes.len() > limit
            {
                bytes.truncate(limit);
            }
            push_padded_bytes(stdout, &bytes, width, left_align, b' ');
            return stopped;
        }
        b'c' => {
            let ch = raw.as_bytes().first().copied().unwrap_or(0);
            push_padded_bytes(stdout, &[ch], width, left_align, b' ');
        }
        b'd' | b'i' => {
            let value = parse_printf_int(raw, stderr, code);
            let formatted = format_signed_int(value, spec, precision);
            let pad = if zero_pad && precision.is_none() {
                b'0'
            } else {
                b' '
            };
            push_padded_number(stdout, &formatted, width, left_align, pad);
        }
        b'u' | b'o' | b'x' | b'X' => {
            let value = parse_printf_uint(raw, stderr, code);
            let formatted = format_unsigned_int(value, spec, precision);
            let pad = if zero_pad && precision.is_none() {
                b'0'
            } else {
                b' '
            };
            push_padded_number(stdout, &formatted, width, left_align, pad);
        }
        _ => {
            let value = parse_printf_float(raw, stderr, code);
            let formatted = format_float(value, spec, precision);
            let pad = if zero_pad { b'0' } else { b' ' };
            push_padded_number(stdout, &formatted, width, left_align, pad);
        }
    }
    false
}

fn next_operand<'a>(operands: &'a [String], arg_idx: &mut usize) -> &'a str {
    if let Some(val) = operands.get(*arg_idx) {
        *arg_idx += 1;
        val.as_str()
    } else {
        *arg_idx += 1;
        ""
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn format_signed_int(value: i128, spec: &FormatSpec, precision: Option<usize>) -> String {
    if precision == Some(0) && value == 0 {
        return sign_prefix(false, spec).to_owned();
    }
    let neg = value < 0;
    let mag = value.unsigned_abs();
    let digits = mag.to_string();
    let padded = zero_pad_digits(&digits, precision);
    format!("{}{padded}", sign_prefix(neg, spec))
}

fn sign_prefix(negative: bool, spec: &FormatSpec) -> &'static str {
    if negative {
        "-"
    } else {
        match spec.sign {
            SignMode::Plus => "+",
            SignMode::Space => " ",
            SignMode::Default => "",
        }
    }
}

fn format_unsigned_int(value: u128, spec: &FormatSpec, precision: Option<usize>) -> String {
    if precision == Some(0) && value == 0 && !(spec.alt && spec.conv == b'o') {
        return String::new();
    }
    let digits = match spec.conv {
        b'u' => format!("{value}"),
        b'o' => format!("{value:o}"),
        b'x' => format!("{value:x}"),
        b'X' => format!("{value:X}"),
        _ => unreachable!(),
    };
    let mut padded = zero_pad_digits(&digits, precision);
    if spec.alt && value != 0 {
        match spec.conv {
            b'o' if !padded.starts_with('0') => padded.insert(0, '0'),
            b'x' => padded.insert_str(0, "0x"),
            b'X' => padded.insert_str(0, "0X"),
            _ => {}
        }
    }
    padded
}

fn format_float(value: f64, spec: &FormatSpec, precision: Option<usize>) -> String {
    let prec = precision.unwrap_or(6);
    let abs = value.abs();
    let prefix = sign_prefix(value.is_sign_negative(), spec);
    let body = match spec.conv {
        b'e' => format!("{abs:.prec$e}"),
        b'E' => format!("{abs:.prec$E}"),
        _ => format!("{abs:.prec$}"),
    };
    format!("{prefix}{body}")
}

fn zero_pad_digits(digits: &str, precision: Option<usize>) -> String {
    let Some(min_digits) = precision else {
        return digits.to_owned();
    };
    if digits.len() >= min_digits {
        return digits.to_owned();
    }
    let mut out = String::with_capacity(min_digits);
    for _ in 0..(min_digits - digits.len()) {
        out.push('0');
    }
    out.push_str(digits);
    out
}

fn push_padded_bytes(
    out: &mut Vec<u8>,
    bytes: &[u8],
    width: Option<usize>,
    left_align: bool,
    pad: u8,
) {
    let target = width.unwrap_or(0);
    if bytes.len() >= target {
        out.extend_from_slice(bytes);
        return;
    }
    let padding = target - bytes.len();
    if left_align {
        out.extend_from_slice(bytes);
        out.resize(out.len() + padding, pad);
    } else {
        out.resize(out.len() + padding, pad);
        out.extend_from_slice(bytes);
    }
}

fn push_padded_number(
    out: &mut Vec<u8>,
    text: &str,
    width: Option<usize>,
    left_align: bool,
    pad: u8,
) {
    let bytes = text.as_bytes();
    let target = width.unwrap_or(0);
    if bytes.len() >= target {
        out.extend_from_slice(bytes);
        return;
    }
    if pad == b'0' && !left_align {
        let prefix_len = if bytes.starts_with(b"0x") || bytes.starts_with(b"0X") {
            2
        } else {
            usize::from(matches!(bytes.first(), Some(b'-' | b'+' | b' ')))
        };
        let (prefix, rest) = bytes.split_at(prefix_len);
        out.extend_from_slice(prefix);
        out.resize(out.len() + (target - bytes.len()), b'0');
        out.extend_from_slice(rest);
        return;
    }
    push_padded_bytes(out, bytes, width, left_align, pad);
}

fn parse_printf_int(raw: &str, stderr: &mut Vec<u8>, code: &mut i32) -> i128 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let (neg, unsigned) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };

    let parsed = parse_radix_u128(unsigned).and_then(|mag| {
        if neg {
            i128::try_from(mag).ok().map(|v| -v)
        } else {
            i128::try_from(mag).ok()
        }
    });

    if let Some(val) = parsed {
        val
    } else {
        let _ = writeln!(stderr_string(stderr), "printf: '{raw}': invalid integer");
        *code = 1;
        0
    }
}

fn parse_printf_uint(raw: &str, stderr: &mut Vec<u8>, code: &mut i32) -> u128 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if trimmed.starts_with('-') {
        let signed = parse_printf_int(trimmed, stderr, code);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return u128::from((signed as i64) as u64);
    }
    let unsigned = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if let Some(val) = parse_radix_u128(unsigned) {
        val
    } else {
        let _ = writeln!(stderr_string(stderr), "printf: '{raw}': invalid integer");
        *code = 1;
        0
    }
}

fn parse_radix_u128(raw: &str) -> Option<u128> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u128::from_str_radix(hex, 16).ok()
    } else if raw.len() > 1 && raw.starts_with('0') {
        u128::from_str_radix(&raw[1..], 8).ok()
    } else {
        raw.parse::<u128>().ok()
    }
}

fn parse_printf_float(raw: &str, stderr: &mut Vec<u8>, code: &mut i32) -> f64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if let Ok(val) = trimmed.parse::<f64>() {
        val
    } else {
        let _ = writeln!(stderr_string(stderr), "printf: '{raw}': invalid number");
        *code = 1;
        0.0
    }
}

fn unescape_bytes(input: &str, allow_stop: bool) -> (Vec<u8>, bool) {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut pos = 0;

    while pos < bytes.len() {
        if bytes[pos] == b'\\' {
            let (chunk, consumed, stopped) = parse_escape_at(&bytes[pos..], true);
            out.extend_from_slice(&chunk);
            pos += consumed;
            if allow_stop && stopped {
                return (out, true);
            }
        } else {
            out.push(bytes[pos]);
            pos += 1;
        }
    }

    (out, false)
}

fn parse_escape_at(bytes: &[u8], zero_octal_prefix: bool) -> (Vec<u8>, usize, bool) {
    let Some(&next) = bytes.get(1) else {
        return (vec![b'\\'], 1, false);
    };

    match next {
        b'a' => (vec![0x07], 2, false),
        b'b' => (vec![0x08], 2, false),
        b'c' => (Vec::new(), 2, true),
        b'e' | b'E' => (vec![0x1B], 2, false),
        b'f' => (vec![0x0C], 2, false),
        b'n' => (vec![b'\n'], 2, false),
        b'r' => (vec![b'\r'], 2, false),
        b't' => (vec![b'\t'], 2, false),
        b'v' => (vec![0x0B], 2, false),
        b'\\' => (vec![b'\\'], 2, false),
        b'"' => (vec![b'"'], 2, false),
        b'\'' => (vec![b'\''], 2, false),
        b'x' => parse_hex_escape(bytes),
        b'0' if zero_octal_prefix => parse_octal_escape(bytes, 2),
        b'0'..=b'7' if !zero_octal_prefix => parse_octal_escape(bytes, 1),
        other => (vec![b'\\', other], 2, false),
    }
}

fn parse_hex_escape(bytes: &[u8]) -> (Vec<u8>, usize, bool) {
    let mut val = 0_u8;
    let mut digits = 0_usize;
    while digits < 2
        && let Some(&b) = bytes.get(2 + digits)
        && let Some(hex) = (b as char).to_digit(16)
    {
        #[allow(clippy::cast_possible_truncation)]
        {
            val = (val << 4) | (hex as u8);
        }
        digits += 1;
    }
    if digits == 0 {
        (vec![b'\\', b'x'], 2, false)
    } else {
        (vec![val], 2 + digits, false)
    }
}

fn parse_octal_escape(bytes: &[u8], start_idx: usize) -> (Vec<u8>, usize, bool) {
    let mut val = 0_u16;
    let mut digits = 0_usize;
    while digits < 3
        && let Some(&b) = bytes.get(start_idx + digits)
        && (b'0'..=b'7').contains(&b)
    {
        val = (val << 3) | u16::from(b - b'0');
        digits += 1;
    }
    #[allow(clippy::cast_possible_truncation)]
    (vec![val as u8], start_idx + digits, false)
}

struct VecWriter<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for VecWriter<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

const fn stderr_string(buf: &mut Vec<u8>) -> VecWriter<'_> {
    VecWriter(buf)
}

const fn out_string(buf: &mut Vec<u8>) -> VecWriter<'_> {
    VecWriter(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn echo_and_print_handle_flags_and_escapes() {
        let out = fallback_echo(&s(&["-n", "hello", "world"]));
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, b"hello world");

        let esc = fallback_echo(&s(&["-e", r"a\tb\nc\x41\0102"]));
        assert_eq!(esc.stdout, b"a\tb\ncAB\n");

        let stopped = fallback_echo(&s(&["-e", r"before\cafter"]));
        assert_eq!(stopped.stdout, b"before");

        let literal_dash = fallback_echo(&s(&["-z", "ok"]));
        assert_eq!(literal_dash.stdout, b"-z ok\n");

        let printed = fallback_print(&s(&["-n", "--", "-flag", "val"]));
        assert_eq!(printed.stdout, b"-flag val");
    }

    #[test]
    fn printf_formats_strings_integers_floats_and_cycles() {
        let out = fallback_printf(&s(&[
            "%s=%04d|%-4s|%.3s|%x|%X|%o|%.2f\\n",
            "id",
            "7",
            "hi",
            "abcdef",
            "255",
            "255",
            "9",
            "3.5",
        ]));
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, b"id=0007|hi  |abc|ff|FF|11|3.50\n");

        let cycled = fallback_printf(&s(&["[%s]", "a", "b", "c"]));
        assert_eq!(cycled.code, 0);
        assert_eq!(cycled.stdout, b"[a][b][c]");

        let invalid = fallback_printf(&s(&["%d", "nope"]));
        assert_eq!(invalid.code, 1);
        assert_eq!(invalid.stdout, b"0");
        assert_ne!(invalid.stderr, [] as [u8; 0]);
    }

    #[test]
    fn which_reports_a_miss_unless_silent() {
        let env = BTreeMap::new();

        let miss = fallback_which(&s(&["missing-which-name"]), &env, Path::new("."));
        assert_eq!(miss.code, 1);
        assert_eq!(miss.stdout, [] as [u8; 0]);
        assert!(
            String::from_utf8_lossy(&miss.stderr).contains("which: no missing-which-name in ("),
            "stderr: {}",
            String::from_utf8_lossy(&miss.stderr)
        );

        let silent = fallback_which(&s(&["-s", "missing-which-name"]), &env, Path::new("."));
        assert_eq!(silent.code, 1);
        assert_eq!(silent.stdout, [] as [u8; 0]);
        assert_eq!(silent.stderr, [] as [u8; 0]);

        let missing_operand = fallback_which(&[], &env, Path::new("."));
        assert_eq!(missing_operand.code, 1);
        assert_eq!(missing_operand.stderr, b"which: missing operand\n");
    }

    #[test]
    fn cat_formats_lines_and_handles_missing_files() {
        let numbered = fallback_cat(
            &s(&["-n", "-s", "-E"]),
            Some(b"one\n\n\ntwo\n"),
            Path::new("."),
            false,
        );
        assert_eq!(numbered.code, 0);
        assert_eq!(numbered.stdout, b"     1\tone$\n     2\t$\n     3\ttwo$\n");

        let missing = fallback_cat(&s(&["missing-file-12345"]), None, Path::new("."), false);
        assert_eq!(missing.code, 1);
        assert_ne!(missing.stderr, [] as [u8; 0]);
    }
}
