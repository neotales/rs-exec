//! Executable resolution and bounded directory matching.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use neotales_exec::{ResolveError, resolve_executable};

use crate::Error;
use crate::runner::env_get;
use crate::transport::{INTERMEDIATE_LIMIT, Limits, io_error};

type Env = BTreeMap<String, String>;

pub(crate) fn resolve_command(
    command: &str,
    env: &Env,
    cwd: &Path,
) -> Result<PathBuf, ResolveError> {
    resolve_executable(
        cwd,
        env_get(env, "PATH").map(OsStr::new),
        env_get(env, "PATHEXT").map(OsStr::new),
        &[PathBuf::from(command)],
    )
}

pub(crate) fn resolve_in_env_path(command: &str, env: &Env, cwd: &Path) -> Option<PathBuf> {
    resolve_command(command, env, cwd).ok()
}

pub(crate) fn resolve_all_in_env_path(command: &str, env: &Env, cwd: &Path) -> Vec<PathBuf> {
    let candidate = PathBuf::from(command);
    let direct = command.contains('/') || (cfg!(windows) && command.contains('\\'));
    if direct || candidate.is_absolute() {
        return resolve_variants(cwd, None, env, &candidate);
    }
    let mut seen = HashSet::new();
    env_get(env, "PATH")
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|root| !root.as_os_str().is_empty())
        .filter_map(|root| std::env::join_paths([root]).ok())
        .flat_map(|path| resolve_variants(cwd, Some(&path), env, &candidate))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

#[cfg(not(windows))]
fn resolve_variants(
    cwd: &Path,
    path: Option<&OsStr>,
    _env: &Env,
    candidate: &Path,
) -> Vec<PathBuf> {
    resolve_executable(
        cwd,
        path,
        None,
        std::slice::from_ref(&candidate.to_path_buf()),
    )
    .into_iter()
    .collect()
}

#[cfg(windows)]
fn resolve_variants(cwd: &Path, path: Option<&OsStr>, env: &Env, candidate: &Path) -> Vec<PathBuf> {
    // An explicitly invalid PATHEXT disables implicit suffix probes, so each
    // variant is tested individually while still using the shared resolver.
    let exact =
        |value: PathBuf| resolve_executable(cwd, path, Some(OsStr::new("!")), &[value]).ok();
    let mut found = exact(candidate.to_path_buf())
        .into_iter()
        .collect::<Vec<_>>();
    if candidate.extension().is_none() {
        found.extend(windows_suffixes(env).filter_map(|ext| exact(candidate.with_extension(ext))));
    }
    found
}

#[cfg(unix)]
pub(crate) fn executable_test(path: &Path, _env: &Env) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
pub(crate) fn executable_test(path: &Path, env: &Env) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    path.is_file() && windows_suffixes(env).any(|suffix| suffix.eq_ignore_ascii_case(ext))
}

#[cfg(windows)]
fn windows_suffixes(env: &Env) -> impl Iterator<Item = &str> {
    env_get(env, "PATHEXT")
        .filter(|s| !s.is_empty())
        .map_or(".COM;.EXE;.BAT;.CMD", String::as_str)
        .split(';')
        .filter_map(|suffix| suffix.strip_prefix('.'))
        .filter(|suffix| !suffix.is_empty() && suffix.bytes().all(|ch| ch.is_ascii_alphanumeric()))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn executable_test(path: &Path, _env: &Env) -> bool {
    path.is_file()
}

pub(crate) fn glob_paths(cwd: &Path, pattern: &str, limits: &Limits) -> Result<Vec<String>, Error> {
    const MAX_PATTERN_BYTES: usize = 4096;
    const MAX_VISITS: usize = 100_000;
    let malformed = || Error::Builtin {
        name: "glob".into(),
        message: "expected a relative nonrecursive pattern".into(),
    };
    if pattern.len() > MAX_PATTERN_BYTES
        || Path::new(pattern).is_absolute()
        || pattern.contains("**")
    {
        return Err(malformed());
    }
    let pattern = if cfg!(windows) {
        pattern.replace('\\', "/")
    } else {
        pattern.to_owned()
    };
    let mut components = pattern.split('/').peekable();
    let mut parents = vec![String::new()];
    let mut visits = 0usize;
    let mut bytes = 0usize;
    while let Some(segment) = components.next() {
        if segment == "." && parents.len() == 1 && parents[0].is_empty() {
            continue;
        }
        if segment.is_empty() || segment == ".." || (cfg!(windows) && segment.contains(':')) {
            return Err(malformed());
        }
        let terminal = components.peek().is_none();
        let pattern = segment.chars().collect::<Vec<_>>();
        let mut next = Vec::new();
        let mut next_bytes = 0usize;
        for parent in parents {
            limits.check()?;
            let items = match cwd.join(&parent).read_dir() {
                Ok(items) => items,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(io_error(err)),
            };
            for item in items {
                limits.check()?;
                visits += 1;
                if visits > MAX_VISITS {
                    return Err(malformed());
                }
                let item = item.map_err(io_error)?;
                let Ok(name) = item.file_name().into_string() else {
                    continue;
                };
                if name.starts_with('.') || !glob_match(&pattern, &name) {
                    continue;
                }
                if !terminal && !item.file_type().map_err(io_error)?.is_dir() {
                    continue;
                }
                let found = if parent.is_empty() {
                    name
                } else {
                    format!("{parent}/{name}")
                };
                next_bytes += found.len().saturating_add(1);
                if bytes.saturating_add(next_bytes) > INTERMEDIATE_LIMIT {
                    return Err(Error::IntermediateLimit);
                }
                next.push(found);
            }
        }
        bytes = next_bytes;
        parents = next;
    }
    parents.retain(|path| !path.is_empty());
    parents.sort_unstable();
    Ok(parents)
}

// At most one saved star is required: retry from the most recent star,
// consuming one additional character on each mismatch.
fn glob_match(pattern: &[char], name: &str) -> bool {
    let name = name.chars().collect::<Vec<_>>();
    let (mut p, mut n, mut star) = (0, 0, None);
    while let Some(&ch) = name.get(n) {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p + 1, n));
                p += 1;
            }
            Some('?') => {
                p += 1;
                n += 1;
            }
            Some(c) if *c == ch => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((retry, consumed)) = star else {
                    return false;
                };
                p = retry;
                n = consumed + 1;
                star = Some((retry, n));
            }
        }
    }
    pattern[p..].iter().all(|&ch| ch == '*')
}
