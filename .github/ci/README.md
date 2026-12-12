# CI dependency resolution

The library keeps its existing ignored root `Cargo.lock` convention. This reviewed
fixture preserves the dependency resolution used for native-capability acceptance:

- `Cargo.lock` SHA-256: `516f431de2a11d5a44cb77d51a261248891c2b0e861f334bcddaa5412ab06200`.
- `async-graphql`, parser, value and derive: `7.2.1`, all from
  `https://github.com/AKurmaleev/async-graphql` at
  `092793e3e3cb3d77054d1ade339e1598c8e31358`.
- Cargo-generated recovery refresh changes the four coordinated Git identities versus preceding package
  `b83c48080b34c9f472a86cad3053cf8946a09d68`, with no crate-version or checksum changes.
  Cargo also reselects already-locked
  Windows-only `windows-sys` edges for `errno`, `fs-set-times`, `io-extras`, `rustix`,
  `rustls-platform-verifier`, `tempfile`, `winapi-util` and `winx` to `0.52.0` within their declared ranges.
  This is eight changed Windows-only edges versus that preceding fixture, not a four-change-only update.
  Linux CI is not Windows runtime qualification; downstream Git consumers resolve their own graph.
- Earlier real Reverb/Pusher qualification added `laravel-rust-reverb 0.3.0`,
  `tokio-tungstenite/tungstenite 0.29.0`, and `data-encoding 2.11.1`; those versions are retained.
  Historical formatter pin `6545e9b43f5f93ecf29282191e3f5ea82f54e4ee` is not current acceptance authority.
- No local source overrides, registry engine duplicate or 8.x substitution.

[CI](../workflows/ci.yml) copies this file to the ignored root lockfile, then uses
`--locked` for every Cargo check, Clippy and test command. To reproduce locally:

```sh
cp .github/ci/Cargo.lock Cargo.lock
cargo fmt --all --check
cargo check --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D unused_must_use -D clippy::let_underscore_must_use -D clippy::unused_result_ok
cargo test --locked --workspace --no-fail-fast -- --test-threads=1
```

Repeat check/Clippy/test with `--no-default-features`. CI runs both configurations
on Rust `1.99.0` and stable; it also checks `laravel,postgres` and `laravel,mysql`
without default features. Driver checks are compilation evidence only; integration
tests use in-memory SQLite. Default-feature tests include every native subscription,
queue and transport target; no `search`-only test selection replaces that suite.

Changes to the dependency graph require a separately reviewed fixture update and
rerunning the matrix, not lock regeneration during a normal CI run. This fixes
Cargo resolution only: stable Rust and runner/native libraries can change, so it
is not bit-for-bit artifact reproducibility or downstream dependency compatibility
proof. The fixture does not constrain downstream Git consumers and is not included
in the crate's explicit package file list.

The workflow uses unprivileged `pull_request`/`push`, read-only repository
permissions, checkout without persisted credentials, finite job deadlines and no
shared external services, deployment or release steps. The stable/default job additionally runs
`python3 .github/ci/reverb-interop.py`: one explicit opt-in test against a task-owned real native
Reverb process. The runner discovers its executable through Cargo JSON, binds loopback port 0,
uses an empty temporary application directory and synthetic credentials, and stops/waits/removes
its owned resources in finally. The supervisor is **Linux-only** (Ubuntu CI, Python 3.11+,
procfs and `waitid(WNOWAIT)`); it rejects Windows/unsupported platforms before creating directories
or launching any command. This restriction applies to the qualification helper, not the package API.

Cargo commands start in a new owned session/process group. The unreaped direct-child leader reserves
its PID/group identity until final signalling; procfs start/session/group checks reject a foreign
anchor. Root exit is not tree completion. TERM gets a finite grace, then the entire owned group gets
KILL and a bounded liveness check/root wait, including timeout, SIGINT and SIGTERM paths. No signals
are sent after reaping the anchor. These are trusted Cargo/compiler/test commands that must not
daemonize or escape their session; this is lifecycle ownership, not a hostile-process sandbox.
Cancellation is deferred across launch until the handle is owned and masked during bounded cleanup.
Command capture uses a regular temporary file, not a pipe whose inherited writer can delay EOF;
retained output is capped at 16 MiB, with file growth polled during the command (not a hard disk quota).
Primary command errors retain additional cleanup failures as exception notes.

`python3 -B .github/ci/test_reverb_interop.py` checks terminate/wait/kill/reader/pipe cleanup failures
and original error context at mocked OS boundaries, plus actual synchronized root/child/grandchild
lifecycle through real `checked()`/`main()`: timeout, SIGINT/SIGTERM, exited-root stdout-holding orphans,
TERM refusal followed by KILL, and subsequent Reverb/application-directory cleanup. Linux test-only
subreaper custody reaps exact fixture identities; pidfd-guarded test-finally cleanup protects failing
regressions. Fixture safety deadlines prevent indefinite leaks. Unsupported-platform and foreign-anchor
controls fail closed. Cleanup errors remain failures; later cleanup attempts are not skipped. Ordinary suites ignore this opt-in case; the explicit CI step
must pass before claiming live native Reverb/Pusher wire qualification. No browser Echo SDK or
cross-process SQLite durability claim follows. Fork workflow approval and exact
revision results must be inspected before declaring CI green. MSRV is a required
CI gate, not inferred from a stable-only local pass. Each hosted job inventories an exclusive
`CARGO_TARGET_DIR` under its private runner temp root, then an `always()` step removes/verifies that
exact target after logs are captured. Fixture/application/capture temporaries have their own finally
cleanup. Provider-managed toolchains and Cargo home remain under GitHub runner custody, never broadly deleted.

Required engine APIs remain unreleased. See [dependency status](../../README.md#temporary-engine-fork):
the separate upstream 8.x draft is not this 7.2.1 pin, and registry publication
remains blocked until released APIs or an approved publication solution exist.
