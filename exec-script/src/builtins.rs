//! Portable fallback implementations for common shell utilities when unavailable on `PATH`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::Duration;

use crate::Error;
use crate::path::{resolve_all_in_env_path, resolve_in_env_path};
use crate::transport::{INTERMEDIATE_LIMIT, Limits, Routes};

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
        "echo"
            | "cat"
            | "print"
            | "printf"
            | "which"
            | "mkdir"
            | "sleep"
            | "rm"
            | "cp"
            | "mv"
            | "touch"
    )
}

/// Runs the fallback implementation of `name`.
pub(crate) fn run_fallback(
    name: &str,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    io: &Routes,
    limits: &Limits,
) -> Result<i32, Error> {
    limits.check()?;
    if name == "sleep" {
        return match fallback_sleep_deadline(args, limits) {
            Err(Error::Builtin { .. }) => {
                io.err.write(b"sleep: invalid duration or option\n")?;
                Ok(1)
            }
            result => result,
        };
    }
    if name == "cat" {
        return fallback_cat_stream(args, cwd, io, limits);
    }
    if name == "rm" || name == "cp" {
        let result = if name == "rm" {
            walk_rm(args, cwd, limits)
        } else {
            walk_cp(args, cwd, limits)
        };
        return match result {
            Ok(()) => Ok(0),
            Err(Error::Timeout | Error::IntermediateLimit) => result.map(|()| 0),
            Err(_) => {
                io.err
                    .write(format!("{name}: operation failed\n").as_bytes())?;
                Ok(1)
            }
        };
    }
    if name == "printf" {
        return printf_stream(args, io, limits);
    }
    let out = match name {
        "echo" => fallback_echo(args),
        "print" => fallback_print(args),
        "printf" | "cat" | "sleep" | "rm" | "cp" => unreachable!(),
        "which" => fallback_which(args, env, cwd),
        "mkdir" => fallback_mkdir(args, cwd),
        "mv" => fallback_mv(args, cwd),
        "touch" => fallback_touch(args, cwd),
        _ => unreachable!("is_fallback_builtin checked"),
    };
    io.out.write(&out.stdout)?;
    io.err.write(&out.stderr)?;
    Ok(out.code)
}

fn fallback_sleep_deadline(args: &[String], limits: &Limits) -> Result<i32, Error> {
    let args = if args.first().is_some_and(|arg| arg == "--") {
        &args[1..]
    } else {
        args
    };
    if args.len() != 1 {
        return Err(Error::Builtin {
            name: "sleep".into(),
            message: "expected one duration".into(),
        });
    }
    let raw = &args[0];
    let d = if let Some(n) = raw.strip_suffix("ms") {
        Duration::from_millis(
            n.parse::<u64>()
                .ok()
                .filter(|_| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| Error::Builtin {
                    name: "sleep".into(),
                    message: "invalid duration".into(),
                })?,
        )
    } else {
        let s = raw
            .parse::<f64>()
            .ok()
            .filter(|_| raw.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .ok_or_else(|| Error::Builtin {
                name: "sleep".into(),
                message: "invalid duration".into(),
            })?;
        if !s.is_finite() || s < 0.0 {
            return Err(Error::Builtin {
                name: "sleep".into(),
                message: "invalid duration".into(),
            });
        }
        Duration::try_from_secs_f64(s).map_err(|_| Error::Builtin {
            name: "sleep".into(),
            message: "invalid duration".into(),
        })?
    };
    let started = std::time::Instant::now();
    loop {
        limits.check()?;
        let left = d.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Ok(0);
        }
        std::thread::sleep(
            left.min(limits.remaining()?.unwrap_or(left))
                .min(Duration::from_millis(20)),
        );
    }
}

fn fallback_cat_stream(
    args: &[String],
    cwd: &Path,
    io: &Routes,
    limits: &Limits,
) -> Result<i32, Error> {
    let mut opts = CatOptions::default();
    let mut operands = Vec::new();
    let mut parsing = true;
    for a in args {
        if parsing && a == "--" {
            parsing = false;
            continue;
        }
        if parsing && a == "-" {
            operands.push("-");
            continue;
        }
        if parsing && a.starts_with('-') && a != "-" {
            if opts.apply_flags(&a[1..]).is_some() {
                io.err.write(b"cat: invalid option\n")?;
                return Ok(1);
            }
            continue;
        }
        parsing = false;
        operands.push(a.as_str());
    }
    let mut consumed = false;
    let mut formatter = CatFormatter::new(opts);
    let mut code = 0;
    let inputs: Vec<Option<std::path::PathBuf>> = if operands.is_empty() {
        vec![None]
    } else {
        operands
            .iter()
            .map(|s| {
                if *s == "-" {
                    None
                } else {
                    Some(resolve_script_path(cwd, s))
                }
            })
            .collect()
    };
    for path in inputs {
        limits.check()?;
        if path.is_none() && consumed {
            continue;
        }
        if path.is_none() {
            consumed = true;
        }
        let mut source: Box<dyn std::io::Read> = if let Some(p) = path {
            if let Ok(f) = std::fs::File::open(p) {
                Box::new(f)
            } else {
                code = 1;
                io.err.write(b"cat: could not open input\n")?;
                continue;
            }
        } else {
            io.input.reader(limits)?
        };
        let mut buf = [0u8; 8192];
        let mut pending = Vec::new();
        loop {
            limits.check()?;
            let n = source.read(&mut buf).map_err(crate::transport::io_error)?;
            if n == 0 {
                break;
            }
            if !opts.needs_line_formatting() {
                io.out.write(&buf[..n])?;
                continue;
            }
            pending.extend_from_slice(&buf[..n]);
            if pending.len() > INTERMEDIATE_LIMIT {
                return Err(Error::IntermediateLimit);
            }
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line = pending.drain(..=end).collect::<Vec<_>>();
                let mut out = Vec::new();
                formatter.push(&line, &mut out);
                io.out.write(&out)?;
            }
        }
        if !pending.is_empty() {
            let mut out = Vec::new();
            formatter.push(&pending, &mut out);
            io.out.write(&out)?;
        }
    }
    Ok(code)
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

fn resolve_script_path(cwd: &Path, raw: &str) -> std::path::PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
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
                stderr: b"which: invalid option\n".to_vec(),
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
                let _ = writeln!(stderr_string(&mut stderr), "which: command not found");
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
                stderr: b"mkdir: invalid option\n".to_vec(),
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
        if result.is_err() {
            let _ = writeln!(stderr_string(&mut stderr), "mkdir: operation failed");
            code = 1;
        }
    }

    FallbackOutput {
        code,
        stdout: Vec::new(),
        stderr,
    }
}

fn utility_error(name: &str, message: &str) -> FallbackOutput {
    FallbackOutput {
        code: 1,
        stdout: Vec::new(),
        stderr: format!("{name}: {message}\n").into_bytes(),
    }
}

const MAX_WALK_VISITS: usize = 100_000;

fn walk_error() -> Error {
    crate::transport::io_error(std::io::Error::other("filesystem operation failed"))
}

// Reject symlinks in every existing component, not just in the final entry.
fn check_components(path: &Path, allow_final_link: bool, limits: &Limits) -> Result<(), Error> {
    let mut current = std::path::PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        limits.check()?;
        current.push(component.as_os_str());
        if let Ok(meta) = std::fs::symlink_metadata(&current)
            && is_link(&meta)
            && !(allow_final_link && components.peek().is_none())
        {
            return Err(walk_error());
        }
    }
    Ok(())
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn filesystem_operand(cwd: &Path, raw: &str) -> (std::path::PathBuf, bool) {
    use std::path::Component;

    // A trailing separator can make symlink_metadata follow the final link. Strip only
    // separators: keep root and prefix spellings intact and don't collapse '.' or '..'.
    let path = Path::new(raw);
    let operand = if path
        .components()
        .all(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
    {
        raw
    } else if matches!(path.components().next(), Some(Component::Prefix(p)) if p.kind().is_verbatim())
    {
        raw.trim_end_matches('\\')
    } else {
        raw.trim_end_matches(std::path::is_separator)
    };
    (
        resolve_script_path(cwd, operand),
        operand.len() != raw.len(),
    )
}

fn walk_args<'a>(args: &'a [String], flags: &str) -> Result<(Vec<&'a str>, bool, bool), Error> {
    let mut paths = Vec::new();
    let mut recursive = false;
    let mut force = false;
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            for c in arg[1..].chars() {
                if !flags.contains(c) {
                    return Err(walk_error());
                }
                match c {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    _ => {}
                }
            }
        } else {
            paths.push(arg.as_str());
        }
    }
    Ok((paths, recursive, force))
}

fn walk_rm(args: &[String], cwd: &Path, limits: &Limits) -> Result<(), Error> {
    let (paths, recursive, force) = walk_args(args, "rRf")?;
    if paths.is_empty() {
        return if force { Ok(()) } else { Err(walk_error()) };
    }
    // Validate the entire operand set before performing any deletion.
    if paths.iter().any(|raw| {
        if raw.is_empty() {
            return true;
        }
        // `Path::components` normalizes a trailing '.' away. Check the raw spelling,
        // after any Windows drive prefix, using the target's own path separators.
        let raw = match Path::new(raw).components().next() {
            Some(std::path::Component::Prefix(prefix)) => &raw[prefix.as_os_str().len()..],
            _ => raw,
        };
        let terminal = raw
            .trim_end_matches(std::path::is_separator)
            .rsplit(std::path::is_separator)
            .next()
            .unwrap_or(raw);
        matches!(terminal, "." | "..") || raw.is_empty()
    }) {
        return Err(walk_error());
    }
    let mut visits = 0usize;
    for raw in paths {
        let (path, had_separator) = filesystem_operand(cwd, raw);
        let operation_path = resolve_script_path(cwd, raw);
        check_components(&operation_path, true, limits)?;
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if force && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(walk_error()),
        };
        if had_separator && !metadata.is_dir() && !is_link(&metadata) {
            return Err(walk_error());
        }
        if is_link(&metadata) {
            if had_separator {
                return Err(walk_error());
            }
        } else {
            let canonical = std::fs::canonicalize(&operation_path).map_err(|_| walk_error())?;
            if canonical.parent().is_none() {
                return Err(walk_error());
            }
        }
        let mut stack = vec![(operation_path, false)];
        while let Some((p, post)) = stack.pop() {
            limits.check()?;
            visits += 1;
            if visits > MAX_WALK_VISITS {
                return Err(Error::IntermediateLimit);
            }
            if post {
                std::fs::remove_dir(p).map_err(|_| walk_error())?;
                continue;
            }
            let m = std::fs::symlink_metadata(&p).map_err(|_| walk_error())?;
            if is_link(&m) {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt as _;
                    if m.file_attributes() & 0x10 != 0 {
                        std::fs::remove_dir(p).map_err(|_| walk_error())?;
                        continue;
                    }
                }
                std::fs::remove_file(p).map_err(|_| walk_error())?;
            } else if m.is_dir() {
                if !recursive {
                    return Err(walk_error());
                }
                stack.push((p.clone(), true));
                for entry in std::fs::read_dir(p).map_err(|_| walk_error())? {
                    limits.check()?;
                    if stack.len() >= MAX_WALK_VISITS.saturating_sub(visits) {
                        return Err(Error::IntermediateLimit);
                    }
                    stack.push((entry.map_err(|_| walk_error())?.path(), false));
                }
            } else {
                std::fs::remove_file(p).map_err(|_| walk_error())?;
            }
        }
    }
    Ok(())
}

fn walk_cp(args: &[String], cwd: &Path, limits: &Limits) -> Result<(), Error> {
    let (paths, recursive, _) = walk_args(args, "rR")?;
    if paths.len() != 2 {
        return Err(walk_error());
    }
    if paths.iter().any(|path| path.is_empty()) {
        return Err(walk_error());
    }
    let (src_inspect, src_had_separator) = filesystem_operand(cwd, paths[0]);
    let (dst_inspect, dst_had_separator) = filesystem_operand(cwd, paths[1]);
    let src = resolve_script_path(cwd, paths[0]);
    let mut dst = resolve_script_path(cwd, paths[1]);
    if src_had_separator
        && src_inspect
            .symlink_metadata()
            .is_ok_and(|meta| is_link(&meta))
    {
        return Err(walk_error());
    }
    if dst_had_separator
        && dst_inspect
            .symlink_metadata()
            .is_ok_and(|meta| is_link(&meta))
    {
        return Err(walk_error());
    }
    // Keep the trailing separator on the operand used for I/O: it requires a directory.
    if src_had_separator && !src.is_dir() {
        return Err(walk_error());
    }
    check_components(&src, false, limits)?;
    check_components(&dst, false, limits)?;
    if dst_had_separator && !dst.is_dir() {
        return Err(walk_error());
    }
    if dst.is_dir() {
        dst.push(src.file_name().ok_or_else(walk_error)?);
    }
    check_components(&dst, false, limits)?;
    let source = std::fs::canonicalize(&src).map_err(|_| walk_error())?;
    let parent = dst.parent().ok_or_else(walk_error)?;
    let canonical_parent = std::fs::canonicalize(parent).map_err(|_| walk_error())?;
    let target = canonical_parent.join(dst.file_name().ok_or_else(walk_error)?);
    if target == source || target.starts_with(&source) {
        return Err(walk_error());
    }
    let mut stack = vec![(src, dst)];
    let mut visits = 0usize;
    while let Some((src, dst)) = stack.pop() {
        limits.check()?;
        visits += 1;
        if visits > MAX_WALK_VISITS {
            return Err(Error::IntermediateLimit);
        }
        let meta = std::fs::symlink_metadata(&src).map_err(|_| walk_error())?;
        if is_link(&meta) {
            return Err(walk_error());
        }
        check_components(&dst, false, limits)?;
        if meta.is_dir() {
            if !recursive {
                return Err(walk_error());
            }
            match std::fs::create_dir(&dst) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dst.is_dir() => {}
                Err(_) => return Err(walk_error()),
            }
            for entry in std::fs::read_dir(&src).map_err(|_| walk_error())? {
                limits.check()?;
                if stack.len() >= MAX_WALK_VISITS.saturating_sub(visits) {
                    return Err(Error::IntermediateLimit);
                }
                let entry = entry.map_err(|_| walk_error())?;
                stack.push((entry.path(), dst.join(entry.file_name())));
            }
        } else if meta.is_file() {
            copy_regular_file(&src, &dst, &meta, limits)?;
        } else {
            return Err(walk_error());
        }
    }
    Ok(())
}

fn copy_regular_file(
    src: &Path,
    dst: &Path,
    source_meta: &std::fs::Metadata,
    limits: &Limits,
) -> Result<(), Error> {
    let create = match dst.symlink_metadata() {
        Ok(existing) if !is_link(&existing) && existing.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if existing.dev() == source_meta.dev() && existing.ino() == source_meta.ino() {
                    return Err(walk_error());
                }
            }
            #[cfg(windows)]
            if same_file::is_same_file(src, dst).map_err(|_| walk_error())? {
                return Err(walk_error());
            }
            false
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        _ => return Err(walk_error()),
    };
    let mut input = std::fs::File::open(src).map_err(|_| walk_error())?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .truncate(!create)
        .create_new(create)
        .open(dst)
        .map_err(|_| walk_error())?;
    let mut buf = [0; 8192];
    loop {
        limits.check()?;
        let n = input.read(&mut buf).map_err(|_| walk_error())?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n]).map_err(|_| walk_error())?;
    }
    let permissions = source_meta.permissions();
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::Permissions::from_mode(permissions.mode() & 0o777)
    };
    output
        .set_permissions(permissions)
        .map_err(|_| walk_error())
}

fn fallback_mv(args: &[String], cwd: &Path) -> FallbackOutput {
    let Ok((paths, _, force)) = walk_args(args, "f") else {
        return utility_error("mv", "invalid option");
    };
    let [src, dst] = paths.as_slice() else {
        return utility_error("mv", "expected SRC and DST");
    };
    if src.is_empty() || dst.is_empty() {
        return utility_error("mv", "empty operand");
    }
    let (src_inspect, src_had_separator) = filesystem_operand(cwd, src);
    let (dst_inspect, dst_had_separator) = filesystem_operand(cwd, dst);
    let src = resolve_script_path(cwd, src);
    let mut dst = resolve_script_path(cwd, dst);
    if src_had_separator {
        match src_inspect.symlink_metadata() {
            Ok(meta) if !is_link(&meta) && meta.is_dir() => {}
            _ => return utility_error("mv", "source is not a directory"),
        }
    }
    if dst_had_separator && !dst.is_dir() {
        return utility_error("mv", "destination is not a directory");
    }
    if let Ok(meta) = dst_inspect.symlink_metadata() {
        if is_link(&meta) {
            if dst_had_separator {
                return utility_error("mv", "destination is a link");
            }
        } else if meta.is_dir()
            && let Some(n) = src.file_name()
        {
            dst.push(n);
        }
    }
    match dst.symlink_metadata() {
        Ok(meta) if !force || meta.is_dir() => {
            return utility_error("mv", "destination exists");
        }
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            return utility_error("mv", "cannot access destination");
        }
        _ => {}
    }
    match std::fs::rename(src, dst) {
        Ok(()) => FallbackOutput::ok(Vec::new()),
        Err(_) => utility_error("mv", "rename failed"),
    }
}
fn fallback_touch(args: &[String], cwd: &Path) -> FallbackOutput {
    let Ok((paths, _, _)) = walk_args(args, "") else {
        return utility_error("touch", "invalid option");
    };
    if paths.is_empty() {
        return utility_error("touch", "missing operand");
    }
    if paths.iter().any(|raw| raw.is_empty()) {
        return utility_error("touch", "empty operand");
    }
    for raw in paths {
        let (inspect, had_separator) = filesystem_operand(cwd, raw);
        let p = resolve_script_path(cwd, raw);
        // This is a pathname preflight, not a race-free no-follow open. A concurrent
        // replacement between metadata and open can still change the entry type.
        let create = match std::fs::symlink_metadata(&inspect) {
            Err(err) if had_separator && err.kind() == std::io::ErrorKind::NotFound => {
                return utility_error("touch", "not a directory");
            }
            Ok(meta) if had_separator && !meta.is_dir() => {
                return utility_error("touch", "not a directory");
            }
            Ok(meta) if !is_link(&meta) && meta.is_file() => false,
            Ok(_) => return utility_error("touch", "not a regular file"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => return utility_error("touch", "cannot access input"),
        };
        let Ok(file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(create)
            .open(p)
        else {
            return utility_error("touch", "cannot open input");
        };
        if file
            .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()))
            .is_err()
        {
            return utility_error("touch", "cannot update modification time");
        }
    }
    FallbackOutput::ok(Vec::new())
}

fn printf_stream(args: &[String], io: &Routes, limits: &Limits) -> Result<i32, Error> {
    let Some(format) = args.first() else {
        io.err.write(b"printf: missing format operand\n")?;
        return Ok(1);
    };
    // Each conversion can emit up to MAX_PRINTF_WIDTH padding, plus its operand.
    // Reject an oversized pass before allocating its output.
    let conversions = format.bytes().filter(|b| *b == b'%').count();
    let operands = &args[1..];
    let max_operand = operands.iter().map(String::len).max().unwrap_or(0);
    let bound = conversions
        .saturating_mul(MAX_PRINTF_WIDTH.saturating_add(max_operand))
        .saturating_add(format.len());
    if bound > INTERMEDIATE_LIMIT {
        return Err(Error::IntermediateLimit);
    }
    let mut index = 0;
    let mut code = 0;
    loop {
        limits.check()?;
        let previous = index;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let stopped = format_pass(format, operands, &mut index, &mut out, &mut err, &mut code);
        if out.len() > INTERMEDIATE_LIMIT || err.len() > INTERMEDIATE_LIMIT {
            return Err(Error::IntermediateLimit);
        }
        io.out.write(&out)?;
        io.err.write(&err)?;
        if stopped || index >= operands.len() || index == previous {
            break;
        }
    }
    Ok(code)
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
            usize::try_from(parsed.unsigned_abs())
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
    let width = if matches!(spec.width, Some(SpecDim::Star)) {
        let parsed = parse_printf_int(next_operand(operands, arg_idx), stderr, code);
        if parsed < 0 {
            let dynamic_spec = FormatSpec {
                align: AlignMode::Left,
                sign: spec.sign,
                alt: spec.alt,
                width: None,
                precision: spec.precision,
                conv: spec.conv,
            };
            let width = usize::try_from(parsed.unsigned_abs())
                .ok()
                .map(|v| v.min(MAX_PRINTF_WIDTH));
            let precision = resolve_dim(spec.precision, operands, arg_idx, stderr, code);
            let raw = next_operand(operands, arg_idx);
            return apply_resolved_spec(&dynamic_spec, raw, width, precision, stdout, stderr, code);
        }
        usize::try_from(parsed.unsigned_abs())
            .ok()
            .map(|v| v.min(MAX_PRINTF_WIDTH))
    } else {
        resolve_dim(spec.width, operands, arg_idx, stderr, code)
    };
    let precision = resolve_dim(spec.precision, operands, arg_idx, stderr, code);
    let raw = next_operand(operands, arg_idx);
    apply_resolved_spec(spec, raw, width, precision, stdout, stderr, code)
}

fn apply_resolved_spec(
    spec: &FormatSpec,
    raw: &str,
    width: Option<usize>,
    precision: Option<usize>,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
    code: &mut i32,
) -> bool {
    let left_align = spec.align == AlignMode::Left;
    let zero_pad = spec.align == AlignMode::ZeroPad;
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

#[allow(clippy::cast_possible_truncation)]
fn format_float(value: f64, spec: &FormatSpec, precision: Option<usize>) -> String {
    let prec = precision.unwrap_or(6);
    let abs = value.abs();
    let prefix = sign_prefix(value.is_sign_negative(), spec);
    let body = match spec.conv {
        b'e' => format!("{abs:.prec$e}"),
        b'E' => format!("{abs:.prec$E}"),
        b'g' | b'G' => {
            let digits = prec.max(1);
            let digits_i32 = i32::try_from(digits).unwrap_or(i32::MAX);
            let exp = if abs == 0.0 {
                0
            } else {
                abs.log10().floor() as i32
            };
            if abs != 0.0 && (exp < -4 || exp >= digits_i32) {
                let raw = format!("{abs:.places$e}", places = digits - 1);
                let (mantissa, exponent) = raw.split_once('e').unwrap_or((&raw, "0"));
                format!(
                    "{}e{}",
                    mantissa.trim_end_matches('0').trim_end_matches('.'),
                    exponent
                )
            } else {
                let places = if abs == 0.0 {
                    digits - 1
                } else {
                    usize::try_from((digits_i32 - 1 - exp).max(0)).unwrap_or(0)
                };
                let raw = format!("{abs:.places$}");
                if raw.contains('.') {
                    raw.trim_end_matches('0').trim_end_matches('.').to_owned()
                } else {
                    raw
                }
            }
        }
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
        let _ = writeln!(stderr_string(stderr), "printf: invalid integer");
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
        let _ = writeln!(stderr_string(stderr), "printf: invalid integer");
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
        let _ = writeln!(stderr_string(stderr), "printf: invalid number");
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
    use crate::transport::{Input, Sink};

    fn run(name: &str, args: &[String], input: &[u8]) -> FallbackOutput {
        let io = Routes {
            input: Input::bytes(input.to_vec()).unwrap(),
            out: Sink::capture(None, false),
            err: Sink::capture(None, false),
        };
        let limits = Limits::new(None, 100);
        let code =
            run_fallback(name, args, Path::new("."), &BTreeMap::new(), &io, &limits).unwrap();
        FallbackOutput {
            code,
            stdout: io.out.take().unwrap().bytes,
            stderr: io.err.take().unwrap().bytes,
        }
    }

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
        let out = run(
            "printf",
            &s(&[
                "%s=%04d|%-4s|%.3s|%x|%X|%o|%.2f\\n",
                "id",
                "7",
                "hi",
                "abcdef",
                "255",
                "255",
                "9",
                "3.5",
            ]),
            b"",
        );
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, b"id=0007|hi  |abc|ff|FF|11|3.50\n");

        let cycled = run("printf", &s(&["[%s]", "a", "b", "c"]), b"");
        assert_eq!(cycled.code, 0);
        assert_eq!(cycled.stdout, b"[a][b][c]");

        let invalid = run("printf", &s(&["%d", "nope"]), b"");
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
            String::from_utf8_lossy(&miss.stderr).contains("which: command not found"),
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
        let numbered = run("cat", &s(&["-n", "-s", "-E"]), b"one\n\n\ntwo\n");
        assert_eq!(numbered.code, 0);
        assert_eq!(numbered.stdout, b"     1\tone$\n     2\t$\n     3\ttwo$\n");

        let missing = run("cat", &s(&["missing-file-12345"]), b"");
        assert_eq!(missing.code, 1);
        assert_ne!(missing.stderr, [] as [u8; 0]);
        let replay = run("cat", &s(&["-", "-"]), b"once");
        assert_eq!(replay.stdout, b"once");
        assert_eq!(missing.stderr, b"cat: could not open input\n");
    }

    #[test]
    fn printf_negative_width_and_general() {
        let out = run(
            "printf",
            &s(&["[%*s][%-*s][%.3g]", "-4", "x", "4", "y", "12.345"]),
            b"",
        );
        assert_eq!(out.stdout, b"[x   ][y   ][12.3]");
    }

    #[test]
    fn sleep_respects_expired_limit() {
        let io = Routes {
            input: Input::Null,
            out: Sink::Null,
            err: Sink::Null,
        };
        let limits = Limits::new(Some(Duration::ZERO), 1);
        assert!(matches!(
            run_fallback(
                "sleep",
                &s(&["1"]),
                Path::new("."),
                &BTreeMap::new(),
                &io,
                &limits
            ),
            Err(Error::Timeout)
        ));
    }
}
