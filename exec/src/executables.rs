//! A registry of program names and the places their executables live.

use std::borrow::Cow;
use std::collections::HashMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::error::Error;
use crate::finder::{AmbientLookup, ResolveError, WhichOptions};

/// A program name and every place its executable may be found.
///
/// The registry is consulted by [`find`]. A runtime crate registers its tool once and callers look
/// it up by name; [`Executable::variable`] names the environment variable that overrides the
/// search, and the three candidate lists are per platform.
#[derive(Clone, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Executable {
    /// The name the executable is registered under.
    pub name: String,
    /// An explicit path checked before the platform lists.
    pub path: Option<PathBuf>,
    /// The environment variable that holds an explicit path, checked first.
    pub variable: String,
    /// Candidates tried on Windows.
    pub windows: Vec<String>,
    /// Candidates tried on Unix other than macOS, and after [`Executable::darwin`] on macOS.
    pub linux: Vec<String>,
    /// Candidates tried first on macOS.
    pub darwin: Vec<String>,
}

impl std::fmt::Debug for Executable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Executable { .. }")
    }
}

impl Executable {
    /// Create an empty executable definition.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
    /// Set the explicit executable path.
    #[must_use]
    pub fn path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }
    /// Set the environment override variable.
    #[must_use]
    pub fn variable(mut self, variable: impl Into<String>) -> Self {
        self.variable = variable.into();
        self
    }
    /// Add a Windows candidate.
    #[must_use]
    pub fn windows(mut self, candidate: impl Into<String>) -> Self {
        self.windows.push(candidate.into());
        self
    }
    /// Add a Linux candidate (also searched after macOS candidates).
    #[must_use]
    pub fn linux(mut self, candidate: impl Into<String>) -> Self {
        self.linux.push(candidate.into());
        self
    }
    /// Add a macOS candidate.
    #[must_use]
    pub fn darwin(mut self, candidate: impl Into<String>) -> Self {
        self.darwin.push(candidate.into());
        self
    }
}

/// Registers `executable` under `name`, replacing an earlier registration.
///
/// When [`Executable::variable`] is empty it is derived from `name` in screaming snake case. Every
/// runtime crate calls this on first use, so registering the same definition twice is harmless.
pub fn register(name: &str, mut executable: Executable) {
    if executable.variable.is_empty() {
        executable.variable = derived_variable(name);
    }
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(name.to_owned(), Arc::new(executable));
}

/// Register a definition only if no caller has already registered the name.
pub fn register_if_absent(name: impl Into<String>, mut executable: Executable) -> bool {
    let name = name.into();
    if executable.variable.is_empty() {
        executable.variable = derived_variable(&name);
    }
    let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if let std::collections::hash_map::Entry::Vacant(entry) = registry.entry(name) {
        entry.insert(Arc::new(executable));
        true
    } else {
        false
    }
}

/// Finds the executable registered as `name`.
///
/// The search order matches the reference implementation: the environment variable named by
/// [`Executable::variable`] (expanded), then [`Executable::path`], then the platform candidate
/// lists. macOS tries [`Executable::darwin`] and then [`Executable::linux`]. A candidate that
/// expands to an empty string or references an unset variable is skipped. `$VAR`, `${VAR}` and
/// `%VAR%` are expanded from the process environment in Unicode candidate text. Non-Unicode
/// explicit paths and override values are used literally, without lossy conversion.
///
/// # Errors
///
/// Returns [`Error::NotFound`] on a miss and [`Error::Lookup`] on denied access or lookup failure.
pub fn find(name: &str, options: Option<&WhichOptions>) -> Result<PathBuf, Error> {
    let default_options = WhichOptions::default();
    let options = options.unwrap_or(&default_options);
    let executable = lookup(name);
    let variable = executable.as_ref().map_or_else(
        || Cow::Owned(derived_variable(name)),
        |entry| Cow::Borrowed(entry.variable.as_str()),
    );
    let override_value = (!variable.is_empty())
        .then(|| env::var_os(variable.as_ref()))
        .flatten();
    let override_value = override_value.as_deref().and_then(expand);
    let explicit = executable
        .as_ref()
        .and_then(|entry| entry.path.as_deref())
        .map(|path| Cow::Borrowed(path.as_os_str()));
    let platform = executable
        .iter()
        .flat_map(|entry| candidates(entry))
        .filter_map(|candidate| expand(OsStr::new(candidate)));
    let lookup = AmbientLookup::new(options);
    let mut denied = false;
    for candidate in override_value.into_iter().chain(explicit).chain(platform) {
        if candidate.is_empty() {
            continue;
        }
        match lookup.find(Path::new(&*candidate)) {
            Ok(found) => return Ok(found),
            Err(ResolveError::Missing) => {}
            Err(ResolveError::Denied) => denied = true,
            Err(error) => return Err(Error::Lookup(error)),
        }
    }

    if denied {
        return Err(Error::Lookup(ResolveError::Denied));
    }
    Err(Error::NotFound {
        name: name.to_owned(),
    })
}

fn candidates(executable: &Executable) -> impl Iterator<Item = &String> {
    let windows = executable.windows.iter().filter(|_| cfg!(windows));
    let darwin = executable
        .darwin
        .iter()
        .filter(|_| cfg!(target_os = "macos"));
    let linux = executable.linux.iter().filter(|_| !cfg!(windows));
    windows.chain(darwin).chain(linux)
}

fn lookup(name: &str) -> Option<Arc<Executable>> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
        .cloned()
}

fn derived_variable(name: &str) -> String {
    let mut variable = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            variable.push(character.to_ascii_uppercase());
        } else if !variable.is_empty() && !variable.ends_with('_') {
            variable.push('_');
        }
    }
    variable
}

/// Expands `$VAR`, `${VAR}` and `%VAR%` from the process environment.
///
/// A name inside `${...}` may contain characters a `$VAR` name cannot, such as the parentheses in
/// `${ProgramFiles(x86)}`. An unset variable invalidates the entire candidate.
fn expand(input: &OsStr) -> Option<Cow<'_, OsStr>> {
    let Some(text) = input.to_str().filter(|text| text.contains(['$', '%'])) else {
        return Some(Cow::Borrowed(input));
    };
    let mut output = OsString::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(['$', '%']) {
        output.push(&rest[..index]);
        let marker = &rest[index..=index];
        rest = &rest[index + 1..];
        let variable = if marker == "$" {
            rest.strip_prefix('{')
                .and_then(|text| text.split_once('}'))
                .or_else(|| {
                    let length = rest
                        .bytes()
                        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                        .count();
                    (length > 0).then(|| rest.split_at(length))
                })
        } else {
            rest.split_once('%').filter(|(name, _)| !name.is_empty())
        };
        if let Some((name, remaining)) = variable {
            output.push(env::var_os(name)?);
            rest = remaining;
        } else {
            output.push(marker);
        }
    }
    output.push(rest);
    Some(Cow::Owned(output))
}

fn registry() -> &'static Mutex<HashMap<String, Arc<Executable>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<Executable>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}
