# Releasing rs-exec

The three crates share a release version and ship from one annotated `vVERSION` tag.
Set `version = "VERSION"` in all three manifests, update both sibling dependencies to
`neotales-exec = { path = "../exec", version = "=VERSION" }`, and regenerate `Cargo.lock`.
The normalized manifests in both dependent archives must keep the exact requirement.

## Preflight

Run the [locked workspace gates](AGENTS.md#checks), including the advisory and dependency-policy
checks and the zero-prerelease check. From a clean tree, run:

```sh
cargo package --workspace --locked
cargo package --workspace --locked --list
```

The workspace command stages `neotales-exec` locally so both dependent packages are verified,
even before the new version is on crates.io. Confirm that every archive includes `README.md`
and `LICENSE.md`, then unpack `neotales-exec-VERSION.crate` into scoped scratch, run
`cargo test --doc --locked` there, and remove the unpacked directory.

Review and push the verified commit to `dev`. Tag that commit, then push the tag:

```sh
git tag -a v0.1.0 -m "0.1.0"
git push origin v0.1.0
```

## Tagged publish

The release workflow checks the tag against all three versions, checks the exact version and
workspace path of every normal sibling declaration, and rejects prereleases in the locked normal
dependency graph across all targets and features. A mismatch, unresolved graph,
or prerelease dependency blocks publication; correct the manifests or lockfile and follow the
tag recovery rules below. The `check` job verifies all three packages and the unpacked core doctests.
The tagged `security` job must pass `cargo audit --file Cargo.lock` and `cargo deny --locked check`
before the OIDC publish job can run. Only a push of the matching tag may publish; a manual
dispatch is a read-only verification run, even on a release tag.
The OIDC publish job does not restore or save the Rust build cache. Its `cargo publish`
commands still perform verification and are not bound to the independently checked package bytes.

Publish in dependency order:

1. `neotales-exec`
2. `neotales-run-script`
3. `neotales-exec-script`

Follow the existing trusted-publisher configuration for all three crates. The first version of
a *new crate* is `0.0.0-alpha.0` and is uploaded through the organisation's first-publish
procedure, because trusted publishing cannot create a crate. These three crates already exist.

## Recovering a partial release

Distinguish a registry `404` (version absent) from other HTTP failures. Retry only confirmed
index propagation delays or rate limits; stop on authentication, transport, policy, or build
failures. If a crate was already uploaded, rerun the same tagged workflow to upload only the
missing crates from the verified commit. Never delete, move, or reuse a tag after any of its
crates has been published. If the source must change, bump the workspace version and make a new
release.
