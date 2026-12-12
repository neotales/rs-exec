//! Portable contracts for explicit and convenience executable resolution.
#[cfg(windows)]
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use neotales_exec::{
    Error, Executable, ResolveError, WhichOptions, find, register, register_if_absent,
    resolve_executable, which_all, which_first,
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let name = format!(
            "exec-resolver-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: impl AsRef<Path>) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, b"test").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn explicit_roots_cwd_and_candidates_do_not_fall_back() {
    let f = Fixture::new();
    let tool = f.file("bin/tool");
    let path = std::env::join_paths([Path::new("missing"), Path::new("bin")]).unwrap();
    let candidates = [PathBuf::from("absent"), PathBuf::from("tool")];
    assert_eq!(
        resolve_executable(&f.0, Some(&path), None, &candidates).unwrap(),
        tool
    );
    assert!(matches!(
        resolve_executable(&f.0, None, None, &[PathBuf::from("tool")]),
        Err(ResolveError::Missing)
    ));
    assert_eq!(
        resolve_executable(&f.0, None, None, &[PathBuf::from("./bin/tool")]).unwrap(),
        f.0.join("./bin/tool")
    );
    assert!(matches!(
        resolve_executable(Path::new("relative"), None, None, &candidates),
        Err(ResolveError::Io(_))
    ));
}

#[test]
fn cached_deleted_direct_path_is_revalidated() {
    let f = Fixture::new();
    let path = f.file("cache-tool");
    let name = path.to_str().unwrap();
    let options = WhichOptions::default().use_cache(true);
    assert_eq!(which_first(name, &options), Some(path.clone()));
    fs::remove_file(&path).unwrap();
    assert_eq!(which_first(name, &options), None);
}

#[test]
fn cached_relative_path_follows_changed_cwd() {
    const CHILD: &str = "EXEC_RESOLVER_CWD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let options = WhichOptions::default().use_cache(true);
        let first = std::env::current_dir().unwrap();
        assert_eq!(which_first("tool", &options), Some(first.join("bin/tool")));
        std::env::set_current_dir(first.parent().unwrap().join("second")).unwrap();
        let second = std::env::current_dir().unwrap();
        assert_eq!(which_first("tool", &options), Some(second.join("bin/tool")));
        return;
    }
    let f = Fixture::new();
    f.file("first/bin/tool");
    f.file("second/bin/tool");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("cached_relative_path_follows_changed_cwd")
        .env(CHILD, "1")
        .env("PATH", "bin")
        .current_dir(f.0.join("first"))
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn exact_direct_first_agrees_with_all() {
    let f = Fixture::new();
    let path = f.file("direct");
    let name = path.to_str().unwrap();
    let first = which_first(name, &WhichOptions::default());
    assert_eq!(which_all(name, None).first(), first.as_ref());
}

#[test]
fn registry_keeps_caller_registration_and_skips_unset_expansions() {
    let f = Fixture::new();
    let path = f.file("registered");
    let name = format!(
        "resolver_test_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let missing_var = format!(
        "EXEC_RESOLVER_UNSET_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    assert!(std::env::var_os(&missing_var).is_none());
    let candidate = format!("${{{missing_var}}}{}", path.to_str().unwrap());
    register(
        &name,
        Executable::new(&name)
            .linux(candidate.clone())
            .darwin(candidate.clone())
            .windows(candidate),
    );
    assert!(!register_if_absent(
        &name,
        Executable::new(&name).path(&path)
    ));
    assert!(matches!(find(&name, None), Err(Error::NotFound { .. })));
    register(&name, Executable::new(&name).path(&path));
    assert_eq!(find(&name, None).unwrap(), path);
}

#[test]
fn debug_and_error_format_do_not_echo_inputs() {
    let marker = "private-marker-test";
    let options = WhichOptions::default().prepend_path(marker);
    let executable = Executable::new(marker).path(marker);
    let err = ResolveError::Io(std::io::Error::other(marker));
    for output in [
        format!("{options:?}"),
        format!("{executable:?}"),
        format!("{err:?}"),
        err.to_string(),
    ] {
        assert!(!output.contains(marker));
    }
}

#[test]
fn oversized_glob_is_rejected() {
    let pattern = format!("{}*", "x".repeat(1024));
    assert_eq!(which_all(&pattern, None), Vec::<PathBuf>::new());
}

#[test]
fn glob_results_are_bounded_and_sorted() {
    let f = Fixture::new();
    for index in (0..1_030).rev() {
        f.file(format!("probe-{index:04}.exe"));
    }
    let pattern = f.0.join("probe-????.exe");
    let matched = which_all(pattern.to_str().unwrap(), None);
    assert_eq!(matched.len(), 1_024);
    assert!(matched.is_sorted());
}

#[cfg(unix)]
#[test]
fn distinguishes_denied_and_io_and_preserves_native_paths() {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let file = f.file("denied");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        resolve_executable(&f.0, None, None, std::slice::from_ref(&file)),
        Err(ResolveError::Denied)
    ));
    let name = format!("resolver_denied_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    register(&name, Executable::new(&name).path(&file));
    assert!(matches!(
        find(&name, None),
        Err(Error::Lookup(ResolveError::Denied))
    ));
    let invalid =
        f.0.join(std::ffi::OsString::from_vec(b"bad\0path".to_vec()));
    assert!(matches!(
        resolve_executable(&f.0, None, None, &[invalid]),
        Err(ResolveError::Io(_))
    ));
    let native = f.file(std::ffi::OsString::from_vec(b"native-\xff".to_vec()));
    register(&name, Executable::new(&name).path(&native));
    assert_eq!(find(&name, None).unwrap(), native);
}

#[cfg(windows)]
#[test]
fn windows_direct_suffixes_and_invalid_pathext() {
    let f = Fixture::new();
    let file = f.file("tool.EXE");
    let direct = f.0.join("tool");
    assert_eq!(
        resolve_executable(
            &f.0,
            None,
            Some(OsStr::new(".EXE")),
            std::slice::from_ref(&direct)
        )
        .unwrap(),
        file
    );
    assert!(matches!(
        resolve_executable(&f.0, None, Some(OsStr::new(".\\EXE;../EXE")), &[direct]),
        Err(ResolveError::Missing)
    ));
    let first = which_first(f.0.join("tool").to_str().unwrap(), &WhichOptions::default());
    let all = which_all(f.0.join("tool").to_str().unwrap(), None);
    assert_eq!(all.first(), first.as_ref());
}
