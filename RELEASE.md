# Releasing

Publishing runs from `release.yml`. It is driven by a tag and it authenticates
with a short-lived crates.io token obtained over OIDC. There is no
`CARGO_REGISTRY_TOKEN` secret in this repository.

## The version rule

The tag is `v` plus the version in the manifests. Tag `v0.0.0-alpha.1` publishes
the crates only if `exec/Cargo.toml`, `run-script/Cargo.toml`, and
`exec-script/Cargo.toml` all say `version = "0.0.0-alpha.1"`. The `version` job
fails the run when they differ from each other or from the tag, so a tag can
never publish a version that differs from what is in the tree.

This repository ships three crates that share the tag: `neotales-exec` from
`exec/`, `neotales-run-script` from `run-script/`, and `neotales-exec-script`
from `exec-script/`. Unlike independent crates, the order is not a matter of
taste: `run-script/Cargo.toml` and `exec-script/Cargo.toml` name
`neotales-exec = { path = "../exec", version = "..." }`, and packaging rewrites
that path to the registry version. The publish job uploads `neotales-exec`
first, then `neotales-run-script` and `neotales-exec-script`.

The path is what the workspace builds against. The version is what the packaged
manifest carries, so a caller who adds `neotales-run-script` or
`neotales-exec-script` gets `neotales-exec` from crates.io at the same version.

## Dry runs and the dependency

`cargo publish -p neotales-run-script --dry-run --locked` and
`cargo publish -p neotales-exec-script --dry-run --locked` fail until that exact
`neotales-exec` version is on crates.io, because cargo resolves the rewritten
version dependency against the index. The pre-publish check therefore packages
`neotales-exec` on every trigger, and packages `neotales-run-script` and
`neotales-exec-script` only when they can already succeed:

- `workflow_dispatch` packages `neotales-exec` only. Do not read a skipped
  script dry run as a pass.
- A tag run packages `neotales-run-script` and `neotales-exec-script` when the
  exec version they name is already on crates.io, which is the re-run case. On
  the first run for a new version the exec upload happens later in that same
  run, so the check skips them.

## Bump and tag

Bump the version in all three manifests, commit, push, then tag that commit:

```sh
git tag v0.2.0
git push origin dev
git push origin v0.2.0
```

The tag uploads all three crates, in this order, and none of the uploads is
optional:

```sh
cargo publish -p neotales-exec --locked
cargo publish -p neotales-run-script --locked
cargo publish -p neotales-exec-script --locked
```

The one exception is a new crate's first version, which is uploaded by hand and
never from a tag. That is the next section.

## First publish of a new crate

crates.io trusted publishing cannot create a brand-new crate. The OIDC exchange
needs a crate that exists and a trusted publisher configured on it, so a cold
start over OIDC is rejected by crates.io. Do not try to build one.

The first version of a new crate is `0.0.0-alpha.0`. Not `0.0.0-alpha.1` and
not `0.1.0`. The first upload is manual, and a manual upload needs a version
nothing else has claimed.

The first upload goes through `/home/dev/work/rs/publish.sh <dir>`. That script
lives beside this folder, in `~/work/rs`, and is deliberately not copied into
the crate repository: it is how the first version of every crate is uploaded,
not part of any one crate.

1. Set `version = "0.0.0-alpha.0"` in `exec/Cargo.toml`,
   `run-script/Cargo.toml`, and `exec-script/Cargo.toml`, commit it, and leave
   the working tree clean. Do not publish from a tree with uncommitted changes.
2. Run the script with `exec` first from inside `~/work/rs/exec` (or pass
   `exec/exec`, `exec/run-script`, and `exec/exec-script` when running from
   `~/work/rs`). `run-script` and `exec-script` name `neotales-exec` as a
   version dependency, so their upload is rejected while
   `neotales-exec = "0.0.0-alpha.0"` is not on crates.io. If `run-script` or
   `exec-script` fails immediately with ``no matching package named `neotales-exec` found``,
   wait briefly for the crates.io sparse index to update and run that command
   again.

   ```sh
   cd ~/work/rs/exec
   ~/work/rs/publish.sh exec
   ~/work/rs/publish.sh run-script
   ~/work/rs/publish.sh exec-script
   ```

   The script reads the token itself and passes it to `cargo` through the
   environment. Do not put a token on the command line, in the repository, or
   in shell history.
3. Add the trusted publisher on crates.io for all three crates, in each crate's
   settings: owner `neotales`, the repository name, workflow filename
   `release.yml`, and an empty environment. Leave the environment field empty.
   The `publish` job in `release.yml` does not set an environment, and crates.io
   compares the two fields: an environment name here that the job does not set,
   or the reverse, fails the token exchange and nothing else fails with it. If
   someone later sets an environment name on crates.io, the job must set that
   exact name.
4. Bump to the next version and let tags take over. Do not run `publish.sh` for
   these crates again.

The release run for the first version fails, because the version it would
publish is already uploaded. The tag is provenance for the first version, not
its publish trigger. Every later version publishes from its `v*` tag.

If the crate name is taken on crates.io by someone else, stop. A rename is a
different repository setup, not a flag.

Each crate directory carries its own `LICENSE.md`, so every packaged `.crate`
archive ships `LICENSE.md` alongside `README.md`, `src/`, and `tests/` (plus
`syntaxes/` in `exec-script`). `cargo package` only packs files under that
crate's directory, so `.github/` and the root `RELEASE.md` are excluded. The
README style guide lives at `~/work/rs/README.STYLE.md` and is not part of a
crate.

## Later releases

1. Bump the version in all three `Cargo.toml` files and commit it. `Cargo.lock`
   is committed on purpose, so run `cargo build` and commit the updated lockfile
   with it. The lockfile is what the scheduled audit checks.
2. Push the commit.
3. Tag it `vX.Y.Z` and push the tag.
4. The workflow runs the checks, packages `neotales-exec`, and then publishes
   `neotales-exec` followed by `neotales-run-script` and `neotales-exec-script`.
   One OIDC exchange covers all three crates when each has a trusted publisher
   for this repository, `release.yml`, and an empty environment. A re-run skips
   a version already on crates.io. Do not republish it, and do not delete or
   move the tag.

A manual run, `workflow_dispatch`, runs the checks and the `neotales-exec` dry
run only. It never publishes, whatever branch it is started from.

After the manual first upload is done, switch all crates to Trusted Publishing
Only mode on crates.io. That rejects token publishes everywhere, so a token
cannot publish these crates later.

## What is not allowed

- `pull_request_target` and `workflow_run` are not used anywhere, and must not
  be added. Both can run untrusted code with publishing credentials in scope.
- No long-lived crates.io token in GitHub secrets for this workflow. The job
  reads `id-token: write` and nothing else.
- No publishing from a branch. The tag check exists so the artifact has a name.
- No republishing a version. crates.io rejects it. If a publish fails after the
  upload was accepted, bump the patch version and release again.
- No publishing `neotales-run-script` or `neotales-exec-script` before
  `neotales-exec` at the same version.

## Failure modes

| Symptom | Cause |
| --- | --- |
| `version` job: tag does not match `vX.Y.Z` | `Cargo.toml` version and the tag disagree. Delete the tag, fix, re-tag. |
| Publish job: OIDC exchange fails | The crate does not exist yet, or the trusted publisher does not match: wrong repository, wrong workflow filename, or an environment name that is set on one side and not the other. |
| Publish job: version already uploaded | The version was published before, usually by the manual first release. Bump the version. |
| Publish job: no matching package named `neotales-exec` | `neotales-run-script` or `neotales-exec-script` was uploaded before the exec version it names reached the index. Publish exec, wait for the index, then publish the script crates. |
| Publish job: `cargo publish` rejects the token | Trusted Publishing Only mode is on and the crate has no trusted publisher configured. |
