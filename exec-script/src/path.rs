//! Script-environment `PATH` lookup and Windows Git/OpenSSH `PATH` ordering.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::runner::env_get;

#[cfg_attr(not(windows), allow(dead_code))]
const GIT_USR_BIN: &str = r"C:\Program Files\Git\usr\bin";

/// Resolves the first executable matching `command` using the script environment `env` and `cwd`.
pub(crate) fn resolve_in_env_path(
    command: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }

    let path = Path::new(command);
    if path.is_absolute() || has_separator(command) {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        return find_exact_path(&candidate, env);
    }

    let mut seen_dirs = HashSet::new();
    for dir in env_search_paths(env) {
        if !seen_dirs.insert(dir.clone()) {
            continue;
        }
        if let Some(found) = find_in_dir(&dir, command, env) {
            return Some(found);
        }
    }

    None
}

/// Resolves all executables matching `command` across the script `PATH` in search order.
pub(crate) fn resolve_all_in_env_path(
    command: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Vec<PathBuf> {
    if command.is_empty() {
        return Vec::new();
    }

    let path = Path::new(command);
    if path.is_absolute() || has_separator(command) {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        return find_exact_path(&candidate, env).into_iter().collect();
    }

    let mut results = Vec::new();
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();

    for dir in env_search_paths(env) {
        if !seen_dirs.insert(dir.clone()) {
            continue;
        }
        for found in find_all_in_dir(&dir, command, env) {
            if seen_files.insert(found.clone()) {
                results.push(found);
            }
        }
    }

    results
}

fn env_search_paths(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let Some(raw_path) = env_get(env, "PATH") else {
        return Vec::new();
    };
    if raw_path.is_empty() {
        return Vec::new();
    }
    std::env::split_paths(raw_path)
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

#[cfg(windows)]
fn has_separator(command: &str) -> bool {
    command.contains('/') || command.contains('\\')
}

#[cfg(not(windows))]
fn has_separator(command: &str) -> bool {
    command.contains('/')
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

#[cfg(not(windows))]
fn find_exact_path(path: &Path, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
    executable_file(path).then(|| path.to_path_buf())
}

#[cfg(windows)]
fn find_exact_path(path: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if executable_file(path) {
        return Some(path.to_path_buf());
    }
    if path.extension().is_none() {
        for ext in windows_extensions(env) {
            let candidate = PathBuf::from(format!("{}{ext}", path.display()));
            if executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn find_in_dir(dir: &Path, command: &str, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let candidate = dir.join(command);
    executable_file(&candidate).then_some(candidate)
}

#[cfg(windows)]
fn find_in_dir(dir: &Path, command: &str, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let candidate = dir.join(command);
    if executable_file(&candidate) {
        return Some(candidate);
    }
    if Path::new(command).extension().is_some() {
        return None;
    }
    for ext in windows_extensions(env) {
        let candidate = dir.join(format!("{command}{ext}"));
        if executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(windows))]
fn find_all_in_dir(dir: &Path, command: &str, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    find_in_dir(dir, command, env).into_iter().collect()
}

#[cfg(windows)]
fn find_all_in_dir(dir: &Path, command: &str, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    let candidate = dir.join(command);
    if executable_file(&candidate) {
        matches.push(candidate);
    }
    if Path::new(command).extension().is_none() {
        for ext in windows_extensions(env) {
            let candidate = dir.join(format!("{command}{ext}"));
            if executable_file(&candidate) {
                matches.push(candidate);
            }
        }
    }
    matches
}

#[cfg(windows)]
fn windows_extensions(env: &BTreeMap<String, String>) -> Vec<String> {
    let value = env_get(env, "PATHEXT").map_or("", String::as_str);
    let effective = if value.trim().is_empty() {
        ".COM;.EXE;.BAT;.CMD"
    } else {
        value
    };
    effective
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| {
            if ext.starts_with('.') {
                ext.to_owned()
            } else {
                format!(".{ext}")
            }
        })
        .collect()
}

/// On Windows, ensures `C:\Program Files\Git\usr\bin` is included in `env["PATH"]` when present
/// on disk, positioned after any OpenSSH installation directory so system OpenSSH takes precedence.
#[cfg(windows)]
pub(crate) fn augment_windows_env_path(env: &mut BTreeMap<String, String>) {
    if !Path::new(GIT_USR_BIN).is_dir() {
        return;
    }

    let system_openssh = find_system_openssh_dir(env);
    let path_key = env
        .keys()
        .find(|key| key.eq_ignore_ascii_case("PATH"))
        .cloned()
        .unwrap_or_else(|| "PATH".to_owned());

    let existing = env.get(&path_key).map(String::as_str).unwrap_or("");
    let entries = split_windows_path(existing);
    let updated = augment_windows_path_entries(entries, GIT_USR_BIN, system_openssh.as_deref());
    env.insert(path_key, join_windows_path(&updated));
}

#[cfg(windows)]
fn find_system_openssh_dir(env: &BTreeMap<String, String>) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let system_root = env_get(env, "SystemRoot")
        .filter(|value| !value.is_empty())
        .map_or(r"C:\Windows", String::as_str);
    candidates.push(PathBuf::from(system_root).join("System32").join("OpenSSH"));

    if let Some(program_files) = env_get(env, "ProgramFiles").filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(program_files).join("OpenSSH"));
        candidates.push(PathBuf::from(program_files).join("OpenSSH-Win64"));
    } else {
        candidates.push(PathBuf::from(r"C:\Program Files\OpenSSH"));
        candidates.push(PathBuf::from(r"C:\Program Files\OpenSSH-Win64"));
    }

    if let Some(pf86) = env_get(env, "ProgramFiles(x86)").filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(pf86).join("OpenSSH"));
    }

    candidates
        .into_iter()
        .find(|dir| dir.join("ssh.exe").is_file())
        .map(|dir| dir.to_string_lossy().into_owned())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn split_windows_path(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn join_windows_path(entries: &[String]) -> String {
    entries.join(";")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_windows_path(path: &str) -> String {
    let mut normalized: String = path
        .trim()
        .chars()
        .map(|ch| {
            if ch == '/' {
                '\\'
            } else {
                ch.to_ascii_lowercase()
            }
        })
        .collect();
    while normalized.ends_with('\\')
        && !(normalized.len() == 3 && normalized.as_bytes()[1] == b':')
        && normalized.len() > 1
    {
        normalized.pop();
    }
    normalized
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_paths_equal(left: &str, right: &str) -> bool {
    normalize_windows_path(left) == normalize_windows_path(right)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_openssh_entry(entry: &str) -> bool {
    entry.split(['\\', '/']).any(|segment| {
        segment.len() >= 7 && segment.as_bytes()[..7].eq_ignore_ascii_case(b"openssh")
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn augment_windows_path_entries(
    mut entries: Vec<String>,
    git_usr_bin: &str,
    system_openssh: Option<&str>,
) -> Vec<String> {
    let openssh_idx = entries.iter().rposition(|entry| is_openssh_entry(entry));
    let git_idx = entries
        .iter()
        .position(|entry| windows_paths_equal(entry, git_usr_bin));

    match (openssh_idx, git_idx) {
        (Some(ssh_idx), Some(g_idx)) => {
            if g_idx < ssh_idx {
                let git_entry = entries.remove(g_idx);
                // Removing `g_idx < ssh_idx` shifts `ssh_idx` to `ssh_idx - 1`, so `ssh_idx` is
                // now immediately after the OpenSSH entry.
                entries.insert(ssh_idx, git_entry);
            }
        }
        (Some(ssh_idx), None) => {
            entries.insert(ssh_idx + 1, git_usr_bin.to_owned());
        }
        (None, Some(g_idx)) => {
            if let Some(sys_ssh) = system_openssh {
                entries.insert(g_idx, sys_ssh.to_owned());
            }
        }
        (None, None) => {
            if let Some(sys_ssh) = system_openssh {
                entries.push(sys_ssh.to_owned());
            }
            entries.push(git_usr_bin.to_owned());
        }
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_inserts_git_after_existing_openssh() {
        let entries =
            split_windows_path(r"C:\Windows\System32;C:\Windows\System32\OpenSSH\;C:\bin");
        let out = augment_windows_path_entries(entries, GIT_USR_BIN, None);
        assert_eq!(
            out,
            vec![
                r"C:\Windows\System32",
                r"C:\Windows\System32\OpenSSH\",
                GIT_USR_BIN,
                r"C:\bin",
            ]
        );
    }

    #[test]
    fn windows_path_moves_git_after_openssh_when_ordered_before_it() {
        let entries = split_windows_path(
            r"C:\Program Files\Git\usr\bin\;C:\Windows\System32;C:\Windows\System32\OpenSSH",
        );
        let out = augment_windows_path_entries(entries, GIT_USR_BIN, None);
        assert_eq!(
            out,
            vec![
                r"C:\Windows\System32",
                r"C:\Windows\System32\OpenSSH",
                r"C:\Program Files\Git\usr\bin\",
            ]
        );
    }

    #[test]
    fn windows_path_keeps_git_when_already_after_openssh() {
        let entries = split_windows_path(
            r"C:\Windows\System32\OpenSSH;C:\tools;c:/program files/git/usr/bin",
        );
        let out = augment_windows_path_entries(entries, GIT_USR_BIN, None);
        assert_eq!(
            out,
            vec![
                r"C:\Windows\System32\OpenSSH",
                r"C:\tools",
                r"c:/program files/git/usr/bin",
            ]
        );
    }

    #[test]
    fn windows_path_adds_detected_system_openssh_before_git() {
        let sys_ssh = r"C:\Windows\System32\OpenSSH";
        let out_missing_both =
            augment_windows_path_entries(vec![r"C:\Tools".to_owned()], GIT_USR_BIN, Some(sys_ssh));
        assert_eq!(out_missing_both, vec![r"C:\Tools", sys_ssh, GIT_USR_BIN]);

        let out_git_present = augment_windows_path_entries(
            vec![r"C:\Tools".to_owned(), GIT_USR_BIN.to_owned()],
            GIT_USR_BIN,
            Some(sys_ssh),
        );
        assert_eq!(out_git_present, vec![r"C:\Tools", sys_ssh, GIT_USR_BIN]);
    }

    #[test]
    fn windows_path_appends_git_when_no_openssh_exists() {
        let entries = vec![r"C:\Windows\System32".to_owned()];
        let out = augment_windows_path_entries(entries, GIT_USR_BIN, None);
        assert_eq!(out, vec![r"C:\Windows\System32", GIT_USR_BIN]);
    }
}
