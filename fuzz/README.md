# Web server coverage

Run from the Guardrail root with Python 3.10+, a C++ compiler and Rust nightly.

```sh
rustup toolchain install nightly --profile minimal --component llvm-tools-preview
python3 -B fuzz/web_coverage.py
```

The command runs the regular `web` library tests, generates the authorization
seeds from `fuzz/seeds.py`, and replays each distinct input through the Rust
fuzz target. It needs no production credentials, external database or running
web server. Add `--jobs 2` to limit replay concurrency. To replay a saved
campaign alongside the seeds, add `--corpus fuzz/corpus/rest_authorization`.
The optional `LLVM_BIN` directory must contain `llvm-cov` and `llvm-profdata`
compatible with the LLVM version in `rustc +nightly -Vv`.

Find the summary and the two independently normalized LCOV files in
`target/web-coverage/reports/`. The exit status is nonzero if any test,
replay or minimum fails.

| Suite | Server minimum | REST minimum |
| --- | ---: | ---: |
| Regular correctness tests | 80% | 90% |
| Authorization fuzz replay | 80% | 85% |

The denominator comes from the empty LLVM coverage map of the production
`web` executable, including startup and middleware. Each executable Rust
source line under `src/web/server/src` counts once. The REST subset consists
of `routes/db_api.rs` and `routes/invite.rs`. Test helpers, the fuzz harness,
the separate CLI and dependencies are outside the map. A production line
absent from a suite's map counts as missed. Each LCOV file records 0 or 1
per production line. Build, regular and replay profiles have separate,
temporary locations. The regular and fuzz profiles are never merged.

Pull requests and pushes to main run the deterministic checks. The nightly
job starts with four inputs per mode to leave time for mutations within its
20-minute budget. It saves the resulting corpus and any failing inputs for
seven days. Manual workflow dispatch runs both jobs. The coverage
percentages describe the inputs replayed by the coverage command. They do
not measure every mutation attempted by the nightly job.

## What each suite checks

Regular tests assert expected responses, stored values and side effects.
The authorization matrix covers anonymous requests and a user with read-only,
read-write and maintainer access to separate private projects, plus a project
where that user has no role.

The fuzz target uses `Arbitrary` to select synthetic identities, requests
and workflow variants. It runs the Axum router in process with disposable
storage and a local identity provider. It checks that denied requests leave
state untouched, public reads keep private fields hidden, permitted actions
stay within scope, and identity workflows preserve the intended privileges.
A coverage percentage alone cannot establish that these properties hold.

## Run a randomized campaign locally

```sh
cargo +nightly install --locked cargo-fuzz --version 0.13.2
python3 fuzz/seeds.py --campaign fuzz/corpus/rest_authorization
fuzz_rustflags="-Znext-solver=no"
if [ "$(uname -s)" = Darwin ]; then
  fuzz_rustflags="$fuzz_rustflags -Clink-arg=-Wl,-undefined,dynamic_lookup"
fi
RUSTFLAGS="$fuzz_rustflags" cargo +nightly fuzz run rest_authorization \
  --dev --no-cfg-fuzzing --sanitizer none --features rest-authorization \
  -- -max_len=16 -len_control=0 -max_total_time=1200 -timeout=120
```

The compiler flag keeps the locked SurrealDB dependency compatible with
nightly. The macOS linker flag lets the database dependency's dynamic library
defer resolution of coverage callbacks to the fuzz executable.
