# Repository guide

This workspace contains `neotales-exec`, `neotales-run-script`, and `neotales-exec-script`. Keep
changes scoped to the crate that owns the behavior, and update its README or normative contract when
the public behavior changes.

## Checks

Use the pinned toolchain and committed lockfile:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
cargo test --workspace --doc --all-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked
cargo deny --locked check
cargo audit --file Cargo.lock
cargo package --workspace --locked
cargo tree --locked --workspace -e normal
```

The dependency tree must contain no prerelease versions. Inspect all three package lists for
`README.md` and `LICENSE.md`, then run `cargo test --doc --locked` in the unpacked core archive.
Use project scratch under `${NEOTALES_WORK_DIR:-$HOME/work}/tmp/rs-exec/` for unpacking and test
artifacts; remove throwaway unpacked packages. Linux, macOS, and Windows are supported test lanes;
a cross-check compiles a lane but does not run its tests.

## Release constraints

The three manifests share one version. Tag `vX.Y.Z` only after all manifests and sibling pins agree,
the locked gates pass, and the commit is pushed. Publish `neotales-exec` before either dependent
crate. Follow [RELEASE.md](RELEASE.md); never retag or republish an already uploaded version.

## Public documentation

- Crate usage belongs in that crate's `README.md`.
- `.vrun` grammar and runtime behavior belong in
  [`exec-script/docs/vrun-spec.md`](exec-script/docs/vrun-spec.md).
- Root release history belongs in [CHANGELOG.md](CHANGELOG.md).
- Do not claim shell compatibility: `.vrun` is its own bounded language.
