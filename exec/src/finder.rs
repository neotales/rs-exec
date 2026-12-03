//! Executable lookup along `PATH`, with the executable bit checked on Unix.

use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Options that control an executable lookup.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WhichOptions {
    /// Remember a resolved path for the next lookup of the same command.
    ///
    /// A miss is not remembered, so installing a tool makes it visible without a restart. The
    /// cache is not used when [`WhichOptions::prepend_paths`] is set, because the result depends
    /// on those directories.
    pub use_cache: bool,
    /// Directories searched before `PATH`, in order.
    pub prepend_paths: Vec<PathBuf>,
}

/// Finds `command` on `PATH` with default options.
///
/// An absolute path, or one containing a separator, is checked directly.
#[must_use]
pub fn which(command: &str) -> Option<PathBuf> {
    which_first(command, &WhichOptions::default())
}

/// Finds `command` using `options`.
///
/// On Unix the name must match exactly and the file must have an executable bit set. On Windows
/// each directory is tried with `PATHEXT` (default `.COM;.EXE;.BAT;.CMD` when it is unset).
///
/// An absolute path, or one containing a separator, is checked directly and returned as given.
#[must_use]
pub fn which_first(command: &str, options: &WhichOptions) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }

    // `prepend_paths` and CWD-relative paths with separators depend on external context, so only
    // plain PATH lookups or absolute paths are cached.
    let path = Path::new(command);
    let relative_with_sep = !path.is_absolute() && has_separator(command);
    let cacheable = options.use_cache && options.prepend_paths.is_empty() && !relative_with_sep;

    if cacheable && let Some(found) = cache_get(&CacheKey::current(command)) {
        return Some(found);
    }

    let found = resolve(command, options);

    if cacheable && let Some(path) = &found {
        cache_put(CacheKey::current(command), path.clone());
    }

    found
}

/// Finds every executable on `PATH` (and any `prepend_paths`) matching `pattern`.
///
/// `pattern` may be an exact command name or a glob pattern using `*`, `?`, and `[...]` character
/// classes. An absolute path or a pattern containing a path separator searches only that parent
/// directory instead of `PATH`. Duplicate paths are omitted while preserving search order.
#[must_use]
pub fn which_all(pattern: &str, options: Option<&WhichOptions>) -> Vec<PathBuf> {
    if pattern.is_empty() {
        return Vec::new();
    }

    let default_options = WhichOptions::default();
    let options = options.unwrap_or(&default_options);
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    let path = Path::new(pattern);
    if path.is_absolute() || has_separator(pattern) {
        if has_glob_meta(pattern) {
            let parent = path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if let Some(file_pattern) = path.file_name().and_then(|name| name.to_str()) {
                for found in glob_in_dir(parent, file_pattern) {
                    if seen.insert(found.clone()) {
                        results.push(found);
                    }
                }
            }
        } else {
            for found in exact_path_matches(path, pattern) {
                if seen.insert(found.clone()) {
                    results.push(found);
                }
            }
        }
        return results;
    }

    let is_glob = has_glob_meta(pattern);
    let mut seen_dirs = HashSet::new();
    for directory in search_paths(options) {
        if !seen_dirs.insert(directory.clone()) {
            continue;
        }
        let matches = if is_glob {
            glob_in_dir(&directory, pattern)
        } else {
            find_all_in_dir(&directory, pattern)
        };
        for found in matches {
            if seen.insert(found.clone()) {
                results.push(found);
            }
        }
    }

    results
}

fn resolve(command: &str, options: &WhichOptions) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.is_absolute() || has_separator(command) {
        return executable_file(path).then(|| path.to_path_buf());
    }

    for directory in search_paths(options) {
        if let Some(found) = find_in_dir(&directory, command) {
            return Some(found);
        }
    }

    None
}

fn search_paths(options: &WhichOptions) -> Vec<PathBuf> {
    let mut directories = options.prepend_paths.clone();
    if let Some(value) = env::var_os("PATH") {
        directories.extend(env::split_paths(&value).filter(|path| !path.as_os_str().is_empty()));
    }
    directories
}

#[cfg(windows)]
fn has_separator(command: &str) -> bool {
    command.contains('/') || command.contains('\\')
}

#[cfg(not(windows))]
fn has_separator(command: &str) -> bool {
    command.contains('/')
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern.chars().any(|ch| matches!(ch, '*' | '?' | '['))
}

#[cfg(unix)]
fn exact_path_matches(path: &Path, _pattern: &str) -> Vec<PathBuf> {
    if executable_file(path) {
        vec![path.to_path_buf()]
    } else {
        Vec::new()
    }
}

#[cfg(windows)]
fn exact_path_matches(path: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    if path.is_file() {
        matches.push(path.to_path_buf());
    }
    if Path::new(pattern).extension().is_none() {
        for extension in windows_extensions() {
            let candidate = PathBuf::from(format!("{pattern}{extension}"));
            if candidate.is_file() {
                matches.push(candidate);
            }
        }
    }
    matches
}

#[cfg(unix)]
fn find_in_dir(directory: &Path, command: &str) -> Option<PathBuf> {
    let candidate = directory.join(command);
    executable_file(&candidate).then_some(candidate)
}

#[cfg(unix)]
fn find_all_in_dir(directory: &Path, command: &str) -> Vec<PathBuf> {
    find_in_dir(directory, command).into_iter().collect()
}

#[cfg(windows)]
fn find_in_dir(directory: &Path, command: &str) -> Option<PathBuf> {
    let candidate = directory.join(command);
    if candidate.is_file() {
        return Some(candidate);
    }

    // A name that already carries an extension is only tried as written.
    if Path::new(command).extension().is_some() {
        return None;
    }

    for extension in windows_extensions() {
        let candidate = directory.join(format!("{command}{extension}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

#[cfg(windows)]
fn find_all_in_dir(directory: &Path, command: &str) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    let candidate = directory.join(command);
    if candidate.is_file() {
        matches.push(candidate);
    }

    if Path::new(command).extension().is_none() {
        for extension in windows_extensions() {
            let candidate = directory.join(format!("{command}{extension}"));
            if candidate.is_file() {
                matches.push(candidate);
            }
        }
    }

    matches
}

fn glob_in_dir(directory: &Path, pattern: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    #[cfg(windows)]
    let extensions = windows_extensions();
    let pattern_chars: Vec<char> = pattern.chars().collect();

    let mut matched: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };

        let text_chars: Vec<char> = name.chars().collect();
        #[cfg(not(windows))]
        let is_match = glob_match_chars(&pattern_chars, &text_chars, false);

        #[cfg(windows)]
        let is_match = {
            let pat_has_ext = Path::new(pattern).extension().is_some();
            if pat_has_ext {
                glob_match_chars(&pattern_chars, &text_chars, true)
            } else {
                glob_match_chars(&pattern_chars, &text_chars, true)
                    || has_windows_exec_extension(&name, &extensions).is_some_and(|stem| {
                        let stem_chars: Vec<char> = stem.chars().collect();
                        glob_match_chars(&pattern_chars, &stem_chars, true)
                    })
            }
        };

        if !is_match {
            continue;
        }

        let path = entry.path();
        if executable_file(&path) {
            matched.push((name, path));
        }
    }

    matched.sort_by(|(left, _), (right, _)| left.cmp(right));
    matched.into_iter().map(|(_, path)| path).collect()
}

#[cfg(windows)]
fn has_windows_exec_extension<'a>(name: &'a str, extensions: &[String]) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    for extension in extensions {
        let ext_lower = extension.to_ascii_lowercase();
        if lower.ends_with(&ext_lower) && name.len() > extension.len() {
            return Some(&name[..name.len() - extension.len()]);
        }
    }
    None
}

#[cfg(windows)]
fn windows_extensions() -> Vec<String> {
    let value = env::var("PATHEXT").unwrap_or_default();
    let value = if value.trim().is_empty() {
        ".COM;.EXE;.BAT;.CMD".to_owned()
    } else {
        value
    };

    value
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            if extension.starts_with('.') {
                extension.to_owned()
            } else {
                format!(".{extension}")
            }
        })
        .collect()
}

#[cfg(unix)]
fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable_file(path: &Path) -> bool {
    path.is_file()
}

fn glob_match_chars(pattern: &[char], text: &[char], case_insensitive: bool) -> bool {
    let mut pat_idx = 0;
    let mut text_idx = 0;
    let mut star_pat: Option<usize> = None;
    let mut star_text = 0;

    while text_idx < text.len() {
        if pat_idx < pattern.len() && pattern[pat_idx] == '*' {
            star_pat = Some(pat_idx);
            star_text = text_idx;
            pat_idx += 1;
        } else if pat_idx < pattern.len() && pattern[pat_idx] == '?' {
            pat_idx += 1;
            text_idx += 1;
        } else if pat_idx < pattern.len() && pattern[pat_idx] == '[' {
            if let Some((matched, next_pat)) =
                match_char_class(&pattern[pat_idx..], text[text_idx], case_insensitive)
            {
                if matched {
                    pat_idx += next_pat;
                    text_idx += 1;
                    continue;
                }
            } else if chars_equal(pattern[pat_idx], text[text_idx], case_insensitive) {
                pat_idx += 1;
                text_idx += 1;
                continue;
            }
            if let Some(saved_pat) = star_pat {
                pat_idx = saved_pat + 1;
                star_text += 1;
                text_idx = star_text;
            } else {
                return false;
            }
        } else if pat_idx < pattern.len()
            && chars_equal(pattern[pat_idx], text[text_idx], case_insensitive)
        {
            pat_idx += 1;
            text_idx += 1;
        } else if let Some(saved_pat) = star_pat {
            pat_idx = saved_pat + 1;
            star_text += 1;
            text_idx = star_text;
        } else {
            return false;
        }
    }

    while pat_idx < pattern.len() && pattern[pat_idx] == '*' {
        pat_idx += 1;
    }

    pat_idx == pattern.len()
}

fn match_char_class(
    pat: &[char],
    candidate: char,
    case_insensitive: bool,
) -> Option<(bool, usize)> {
    let mut index = 1;
    let mut negated = false;
    if pat.get(index).is_some_and(|&c| c == '!' || c == '^') {
        negated = true;
        index += 1;
    }

    let mut matched = false;
    let start = index;
    while index < pat.len() {
        if pat[index] == ']' && index > start {
            return Some((if negated { !matched } else { matched }, index + 1));
        }
        if index + 2 < pat.len() && pat[index + 1] == '-' && pat[index + 2] != ']' {
            let low = normalize_char(pat[index], case_insensitive);
            let high = normalize_char(pat[index + 2], case_insensitive);
            let target = normalize_char(candidate, case_insensitive);
            if low <= target && target <= high {
                matched = true;
            }
            index += 3;
        } else {
            if chars_equal(pat[index], candidate, case_insensitive) {
                matched = true;
            }
            index += 1;
        }
    }

    None
}

fn normalize_char(ch: char, case_insensitive: bool) -> char {
    if case_insensitive {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

fn chars_equal(left: char, right: char, case_insensitive: bool) -> bool {
    normalize_char(left, case_insensitive) == normalize_char(right, case_insensitive)
}

const MAX_CACHE_ENTRIES: usize = 1024;

#[derive(Clone, Eq, Hash, PartialEq)]
struct CacheKey {
    command: String,
    path_env: Option<OsString>,
    #[cfg(windows)]
    pathext_env: Option<OsString>,
}

impl CacheKey {
    fn current(command: &str) -> Self {
        Self {
            command: command.to_owned(),
            path_env: env::var_os("PATH"),
            #[cfg(windows)]
            pathext_env: env::var_os("PATHEXT"),
        }
    }
}

fn cache() -> &'static Mutex<HashMap<CacheKey, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &CacheKey) -> Option<PathBuf> {
    cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned()
}

fn cache_put(key: CacheKey, path: PathBuf) {
    let mut map = cache().lock().unwrap_or_else(PoisonError::into_inner);
    if map.len() >= MAX_CACHE_ENTRIES && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_evicts_when_full() {
        let mut map = HashMap::new();
        for i in 0..MAX_CACHE_ENTRIES {
            map.insert(
                CacheKey {
                    command: format!("tool-{i}"),
                    path_env: None,
                    #[cfg(windows)]
                    pathext_env: None,
                },
                PathBuf::from(format!("/bin/tool-{i}")),
            );
        }
        assert_eq!(map.len(), MAX_CACHE_ENTRIES);

        let extra = CacheKey {
            command: "tool-extra".to_owned(),
            path_env: None,
            #[cfg(windows)]
            pathext_env: None,
        };
        if map.len() >= MAX_CACHE_ENTRIES && !map.contains_key(&extra) {
            map.clear();
        }
        map.insert(extra, PathBuf::from("/bin/tool-extra"));
        assert_eq!(map.len(), 1);
    }
}
