use neotales_exec::Command;

pub(crate) fn shell(unix: &str, windows: &str) -> Command {
    let _ = (unix, windows);
    #[cfg(unix)]
    {
        Command::new("/bin/sh").args(["-c", unix])
    }
    #[cfg(windows)]
    {
        Command::new(windows_tool("cmd.exe"))
            .args(["/d", "/c"])
            .raw_arg(windows)
    }
}

#[cfg(windows)]
fn windows_tool(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
        .join("System32")
        .join(name)
}

pub(crate) fn write(text: &str) -> Command {
    // Only fixed, ASCII alphanumeric canaries enter these test command strings.
    assert!(text.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    shell(
        &format!("printf %s {text}"),
        &format!("<nul set /p \"={text}\"& exit /b 0"),
    )
}
