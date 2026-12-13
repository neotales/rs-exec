//! Executable lookup along `PATH`, with the executable bit checked on Unix.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

const MAX_GLOB_BYTES: usize = 1024;
const MAX_GLOB_VISITS: usize = 10_000;
const MAX_GLOB_RESULTS: usize = 1024;

#[derive(Default)]
struct Extensions {
    #[cfg(windows)]
    values: Vec<String>,
}

impl Extensions {
    fn from_value(value: Option<&OsStr>) -> Self {
        #[cfg(windows)]
        {
            Self {
                values: validated_extensions(value),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = value;
            Self {}
        }
    }

    fn variants<'a>(&'a self, base: &'a Path) -> impl Iterator<Item = std::borrow::Cow<'a, Path>> {
        let literal = std::iter::once(std::borrow::Cow::Borrowed(base));
        #[cfg(windows)]
        {
            literal.chain(
                self.values
                    .iter()
                    .filter(move |_| base.extension().is_none())
                    .map(move |suffix| {
                        let mut name = base.as_os_str().to_os_string();
                        name.push(suffix);
                        std::borrow::Cow::Owned(PathBuf::from(name))
                    }),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = self;
            literal
        }
    }
}

/// Failure to resolve an executable. Paths are deliberately omitted from diagnostics.
#[non_exhaustive]
pub enum ResolveError {
    /// No candidate exists.
    Missing,
    /// At least one candidate was inaccessible or was not executable.
    Denied,
    /// A filesystem or input error prevented resolution.
    Io(io::Error),
}

impl std::fmt::Debug for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("Missing"),
            Self::Denied => f.write_str("Denied"),
            Self::Io(error) => f.debug_tuple("Io").field(&error.kind()).finish(),
        }
    }
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "executable not found",
            Self::Denied => "executable access denied",
            Self::Io(_) => "executable lookup failed",
        })
    }
}

impl std::error::Error for ResolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Resolve candidates in order using only the supplied cwd, PATH and PATHEXT.
///
/// `cwd` must be absolute. An absent PATH searches no directories; empty PATH entries are
/// ignored. Relative search roots and direct paths are based on `cwd`. On Windows, a name
/// without an extension is tried as written first, then with each valid PATHEXT suffix;
/// absent or empty PATHEXT uses `.COM;.EXE;.BAT;.CMD`. Suffixes must be a dot followed by
/// one or more ASCII letters or digits; invalid suffixes are ignored.
/// Only `.exe` files are accepted on Windows; other existing kinds are denied to prevent
/// the Windows process launcher from substituting a different `.exe`. The returned path is
/// absolute but not canonicalized, and can still be replaced after lookup.
///
/// # Errors
///
/// Returns [`ResolveError::Missing`] on a miss, [`ResolveError::Denied`] when a candidate
/// is inaccessible or unsupported, and [`ResolveError::Io`] for other filesystem or input
/// errors. An existing unsupported Windows file prevents probing alternate suffixes or PATH
/// locations for that name; other I/O errors stop the search immediately.
pub fn resolve_executable(
    cwd: &Path,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    candidates: &[PathBuf],
) -> Result<PathBuf, ResolveError> {
    if !cwd.is_absolute() {
        return Err(ResolveError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "working directory must be absolute",
        )));
    }
    let extensions = Extensions::from_value(pathext);
    let mut denied = false;
    for candidate in candidates {
        let roots = path.into_iter().flat_map(env::split_paths);
        match resolve_candidate(Some(cwd), roots, &extensions, candidate) {
            Ok(found) => return Ok(found),
            Err(ResolveError::Missing) => {}
            Err(ResolveError::Denied) => denied = true,
            Err(error) => return Err(error),
        }
    }
    Err(if denied {
        ResolveError::Denied
    } else {
        ResolveError::Missing
    })
}

fn resolve_candidate(
    cwd: Option<&Path>,
    roots: impl Iterator<Item = PathBuf>,
    extensions: &Extensions,
    candidate: &Path,
) -> Result<PathBuf, ResolveError> {
    if candidate.as_os_str().is_empty() {
        return Err(ResolveError::Missing);
    }
    if ambiguous_path(candidate) {
        return Err(ResolveError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "drive-relative and rooted paths are unsupported",
        )));
    }
    let direct = candidate.is_absolute() || has_native_separator(candidate.as_os_str());
    let mut denied = false;
    let mut check = |base: &Path| -> Result<Option<PathBuf>, ResolveError> {
        for variant in extensions.variants(base) {
            match check_file(&variant) {
                Ok(FileCandidate::Executable) => return Ok(Some(variant.into_owned())),
                #[cfg(windows)]
                Ok(FileCandidate::Unsupported) => return Err(ResolveError::Denied),
                Ok(FileCandidate::Denied) => denied = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => denied = true,
                Err(error) => return Err(ResolveError::Io(error)),
            }
        }
        Ok(None)
    };
    if candidate.is_absolute() {
        if let Some(found) = check(candidate)? {
            return Ok(found);
        }
    } else if let Some(cwd) = cwd {
        if direct {
            if let Some(found) = check(&cwd.join(candidate))? {
                return Ok(found);
            }
        } else {
            for root in roots.filter(|root| !root.as_os_str().is_empty()) {
                if ambiguous_path(&root) {
                    return Err(ResolveError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "drive-relative and rooted paths are unsupported",
                    )));
                }
                let mut full = if root.is_absolute() {
                    root
                } else {
                    cwd.join(root)
                };
                full.push(candidate);
                if let Some(found) = check(&full)? {
                    return Ok(found);
                }
            }
        }
    }
    Err(if denied {
        ResolveError::Denied
    } else {
        ResolveError::Missing
    })
}

fn ambiguous_path(path: &Path) -> bool {
    cfg!(windows)
        && !path.is_absolute()
        && (path.has_root()
            || matches!(
                path.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
}

pub(crate) struct AmbientLookup<'a> {
    options: &'a WhichOptions,
    extensions: Extensions,
    cwd: OnceCell<PathBuf>,
    path: OnceCell<Option<OsString>>,
    #[cfg(windows)]
    pathext: Option<OsString>,
}

impl<'a> AmbientLookup<'a> {
    pub(crate) fn new(options: &'a WhichOptions) -> Self {
        #[cfg(windows)]
        let pathext = env::var_os("PATHEXT");
        #[cfg(windows)]
        let extensions = Extensions::from_value(pathext.as_deref());
        #[cfg(not(windows))]
        let extensions = Extensions::default();
        Self {
            options,
            extensions,
            cwd: OnceCell::new(),
            path: OnceCell::new(),
            #[cfg(windows)]
            pathext,
        }
    }

    pub(crate) fn find(&self, candidate: &Path) -> Result<PathBuf, ResolveError> {
        let direct = candidate.is_absolute() || has_native_separator(candidate.as_os_str());
        let path = if direct {
            None
        } else {
            self.path.get_or_init(|| env::var_os("PATH")).as_deref()
        };
        let cacheable = self.options.use_cache
            && self.options.prepend_paths.is_empty()
            && (candidate.is_absolute() || !direct)
            && path.is_none_or(|path| {
                env::split_paths(path).all(|root| root.is_absolute() || root.as_os_str().is_empty())
            });
        let key = cacheable.then(|| CacheKey {
            command: candidate.as_os_str().to_os_string(),
            path_env: path.map(OsStr::to_os_string),
            #[cfg(windows)]
            pathext_env: self.pathext.clone(),
        });
        if let Some(found) = key
            .as_ref()
            .and_then(cache_get)
            .filter(|path| executable_file(path))
        {
            return Ok(found);
        }
        let cwd = if candidate.is_absolute() {
            None
        } else if let Some(cwd) = self.cwd.get() {
            Some(cwd.as_path())
        } else {
            let cwd = env::current_dir().map_err(ResolveError::Io)?;
            Some(self.cwd.get_or_init(|| cwd).as_path())
        };
        let roots = self
            .options
            .prepend_paths
            .iter()
            .cloned()
            .chain(path.into_iter().flat_map(env::split_paths));
        let found = resolve_candidate(cwd, roots, &self.extensions, candidate)?;
        if let Some(key) = key {
            cache_put(key, found.clone());
        }
        Ok(found)
    }
}

fn has_native_separator(value: &OsStr) -> bool {
    value
        .as_encoded_bytes()
        .iter()
        .any(|&byte| byte == b'/' || (cfg!(windows) && byte == b'\\'))
}

enum FileCandidate {
    Executable,
    Denied,
    #[cfg(windows)]
    Unsupported,
}

fn check_file(path: &Path) -> io::Result<FileCandidate> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Ok(FileCandidate::Denied);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Ok(FileCandidate::Denied);
        }
    }
    // Match the literal suffix check used by Rust's Windows process launcher, not the
    // normalized Path::extension(), which can ignore trailing separators and dot components.
    #[cfg(windows)]
    if !path
        .as_os_str()
        .as_encoded_bytes()
        .last_chunk::<4>()
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".exe"))
    {
        return Ok(FileCandidate::Unsupported);
    }
    Ok(FileCandidate::Executable)
}

#[cfg(windows)]
fn validated_extensions(pathext: Option<&OsStr>) -> Vec<String> {
    let Some(value) = pathext.filter(|v| !v.is_empty()) else {
        return [".COM", ".EXE", ".BAT", ".CMD"]
            .into_iter()
            .map(str::to_owned)
            .collect();
    };
    value
        .to_str()
        .unwrap_or("")
        .split(';')
        .filter(|s| {
            s.starts_with('.') && s.len() > 1 && s[1..].bytes().all(|c| c.is_ascii_alphanumeric())
        })
        .map(str::to_owned)
        .collect()
}

/// Options that control an executable lookup.
#[derive(Clone, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct WhichOptions {
    /// Remember a resolved path for the next lookup of the same command.
    ///
    /// A miss is not remembered, so installing a tool makes it visible without a restart. The
    /// cache is not used with prepended or relative search roots. Cached hits are revalidated,
    /// but adding a higher-priority executable does not invalidate an existing hit; disable
    /// caching when immediate visibility of newly installed executables is required.
    pub use_cache: bool,
    /// Directories searched before `PATH`, in order.
    pub prepend_paths: Vec<PathBuf>,
}

impl std::fmt::Debug for WhichOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WhichOptions")
            .field("use_cache", &self.use_cache)
            .field("prepend_paths", &"[redacted]")
            .finish()
    }
}

impl WhichOptions {
    /// Set whether absolute PATH lookup results are cached.
    #[must_use]
    pub fn use_cache(mut self, enabled: bool) -> Self {
        self.use_cache = enabled;
        self
    }

    /// Search this directory before PATH.
    #[must_use]
    pub fn prepend_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.prepend_paths.push(path.into());
        self
    }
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
/// each directory is tried with `PATHEXT` (default `.COM;.EXE;.BAT;.CMD` when it is unset),
/// but only `.exe` paths can be returned.
///
/// An absolute path, or one containing a separator, is checked directly. Results are absolute.
#[must_use]
pub fn which_first(command: &str, options: &WhichOptions) -> Option<PathBuf> {
    AmbientLookup::new(options).find(Path::new(command)).ok()
}

/// Finds every executable on `PATH` (and any `prepend_paths`) matching `pattern`.
///
/// `pattern` may be an exact command name or a glob pattern using `*`, `?`, and `[...]` character
/// classes. An absolute path or a pattern containing a path separator searches only that parent
/// directory instead of `PATH`. Duplicate paths are omitted while preserving search order.
/// Glob searches are capped at 1,024 pattern bytes, 10,000 directory and entry visits, and
/// 1,024 results. An incomplete result is possible in large directories.
#[must_use]
pub fn which_all(pattern: &str, options: Option<&WhichOptions>) -> Vec<PathBuf> {
    if pattern.is_empty() {
        return Vec::new();
    }

    let default_options = WhichOptions::default();
    let options = options.unwrap_or(&default_options);
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let mut visits = MAX_GLOB_VISITS;
    let is_glob = has_glob_meta(pattern);
    if is_glob && pattern.len() > MAX_GLOB_BYTES {
        return results;
    }

    let path = Path::new(pattern);
    if ambiguous_path(path) {
        return results;
    }
    let extensions = AmbientLookup::new(options).extensions;
    if path.is_absolute() || has_native_separator(path.as_os_str()) {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else if let Ok(cwd) = env::current_dir() {
            cwd.join(path)
        } else {
            return results;
        };
        let path = absolute.as_path();
        if is_glob {
            let parent = path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if let Some(file_pattern) = path.file_name().and_then(|name| name.to_str()) {
                for found in glob_in_dir(
                    parent,
                    file_pattern,
                    &mut visits,
                    MAX_GLOB_RESULTS,
                    &extensions,
                ) {
                    if seen.insert(found.clone()) {
                        results.push(found);
                    }
                }
            }
        } else {
            for found in exact_path_matches(path, &extensions) {
                if seen.insert(found.clone()) {
                    results.push(found);
                }
            }
        }
        return results;
    }

    let Ok(cwd) = env::current_dir() else {
        return results;
    };
    let path_env = env::var_os("PATH");
    let mut seen_dirs = HashSet::new();
    for directory in search_paths(options, &cwd, path_env.as_deref()) {
        if !seen_dirs.insert(directory.clone()) {
            continue;
        }
        let matches = if is_glob {
            glob_in_dir(
                &directory,
                pattern,
                &mut visits,
                MAX_GLOB_RESULTS - results.len(),
                &extensions,
            )
        } else {
            exact_path_matches(&directory.join(pattern), &extensions)
        };
        for found in matches {
            if seen.insert(found.clone()) {
                results.push(found);
            }
        }
        if is_glob && (visits == 0 || results.len() >= MAX_GLOB_RESULTS) {
            break;
        }
    }

    results
}

fn search_paths<'a>(
    options: &'a WhichOptions,
    cwd: &'a Path,
    path: Option<&'a OsStr>,
) -> impl Iterator<Item = PathBuf> + 'a {
    options
        .prepend_paths
        .iter()
        .cloned()
        .chain(path.into_iter().flat_map(env::split_paths))
        .filter(|path| !path.as_os_str().is_empty() && !ambiguous_path(path))
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        })
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern.chars().any(|ch| matches!(ch, '*' | '?' | '['))
}

fn exact_path_matches(path: &Path, extensions: &Extensions) -> Vec<PathBuf> {
    extensions
        .variants(path)
        .filter(|candidate| executable_file(candidate))
        .map(std::borrow::Cow::into_owned)
        .collect()
}

fn glob_in_dir(
    directory: &Path,
    pattern: &str,
    visits: &mut usize,
    max_results: usize,
    extensions: &Extensions,
) -> Vec<PathBuf> {
    if *visits == 0 || max_results == 0 {
        return Vec::new();
    }
    *visits -= 1;
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    #[cfg(not(windows))]
    let _ = extensions;
    let pattern_chars: Vec<char> = pattern.chars().collect();

    let mut matched: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.take(*visits) {
        *visits -= 1;
        if matched.len() >= max_results {
            break;
        }
        let Ok(entry) = entry else { continue };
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
                    || has_windows_exec_extension(&name, &extensions.values).is_some_and(|stem| {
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

fn executable_file(path: &Path) -> bool {
    matches!(check_file(path), Ok(FileCandidate::Executable))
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
    command: OsString,
    path_env: Option<OsString>,
    #[cfg(windows)]
    pathext_env: Option<OsString>,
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
