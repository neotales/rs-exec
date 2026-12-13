//! Language-neutral `.vrun` behavior contract shared with non-Rust runners.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use neotales_exec_script::{Runner, Script};

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "vrun-conformance-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn shared_vrun_conformance_fixtures() {
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/vrun_conformance.json")).unwrap();
    let root = scratch();

    for case in cases {
        if case["platform"] == "unix" && !cfg!(unix) {
            continue;
        }
        let name = case["name"].as_str().unwrap();
        let source = case["source"].as_str().unwrap();
        let cwd = root.join(name);
        fs::create_dir(&cwd).unwrap();
        if let Some(files) = case["files"].as_object() {
            for (file, contents) in files {
                let file = cwd.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, contents.as_str().unwrap()).unwrap();
            }
        }
        #[cfg(unix)]
        if let Some(executables) = case["executables"].as_array() {
            for file in executables {
                fs::set_permissions(
                    cwd.join(file.as_str().unwrap()),
                    fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
        }
        let mut runner = Runner::new().env_clear().current_dir(&cwd).env("PATH", "");
        if let Some(limit) = case["max_loop_iterations"].as_u64() {
            runner = runner.max_loop_iterations(usize::try_from(limit).unwrap());
        }
        if let Some(env) = case["env"].as_object() {
            for (key, value) in env {
                runner = runner.env(key, value.as_str().unwrap());
            }
        }
        if let Some(args) = case["args"].as_array() {
            for argument in args {
                runner = runner.arg(argument.as_str().unwrap());
            }
        }
        let parsed = Script::parse(source);
        if case["error"] == "Parse" {
            assert!(
                matches!(parsed, Err(neotales_exec_script::Error::Parse { .. })),
                "{name}"
            );
            continue;
        }
        let parsed = parsed.unwrap_or_else(|error| {
            panic!("{name}: parse failed: {error}");
        });
        let result = runner.output_parsed(&parsed);
        if let Some(expected) = case["error"].as_str() {
            use neotales_exec_script::Error;
            assert!(
                matches!(
                    (result, expected),
                    (Err(Error::Arithmetic(_)), "Arithmetic")
                        | (Err(Error::ReadOnlyVariable), "ReadOnlyVariable")
                        | (Err(Error::LoopLimit), "LoopLimit")
                ),
                "{name}: expected {expected}"
            );
            continue;
        }
        let output = result.unwrap_or_else(|error| panic!("{name}: execution failed: {error}"));
        assert_eq!(
            output.text(),
            case["stdout"].as_str().unwrap_or(""),
            "{name} stdout"
        );
        assert_eq!(
            output.error_text(),
            case["stderr"].as_str().unwrap_or(""),
            "{name} stderr"
        );
        assert_eq!(
            i64::from(output.code),
            case["status"].as_i64().unwrap_or(0),
            "{name} status"
        );
        if let Some(files) = case["expect_files"].as_object() {
            for (file, contents) in files {
                assert_eq!(
                    fs::read_to_string(cwd.join(file)).unwrap(),
                    contents.as_str().unwrap(),
                    "{name} {file}"
                );
            }
        }
    }

    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn path_shadowing_redirect_order_and_filesystem_builtins() {
    let root = scratch();
    let fake_bin = root.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let echo = fake_bin.join("echo");
    fs::write(&echo, "#!/bin/sh\nprintf 'shadow:%s\\n' \"$*\"\n").unwrap();
    fs::set_permissions(&echo, fs::Permissions::from_mode(0o755)).unwrap();

    let runner = Runner::new()
        .current_dir(&root)
        .env("PATH", fake_bin.to_string_lossy());
    let parsed = Script::parse(
        "echo builtin\nmkdir -p tree\nprintf first > out\nprintf second >> out\ncat out",
    )
    .unwrap();
    let output = runner.output_parsed(&parsed).unwrap();
    assert_eq!(output.text(), "shadow:builtin\nfirstsecond");

    let parsed = Script::parse("printf left > ordered 2>&1").unwrap();
    assert!(
        Runner::new()
            .current_dir(&root)
            .output_parsed(&parsed)
            .is_ok()
    );
    let parsed = Script::parse("printf right 2>&1 > ordered").unwrap();
    assert!(
        Runner::new()
            .current_dir(&root)
            .output_parsed(&parsed)
            .is_ok()
    );
    assert_eq!(fs::read_to_string(root.join("ordered")).unwrap(), "right");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn positional_specials_and_read_only_runtime_variables() {
    let root = scratch();
    let output = Runner::new()
        .env_clear()
        .current_dir(&root)
        .args(["one", "two"])
        .output("printf '<%s>\\n' \"$@\"\necho $#\nshift\necho \"$1\"\n")
        .unwrap();
    assert_eq!(output.text(), "<one>\n<two>\n2\ntwo\n");
    let output = Runner::new()
        .current_dir(&root)
        .output("VAEL_OS=value")
        .unwrap_err();
    assert!(matches!(
        output,
        neotales_exec_script::Error::ReadOnlyVariable
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn loop_budget_is_shared_and_deadlines_are_enforced() {
    let root = scratch();
    let parsed = Script::parse("i=0\nwhile true { i=$(($i + 1)) }").unwrap();
    let err = Runner::new()
        .current_dir(&root)
        .max_loop_iterations(3)
        .output_parsed(&parsed)
        .unwrap_err();
    assert!(matches!(err, neotales_exec_script::Error::LoopLimit));

    let parsed = Script::parse("try { sleep 5 } catch { true }").unwrap();
    let err = Runner::new()
        .env_clear()
        .current_dir(&root)
        .timeout(Duration::from_millis(20))
        .output_parsed(&parsed)
        .unwrap_err();
    assert!(matches!(err, neotales_exec_script::Error::Timeout));
    fs::remove_dir_all(root).unwrap();
}
