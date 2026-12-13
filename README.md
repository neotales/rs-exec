# rs-exec

Three Rust crates for running commands, building runtime-specific commands, and running portable `.vrun` scripts.

[![Neotales](https://github.com/neotales/brand/raw/main/assets/logo.png)](https://github.com/neotales/rs-exec)

[![neotales-exec](https://img.shields.io/crates/v/neotales-exec.svg)](https://crates.io/crates/neotales-exec)
[![neotales-run-script](https://img.shields.io/crates/v/neotales-run-script.svg)](https://crates.io/crates/neotales-run-script)
[![neotales-exec-script](https://img.shields.io/crates/v/neotales-exec-script.svg)](https://crates.io/crates/neotales-exec-script)
[![Documentation](https://docs.rs/neotales-exec/badge.svg)](https://docs.rs/neotales-exec)
[![CI](https://github.com/neotales/rs-exec/actions/workflows/ci.yml/badge.svg)](https://github.com/neotales/rs-exec/actions/workflows/ci.yml)

## Crates

- [`neotales-exec`](exec/README.md) runs external processes and streaming pipelines without invoking a shell.
- [`neotales-run-script`](run-script/README.md) constructs commands for supported scripting runtimes.
- [`neotales-exec-script`](exec-script/README.md) runs `.vrun`: portable loops, runtime OS
  variables, streaming pipelines, here-documents, and fallback utilities. See the
  [language specification](exec-script/docs/vrun-spec.md).

The script crates depend on `neotales-exec`; the process crate does not depend on either script runtime.

## Quick start

```rust
use neotales_exec_script::Runner;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = Runner::new().env_clear().output(r#"echo "hello from .vrun""#)?;
    assert!(output.is_ok());
    assert_eq!(output.text().trim(), "hello from .vrun");
    Ok(())
}
```

Add the crate with `cargo add neotales-exec-script`. For direct process execution, use
`cargo add neotales-exec`; runtime command builders are installed with
`cargo add neotales-run-script`.

## Build and test

The workspace uses Rust 1.100.0 and edition 2024. Run the locked workspace tests and packaging checks:

```sh
cargo test --workspace --locked
cargo package --workspace --locked
```

Release checks and publication ordering are documented in [RELEASE.md](RELEASE.md). All three crates
ship from the same version tag; sibling dependencies are pinned to that exact version.

## Licence

Each crate includes its own license file: [workspace license](https://github.com/neotales/rs-exec/blob/dev/LICENSE.md),
[`neotales-exec`](https://github.com/neotales/rs-exec/blob/dev/exec/LICENSE.md),
[`neotales-run-script`](https://github.com/neotales/rs-exec/blob/dev/run-script/LICENSE.md), and
[`neotales-exec-script`](https://github.com/neotales/rs-exec/blob/dev/exec-script/LICENSE.md).
