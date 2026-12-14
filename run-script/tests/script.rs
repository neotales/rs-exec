//! The argument vectors each runtime builds.

use neotales_exec::{Command, which};
use neotales_run_script::{
    awk, bash, brush, bun, cmd, dart, deno, dotnet, elixir, fish, golang, groovy, julia, lua, node,
    nushell, perl, php, powershell, pwsh, python, r, racket, ruby, sh, tcl, uv, zsh,
};

fn args(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn bash_inline_puts_script_after_dash_c() {
    let command = bash::inline("echo hi", []).unwrap();

    assert!(command.get_program().to_string_lossy().contains("bash"));
    assert_eq!(
        args(&command),
        [
            "--noprofile",
            "--norc",
            "-eo",
            "pipefail",
            "-c",
            "echo hi",
            "bash"
        ]
    );
}

#[test]
fn bash_script_treats_one_sh_line_as_a_file() {
    let command = bash::script("  script.sh  ", ["one"]).unwrap();

    assert_eq!(args(&command)[4], "script.sh");
    assert_eq!(args(&command)[5], "one");
}

#[test]
fn brush_builds_expected_argument_shapes() {
    let command = brush::inline("echo hi", ["first"]).unwrap();
    assert!(command.get_program().to_string_lossy().contains("brush"));
    assert_eq!(
        args(&command),
        [
            "--noprofile",
            "--norc",
            "-e",
            "-o",
            "pipefail",
            "-c",
            "echo hi",
            "brush",
            "first"
        ]
    );

    assert_eq!(
        args(&brush::file("build.sh", ["one"]).unwrap()),
        [
            "--noprofile",
            "--norc",
            "-e",
            "-o",
            "pipefail",
            "build.sh",
            "one"
        ]
    );
    assert_eq!(
        args(&brush::script("setup.bash", []).unwrap()),
        [
            "--noprofile",
            "--norc",
            "-e",
            "-o",
            "pipefail",
            "setup.bash"
        ]
    );
    assert_eq!(
        args(&brush::inline_with_shell_args("echo hi", ["-e"], ["x"]).unwrap()),
        ["-e", "-c", "echo hi", "brush", "x"]
    );
    assert_eq!(
        args(&brush::file_with_shell_args("a.sh", [], ["x"]).unwrap()),
        ["a.sh", "x"]
    );
}

#[test]
fn brush_inline_executes_when_brush_exists() {
    if which("brush").is_none() {
        return;
    }

    let output = brush::inline("echo \"$1\"", ["hello"])
        .unwrap()
        .output()
        .expect("brush");
    assert_eq!(output.text().trim(), "hello");
}

#[test]
fn sh_inline_passes_dash_c() {
    let command = sh::inline("echo hi", []).unwrap();

    assert_eq!(args(&command), ["-e", "-c", "echo hi", "sh"]);
}

#[test]
fn node_script_chooses_file_or_inline() {
    let file = node::script("app.js", ["--x"]).unwrap();
    assert_eq!(args(&file), ["app.js", "--x"]);
    assert!(file.get_program().to_string_lossy().contains("node"));

    let inline = node::script("console.log(1)", []).unwrap();
    assert_eq!(args(&inline), ["-e", "console.log(1)", "--"]);
}

#[test]
fn node_inline_passes_option_looking_arguments_as_data() {
    let output = node::inline(
        "console.log(JSON.stringify(process.argv.slice(1)))",
        ["-n", ""],
    )
    .unwrap()
    .output()
    .expect("run node");
    assert_eq!(output.text().trim(), r#"["-n",""]"#);
}

#[test]
fn bun_and_ruby_keep_option_looking_inline_arguments() {
    if which("bun").is_some() {
        let output = bun::inline(
            "console.log(JSON.stringify(process.argv.slice(1)))",
            ["-n", ""],
        )
        .unwrap()
        .output()
        .unwrap();
        assert_eq!(output.text().trim(), r#"["-n",""]"#);
    }
    if which("ruby").is_some() {
        let output = ruby::inline("puts ARGV.inspect", ["-n", ""])
            .unwrap()
            .output()
            .unwrap();
        assert_eq!(output.text().trim(), r#"["-n", ""]"#);
    }
}

#[test]
fn bun_script_chooses_file_or_inline() {
    assert_eq!(args(&bun::script("app.ts", []).unwrap()), ["app.ts"]);
    assert_eq!(
        args(&bun::script("console.log(1)", []).unwrap()),
        ["-e", "console.log(1)", "--"]
    );
}

#[test]
fn cmd_file_runs_through_dash_c() {
    let command = cmd::file("a.bat", []).unwrap();

    assert_eq!(args(&command), ["/d", "/c", "a.bat"]);
    assert!(cmd::file("a.bat", ["& echo injected"]).is_err());
    assert!(cmd::file("a & b.bat", []).is_err());
    assert!(cmd::inline("echo ok", ["data"]).is_err());
    assert!(cmd::inline("echo one\necho two", []).is_err());
}

#[test]
fn golang_file_runs_the_file() {
    let command = golang::file("main.go", []).unwrap();

    assert_eq!(args(&command), ["run", "main.go"]);
    assert!(golang::file("module", []).is_err());
    assert!(golang::file("scheme:///main.go", []).is_err());
    assert!(golang::file("-main.go", []).is_err());
    assert!(golang::file("main.go", ["other.go", "argument"]).is_err());
    assert!(golang::inline("package main", ["other.go"]).is_err());
    assert_eq!(
        args(&golang::file("-directory/main.go", ["--flag", "other.go"]).unwrap()),
        [
            "run",
            &format!(".{}-directory/main.go", std::path::MAIN_SEPARATOR),
            "--flag",
            "other.go"
        ]
    );
}

#[test]
fn golang_inline_writes_a_temporary_file() {
    let command = golang::inline("package main", []).expect("inline Go");

    let temp = command.temp_file().expect("temp file");
    #[cfg(unix)]
    assert!(temp.starts_with(std::env::var_os("HOME").unwrap()));
    assert!(temp.to_string_lossy().ends_with(".go"));
    assert_eq!(
        args(&command),
        vec!["run".to_owned(), temp.to_string_lossy().into_owned()]
    );
}

#[test]
fn inline_scripts_use_distinct_private_files() {
    let go = golang::inline("same source", []).expect("inline Go");
    let other = golang::script("same source", []).expect("Go script");
    let cs = dotnet::script("same source", []).expect(".NET script");
    let paths = [
        go.temp_file().unwrap(),
        other.temp_file().unwrap(),
        cs.temp_file().unwrap(),
    ];
    assert_ne!(paths[0], paths[1]);
    assert_ne!(paths[1].parent(), paths[0].parent());
    for path in paths {
        assert_eq!(std::fs::read(path).unwrap(), b"same source");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
    }
}

#[test]
fn private_script_and_directory_are_removed_on_drop() {
    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let directory = path.parent().unwrap().to_owned();
    assert!(path.is_file());
    drop(command);
    assert!(!path.exists());
    assert!(!directory.exists());
}

#[test]
fn private_files_are_removed_for_every_materializing_runtime() {
    macro_rules! check {
        ($($runtime:ident),+ $(,)?) => {$(
            let command = $runtime::inline("example", []).unwrap();
            let path = command.temp_file().unwrap().to_owned();
            let directory = path.parent().unwrap().to_owned();
            assert!(path.is_file(), stringify!($runtime));
            drop(command);
            assert!(!path.exists(), stringify!($runtime));
            assert!(!directory.exists(), stringify!($runtime));
        )+};
    }
    check!(
        dart, dotnet, fish, golang, lua, nushell, php, powershell, pwsh, r, tcl, uv
    );
}

#[test]
fn private_file_can_be_explicitly_persisted() {
    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let directory = path.parent().unwrap().to_owned();
    drop(command.persist_temp_file());
    assert!(path.is_file());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn private_file_is_removed_on_spawn_failure() {
    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let directory = path.parent().unwrap().to_owned();
    let missing = directory.join("no-such-directory");
    assert!(command.current_dir(missing).output().is_err());
    assert!(!path.exists());
    assert!(!directory.exists());
}

#[test]
fn owned_temp_file_rejects_raw_spawn_and_cleans_up() {
    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    assert!(matches!(
        command.spawn(),
        Err(neotales_exec::Error::OwnedTempFile)
    ));
    assert!(!path.exists());
    assert!(!path.parent().unwrap().exists());
}

#[test]
fn timeout_and_partial_spawn_remove_owned_temp_files() {
    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let result = command.timeout(std::time::Duration::ZERO).status();
    assert!(matches!(result, Err(neotales_exec::Error::TimedOut { .. })));
    assert!(!path.parent().unwrap().exists());

    let command = golang::inline("package main", []).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let result = Command::new("neotales-no-such-runtime-5855")
        .pipe(command)
        .output();
    assert!(matches!(result, Err(neotales_exec::Error::Spawn { .. })));
    assert!(!path.parent().unwrap().exists());
}

#[test]
fn supervised_tcl_execution_reads_and_removes_the_file() {
    if neotales_exec::which("tclsh").is_none() && neotales_exec::find("tclsh", None).is_err() {
        eprintln!("tclsh unavailable; native argument round-trip not run");
        return;
    }
    let command = tcl::inline("puts [list {*}$argv]", ["--literal", "", "spaced text"]).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let out = command.output().unwrap();
    out.to_error().unwrap();
    assert_eq!(out.text().trim(), "--literal {} {spaced text}");
    assert!(!path.parent().unwrap().exists());
}

#[cfg(windows)]
#[test]
fn powershell_file_receives_data_without_evaluating_it() {
    let command = powershell::inline_with_shell_args(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Write-Output ('<' + ($args -join '|') + '>')",
        ["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass"],
        ["a b", "$(1 + 1); literal", "résumé"],
    ).unwrap();
    let path = command.temp_file().unwrap().to_owned();
    let out = command.output().unwrap();
    out.to_error().unwrap();
    assert_eq!(out.text().trim(), "<a b|$(1 + 1); literal|résumé>");
    assert!(!path.parent().unwrap().exists());
}

#[test]
fn option_looking_script_paths_are_not_runtime_flags() {
    macro_rules! check {
        ($($runtime:ident),+ $(,)?) => {$(
            let command = $runtime::file("-script.go", []).unwrap();
            let expected = format!(".{}-script.go", std::path::MAIN_SEPARATOR);
            assert!(command.get_args().any(|arg| arg == expected.as_str()), stringify!($runtime));
        )+};
    }
    check!(
        awk, bash, brush, bun, dart, deno, dotnet, elixir, fish, groovy, julia, lua, node, nushell,
        perl, php, powershell, pwsh, python, r, racket, ruby, sh, tcl, uv, zsh
    );
    let cmd = cmd::file("-script.cmd", []).unwrap();
    assert!(
        cmd.get_args()
            .any(|arg| arg == format!(".{}-script.cmd", std::path::MAIN_SEPARATOR).as_str())
    );
}

#[test]
fn dotnet_file_separates_program_arguments() {
    let command = dotnet::file("app.cs", ["a"]).unwrap();

    assert_eq!(args(&command), ["run", "--file", "app.cs", "--", "a"]);
    assert_eq!(
        args(&dotnet::file("app.cs", []).unwrap()),
        ["run", "--file", "app.cs"]
    );
    assert_eq!(
        args(&dotnet::file("lib.dll", ["a"]).unwrap()),
        ["lib.dll", "a"]
    );
    assert_eq!(
        args(&dotnet::file("app.csproj", []).unwrap()),
        ["run", "--project", "app.csproj"]
    );
}

#[cfg(unix)]
#[test]
fn dotnet_inline_preserves_non_unicode_file_path() {
    use std::os::unix::ffi::OsStringExt;

    let native = std::path::PathBuf::from(std::ffi::OsString::from_vec(b"native-\xff.cs".to_vec()));
    let command = dotnet::file(&native, ["--flag"]).unwrap();
    assert_eq!(command.get_args().nth(2), Some(native.as_os_str()));

    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::fs::DirBuilderExt;

        if std::env::var_os("RUN_SCRIPT_NONUNICODE_CHILD").is_some() {
            let command = dotnet::inline("System.Console.WriteLine(1);", []).unwrap();
            assert_eq!(
                command.get_args().nth(2),
                command.temp_file().map(std::path::Path::as_os_str)
            );
            return;
        }
        let mut name = format!("nonunicode-{}-", std::process::id()).into_bytes();
        name.push(0xff);
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(std::ffi::OsString::from_vec(name));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("dotnet_inline_preserves_non_unicode_file_path")
            .env("HOME", &home)
            .env("RUN_SCRIPT_NONUNICODE_CHILD", "1")
            .status()
            .unwrap();
        std::fs::remove_dir_all(home).unwrap();
        assert!(result.success());
    }
}

#[test]
fn powershell_and_pwsh_share_the_shape() {
    let expected = ["-NoLogo", "-NoProfile", "-File", "a.ps1"];
    assert_eq!(args(&powershell::file("a.ps1", []).unwrap()), expected);
    assert_eq!(args(&pwsh::file("a.ps1", []).unwrap()), expected);
    assert_eq!(
        args(&pwsh::file_with_shell_args("a.ps1", ["-ExecutionPolicy", "Bypass"], []).unwrap()),
        ["-ExecutionPolicy", "Bypass", "-File", "a.ps1"]
    );
    let command = pwsh::script("Write-Output hi", []).unwrap();
    let path = command.temp_file().unwrap();
    let actual = args(&command);
    assert_eq!(&actual[..3], ["-NoLogo", "-NoProfile", "-File"]);
    assert_eq!(std::fs::read(path).unwrap(), b"Write-Output hi");
}

#[test]
fn bash_inline_passes_the_first_argument_as_dollar_one() {
    if which("bash").is_none() && !std::path::Path::new("/bin/bash").exists() {
        return;
    }

    let output = bash::inline("echo \"$1\"", ["hello"])
        .unwrap()
        .output()
        .expect("bash");
    assert_eq!(output.text().trim(), "hello");
}

#[test]
fn sh_inline_passes_the_first_argument_as_dollar_one() {
    if which("sh").is_none() && !std::path::Path::new("/bin/sh").exists() {
        return;
    }

    let output = sh::inline("echo \"$1\"", ["hello"])
        .unwrap()
        .output()
        .expect("sh");
    assert_eq!(output.text().trim(), "hello");
}

#[test]
fn bash_inline_executes_when_bash_exists() {
    if which("bash").is_none() && !std::path::Path::new("/bin/bash").exists() {
        return;
    }

    let output = bash::inline("echo hi", []).unwrap().output().expect("bash");
    assert_eq!(output.text().trim(), "hi");
}

#[test]
fn sh_inline_executes_when_sh_exists() {
    if which("sh").is_none() && !std::path::Path::new("/bin/sh").exists() {
        return;
    }

    let output = sh::inline("echo hi", []).unwrap().output().expect("sh");
    assert_eq!(output.text().trim(), "hi");
}

#[test]
fn deno_file_and_inline_require_permission_opt_in() {
    assert_eq!(
        args(&deno::file("app.ts", ["--x"]).unwrap()),
        ["run", "app.ts", "--x"]
    );
    let inline = deno::inline("console.log(1)", ["data"]).unwrap();
    let inline_args = args(&inline);
    assert_eq!(inline_args[0], "run");
    assert_eq!(inline_args[2], "data");
    assert!(!inline_args.iter().any(|arg| arg == "-A" || arg == "eval"));
    assert_eq!(
        std::fs::read_to_string(inline.temp_file().unwrap()).unwrap(),
        "console.log(1)"
    );
    assert_eq!(
        args(&deno::script("app.ts", []).unwrap()),
        ["run", "app.ts"]
    );
    assert_eq!(
        args(&deno::file_with_shell_args("app.ts", ["run", "-A"], []).unwrap()),
        ["run", "-A", "app.ts"]
    );
}

#[test]
fn python_passes_arguments_after_dash_c() {
    assert_eq!(
        args(&python::inline("print(1)", ["a"]).unwrap()),
        ["-c", "print(1)", "a"]
    );
    assert_eq!(args(&python::script("app.py", []).unwrap()), ["app.py"]);
    let program = python::file("app.py", [])
        .unwrap()
        .get_program()
        .to_string_lossy()
        .to_ascii_lowercase();
    assert!(
        program.contains("python") || program.ends_with("py.exe") || program == "py",
        "unexpected python program: {program}"
    );
}

#[test]
fn ruby_passes_arguments_after_dash_e() {
    assert_eq!(
        args(&ruby::inline("puts 1", ["a"]).unwrap()),
        ["-e", "puts 1", "--", "a"]
    );
    assert_eq!(args(&ruby::file("a.rb", []).unwrap()), ["a.rb"]);
}

#[test]
fn perl_separates_arguments_with_a_double_dash() {
    assert_eq!(
        args(&perl::inline("print 1", ["-n"]).unwrap()),
        ["-e", "print 1", "--", "-n"]
    );
    assert_eq!(
        args(&perl::inline("print 1", []).unwrap()),
        ["-e", "print 1", "--"]
    );
    assert_eq!(args(&perl::script("a.pl", []).unwrap()), ["a.pl"]);
}

#[test]
fn uv_runs_files_and_writes_inline_source() {
    assert_eq!(
        args(&uv::file("app.py", ["a"]).unwrap()),
        ["run", "app.py", "a"]
    );

    let command = uv::inline("print(1)\n", []).expect("inline uv");
    let arguments = args(&command);
    assert_eq!(arguments[0], "run");
    assert!(command.temp_file().is_some());
}

#[test]
fn php_runs_files_and_writes_inline_source() {
    assert_eq!(
        args(&php::file("a.php", ["--version", "--"]).unwrap()),
        ["-f", "a.php", "--", "--version", "--"]
    );

    let command = php::inline("<?php echo 1;", []).expect("inline php");
    let temp = command.temp_file().expect("temp file");
    assert_eq!(args(&command), ["-f", temp.to_str().unwrap(), "--"]);
}

#[test]
fn php_inline_adds_the_opening_tag_once() {
    let command = php::inline("echo 1;", []).expect("inline php");
    let temp = command.temp_file().expect("temp file");
    let stored = std::fs::read_to_string(temp).expect("read the temp file");
    assert!(stored.starts_with("<?php\n"));
    assert!(stored.contains("echo 1;"));
    assert_eq!(stored.matches("<?php").count(), 1);

    let command = php::inline(" \n<?php echo 1;", []).expect("inline php");
    let temp = command.temp_file().expect("temp file");
    let stored = std::fs::read_to_string(temp).expect("read the temp file");
    assert!(stored.starts_with("<?php"));
    assert_eq!(stored.matches("<?php").count(), 1);

    let command = php::inline("<?php echo 1;", []).expect("inline php");
    let temp = command.temp_file().expect("temp file");
    let stored = std::fs::read_to_string(temp).expect("read the temp file");
    assert_eq!(stored, "<?php echo 1;");

    let trailing = " \n<?php echo 1; ?>  ";
    let command = php::inline(trailing, []).expect("inline php");
    let temp = command.temp_file().expect("temp file");
    let stored = std::fs::read_to_string(temp).expect("read the temp file");
    assert_eq!(stored, "<?php echo 1; ?>  ");
}

#[test]
fn fish_runs_files() {
    assert_eq!(args(&fish::file("a.fish", ["1"]).unwrap()), ["a.fish", "1"]);
    assert!(fish::inline("echo 1", []).is_ok());
}

#[test]
fn nushell_runs_files_through_nu() {
    let command = nushell::file("a.nu", ["1"]).unwrap();

    assert_eq!(args(&command), ["a.nu", "1"]);
    assert!(command.get_program().to_string_lossy().contains("nu"));
    assert!(nushell::script("print 1", []).is_ok());
}

#[test]
fn zsh_puts_the_script_after_dash_c_and_a_placeholder() {
    let command = zsh::inline("echo $1", ["hi"]).unwrap();
    let arguments = args(&command);

    assert_eq!(
        &arguments[arguments.len() - 4..],
        ["-c", "echo $1", "zsh", "hi"]
    );

    let file = zsh::file("a.zsh", ["1"]).unwrap();
    assert_eq!(
        args(&file),
        ["--no-rcs", "-e", "-o", "pipefail", "a.zsh", "1"]
    );
}

#[test]
fn lua_uses_a_file_for_inline_arguments() {
    let command = lua::inline("print(1)", ["a"]).unwrap();
    assert_eq!(command.get_args().nth(1).unwrap(), "a");
    assert_eq!(
        std::fs::read(command.temp_file().unwrap()).unwrap(),
        b"print(1)"
    );
    assert_eq!(args(&lua::file("a.lua", []).unwrap()), ["a.lua"]);
}

#[test]
fn r_runs_through_rscript_and_writes_inline_source() {
    let command = r::file("a.R", ["1"]).unwrap();
    assert_eq!(args(&command), ["a.R", "1"]);
    assert!(command.get_program().to_string_lossy().contains("Rscript"));

    let command = r::inline("print(1)\n", []).expect("inline R");
    assert!(command.temp_file().is_some());
    assert!(command.get_program().to_string_lossy().contains("Rscript"));
}

#[test]
fn julia_separates_arguments_with_a_double_dash() {
    assert_eq!(
        args(&julia::inline("println(1)", ["--help"]).unwrap()),
        ["-e", "println(1)", "--", "--help"]
    );
    assert_eq!(args(&julia::script("a.jl", []).unwrap()), ["a.jl"]);
}

#[test]
fn elixir_separates_arguments_with_a_double_dash() {
    assert_eq!(
        args(&elixir::inline("IO.puts(1)", []).unwrap()),
        ["-e", "IO.puts(1)", "--"]
    );
}

#[test]
fn awk_uses_f_for_a_file_and_a_positional_program() {
    assert_eq!(
        args(&awk::file("a.awk", ["in.txt"]).unwrap()),
        ["-f", "a.awk", "--", "in.txt"]
    );
    assert_eq!(
        args(&awk::inline("BEGIN { }", ["in.txt"]).unwrap()),
        ["--", "BEGIN { }", "in.txt"]
    );
}

#[test]
fn dart_runs_files_and_writes_inline_source() {
    assert_eq!(
        args(&dart::file("a.dart", ["1"]).unwrap()),
        ["run", "a.dart", "1"]
    );

    let command = dart::inline("void main() {}\n", []).expect("inline Dart");
    let arguments = args(&command);
    assert_eq!(arguments[0], "run");
    assert!(command.temp_file().is_some());
}

#[test]
fn tcl_runs_through_tclsh() {
    let command = tcl::file("a.tcl", ["1"]).unwrap();

    assert_eq!(args(&command), ["a.tcl", "1"]);
    assert!(command.get_program().to_string_lossy().contains("tclsh"));
    assert!(tcl::inline("puts 1", []).is_ok());
}

#[test]
fn groovy_separates_arguments_with_a_double_dash() {
    assert_eq!(
        args(&groovy::inline("println 1", ["-h"]).unwrap()),
        ["-e", "println 1", "--", "-h"]
    );
}

#[test]
fn racket_separates_arguments_with_a_double_dash() {
    assert_eq!(
        args(&racket::inline("(+ 1 1)", ["--help"]).unwrap()),
        ["-e", "(+ 1 1)", "--", "--help"]
    );
}

#[test]
fn bash_inline_with_shell_args_drops_the_default_prefix() {
    let command = bash::inline_with_shell_args("echo hi", ["-e"], ["x"]).unwrap();
    let arguments = args(&command);

    assert_eq!(arguments, ["-e", "-c", "echo hi", "bash", "x"]);
    assert!(!arguments.iter().any(|argument| argument == "--noprofile"));
}

#[test]
fn bash_file_with_shell_args_appends_the_path_and_arguments() {
    let command = bash::file_with_shell_args("a.sh", [], ["x"]).unwrap();

    assert_eq!(args(&command), ["a.sh", "x"]);
}

#[test]
fn deno_file_with_shell_args_replaces_run_and_allow() {
    let command = deno::file_with_shell_args("app.ts", ["run"], ["--x"]).unwrap();
    let arguments = args(&command);

    assert_eq!(arguments, ["run", "app.ts", "--x"]);
    assert!(!arguments.iter().any(|argument| argument == "-A"));
}

#[test]
fn deno_allow_all_helpers_include_run_and_dash_a() {
    assert_eq!(
        args(&deno::file_allow_all("app.ts", ["--x", "y"]).unwrap()),
        ["run", "-A", "app.ts", "--x", "y"]
    );

    let inline = deno::inline_allow_all("console.log(1)", ["data"]).unwrap();
    let inline_args = args(&inline);
    assert_eq!(inline_args[..2], ["run", "-A"]);
    assert_eq!(
        inline_args[2],
        inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(inline_args[3], "data");
    assert_eq!(inline_args.len(), 4);

    assert_eq!(
        args(&deno::script_allow_all("app.ts", ["--x"]).unwrap()),
        ["run", "-A", "app.ts", "--x"]
    );

    let script_inline = deno::script_allow_all("console.log(1)", ["data"]).unwrap();
    let script_args = args(&script_inline);
    assert_eq!(script_args[..2], ["run", "-A"]);
    assert_eq!(
        script_args[2],
        script_inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(script_args[3], "data");
    assert_eq!(script_args.len(), 4);
}

#[test]
fn deno_defaults_do_not_pass_dash_a() {
    for arguments in [
        args(&deno::file("app.ts", ["--x"]).unwrap()),
        args(&deno::inline("console.log(1)", ["data"]).unwrap()),
        args(&deno::script("app.ts", []).unwrap()),
        args(&deno::script("console.log(1)", []).unwrap()),
    ] {
        assert!(
            !arguments.iter().any(|argument| argument == "-A"),
            "{arguments:?}"
        );
    }
}

#[test]
fn pwsh_bypass_helpers_include_execution_policy_bypass() {
    assert_eq!(
        args(&pwsh::file_bypass("a.ps1", ["one", "two"]).unwrap()),
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            "a.ps1",
            "one",
            "two"
        ]
    );

    let inline = pwsh::inline_bypass("Write-Output hi", ["data"]).unwrap();
    let inline_args = args(&inline);
    assert_eq!(
        inline_args[..5],
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File"
        ]
    );
    assert_eq!(
        inline_args[5],
        inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(inline_args[6], "data");
    assert_eq!(inline_args.len(), 7);

    assert_eq!(
        args(&pwsh::script_bypass("a.ps1", ["one"]).unwrap()),
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            "a.ps1",
            "one"
        ]
    );

    let script_inline = pwsh::script_bypass("Write-Output hi", ["data"]).unwrap();
    let script_args = args(&script_inline);
    assert_eq!(
        script_args[..5],
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File"
        ]
    );
    assert_eq!(
        script_args[5],
        script_inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(script_args[6], "data");
    assert_eq!(script_args.len(), 7);
}

#[test]
fn pwsh_defaults_do_not_bypass_execution_policy() {
    for arguments in [
        args(&pwsh::file("a.ps1", []).unwrap()),
        args(&pwsh::inline("Write-Output hi", []).unwrap()),
        args(&pwsh::script("a.ps1", []).unwrap()),
        args(&pwsh::script("Write-Output hi", []).unwrap()),
    ] {
        assert!(
            !arguments
                .windows(2)
                .any(|pair| pair == ["-ExecutionPolicy", "Bypass"]),
            "{arguments:?}"
        );
        assert!(
            !arguments.iter().any(|argument| argument == "Bypass"),
            "{arguments:?}"
        );
    }
}

#[test]
fn powershell_bypass_helpers_include_execution_policy_bypass() {
    assert_eq!(
        args(&powershell::file_bypass("a.ps1", ["one", "two"]).unwrap()),
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            "a.ps1",
            "one",
            "two"
        ]
    );

    let inline = powershell::inline_bypass("Write-Output hi", ["data"]).unwrap();
    let inline_args = args(&inline);
    assert_eq!(
        inline_args[..5],
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File"
        ]
    );
    assert_eq!(
        inline_args[5],
        inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(inline_args[6], "data");
    assert_eq!(inline_args.len(), 7);

    assert_eq!(
        args(&powershell::script_bypass("a.ps1", ["one"]).unwrap()),
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            "a.ps1",
            "one"
        ]
    );

    let script_inline = powershell::script_bypass("Write-Output hi", ["data"]).unwrap();
    let script_args = args(&script_inline);
    assert_eq!(
        script_args[..5],
        [
            "-NoLogo",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File"
        ]
    );
    assert_eq!(
        script_args[5],
        script_inline.temp_file().unwrap().to_string_lossy()
    );
    assert_eq!(script_args[6], "data");
    assert_eq!(script_args.len(), 7);
}

#[test]
fn powershell_defaults_do_not_bypass_execution_policy() {
    for arguments in [
        args(&powershell::file("a.ps1", []).unwrap()),
        args(&powershell::inline("Write-Output hi", []).unwrap()),
        args(&powershell::script("a.ps1", []).unwrap()),
        args(&powershell::script("Write-Output hi", []).unwrap()),
    ] {
        assert!(
            !arguments
                .windows(2)
                .any(|pair| pair == ["-ExecutionPolicy", "Bypass"]),
            "{arguments:?}"
        );
        assert!(
            !arguments.iter().any(|argument| argument == "Bypass"),
            "{arguments:?}"
        );
    }
}
