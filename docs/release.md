# Releases

A release is a version of the `margay` crate on crates.io and a GitHub release with the tag `v<version>` on the same commit. CI makes both when a commit on `main` of `BTreeMap/Margay` passes and its version is not on crates.io yet.

## Making a release

Raise `version` in `Cargo.toml` and run `cargo check`, there and in `bindings/c`, which updates both `Cargo.lock`. CI fails if one of them differs. A published version is final: crates.io takes each version once, and GitHub locks the tag of an immutable release. A mistake is fixed by the next version.

Two workflows say what the version costs. `performance` with 6 layouts compares it with the one before and with the fastest so far, 0.0.31: steps too small to see add up. If the speed has changed, `speeds` measures all that [performance.md](performance.md) reports, which takes 2.5 hours, and `benches/page.py` puts it into the tables. The ranges that it prints are for the text there and in the README.

## CI jobs

The table shows the jobs of `.github/workflows/ci.yml` and the one permission each has.

| Job | Permission | What it does |
| --- | --- | --- |
| `check` | read the repository | checks formatting and lints, runs the tests in debug mode and those of the C interface, builds the documentation and the packed crate |
| `optimized` | read the repository | runs the tests in release mode and short cases of the reproductions |
| `bare` | read the repository | runs the tests without mimalloc |
| `proofs` | read the repository | runs Verus |
| `astra-sim` | read the repository | builds ASTRA-sim with margay and runs a collective. No other job waits for it |
| `publish` | request an identity token | exchanges the token for a publish token at crates.io and uploads the crate |
| `release` | write contents | creates the GitHub release and its tag |

The first 5 run on x86-64 and on arm64. They run code from elsewhere, so they have no secret and cannot write. `publish` and `release` run only on `main` of `BTreeMap/Margay` after `check`, `optimized`, `bare` and `proofs` have passed, and they compile nothing: `cargo publish --no-verify` packs the files that `check` has built. Runs on `main` are serialized, so a version cannot be published twice.

## Settings

The repository has no crates.io token. crates.io trusts `ci.yml` of `BTreeMap/Margay` as publisher. GitHub signs an identity token for the run, and crates.io exchanges it for a token that expires with the job. crates.io checks the repository and the workflow file but not the branch, so whoever can push a branch to `BTreeMap/Margay` can publish.

- crates.io, trusted publisher: owner `BTreeMap`, repository `Margay`, workflow `ci.yml`, no environment. Uploads with an API token are disabled.
- GitHub: immutable releases are on.
