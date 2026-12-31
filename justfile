# just over mise/cargo-make: does not manage toolchains, avoiding collisions with Nix.
set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

# Wayland clipboard backend is Linux-only; omitted on macOS/Windows.
clipboard := if os() == "linux" { "--features felis-client/wayland-clipboard" } else { "" }

# Show the recipe list (default target).
default:
    @just --list

# ── Build ───────────────────────────────────────────────────────────

# Debug build of the whole workspace (Wayland clipboard on Linux).
[group('build')]
build:
    cargo build --workspace {{ clipboard }}

# Optimised release build of the whole workspace (Wayland clipboard on Linux).
[group('build')]
build-release:
    cargo build --workspace --release {{ clipboard }}

# Reproducible package build via Nix (mirrors darwin.yml). Linux/macOS.
[group('build')]
nix-build:
    nix build .#felis --print-build-logs

# Bundle a standalone macOS felis.app from a release build. macOS only.
[group('build')]
[macos]
macos-app: build-release
    nix/make-macos-app.sh

# ── Windows cross-compile (Linux/macOS) ─────────────────────────────
# Clippy over check: only pass that lints cfg(windows) code on non-Windows hosts.

# Cross-lint the Windows build, test targets included (windows.yml runs this).
[group('windows')]
check-windows:
    nix develop .#windows -c cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings

# Link the Windows binaries via mingw-w64 (`-gnu` target).
[group('windows')]
build-windows-gnu:
    nix develop .#windows -c cargo build -p felis-client -p felis-daemon --target x86_64-pc-windows-gnu

# Build the shippable stand-alone .exe via cargo-xwin (`-msvc` target).
[group('windows')]
build-windows-msvc:
    nix develop .#windows -c cargo xwin build -p felis-client -p felis-daemon --target x86_64-pc-windows-msvc

# ── Test ────────────────────────────────────────────────────────────

# Run the workspace test suite (pr.yml's build job runs this).
[group('test')]
test:
    cargo nextest run --workspace --all-features

# Run the hermetic tests of the Python tools under tools/ (pr.yml's build job runs this).
[group('test')]
test-tools *args:
    pytest -n auto {{ if args == "" { "tools" } else { args } }}

# Drive the frontend smoke on this display (uses cat so marker reaches screen via tty echo).
[group('test')]
smoke marker="felis-smoke-local": (_smoke marker "")

# Drive the frontend smoke headless, exactly as pr.yml's `linux-smoke` does.
[group('test')]
smoke-headless marker="felis-smoke-local": (_smoke marker "nix develop .#smoke -c xvfb-run -a")

_smoke marker wrapper:
    #!/usr/bin/env bash
    set -euo pipefail
    nix build .#felis --print-build-logs
    # A per-run 0700 directory: a socket parent must be one, and a fixed name would hand the run to
    # a daemon an earlier build left there. Smoke mode detaches once it has verified the marker, so
    # the trap stops the daemon it spawned and takes the directory with it, on failure as well.
    sockdir="$(mktemp -d "${TMPDIR:-/tmp}/felis-smoke.XXXXXX")"
    trap './result/bin/felis --socket "$sockdir/daemon.sock" daemon stop --force >/dev/null 2>&1 || true; rm -rf "$sockdir"' EXIT
    FELIS_SMOKE_MARKER={{ marker }} {{ wrapper }} ./result/bin/felis-client --socket "$sockdir/daemon.sock" -- cat

# Run the renderer tests that need a GPU adapter on software Vulkan (lavapipe), as pr.yml's `linux-smoke` does, and
# the client's, which drive a renderer the way its event loop does. The filter keeps felis-client's other ignored
# tests, fixtures run by name, out.
[group('test')]
test-gpu:
    VK_DRIVER_FILES="$(nix develop .#smoke -c printenv VK_DRIVER_FILES)" cargo nextest run -p felis-render-wgpu -p felis-client --all-features --run-ignored only -E 'package(felis-render-wgpu) | test(/^tests::gpu_trail::/)'

# Verify the code still compiles against the declared MSRV (mirrors checks.msrv).
# Dev shell over `nix build .#checks.<system>.msrv`: same command, but incremental
# against the local target dir instead of a cold sandbox build.
[group('test')]
test-msrv:
    nix develop .#msrv -c cargo check --workspace --all-targets --all-features

# ── Lint / format ───────────────────────────────────────────────────

# Format all sources in place via treefmt (Rust + Nix + TOML + Markdown).
[group('lint')]
fmt:
    treefmt

# Check formatting without writing via treefmt (mirrors the treefmt hook under `nix flake check`).
[group('lint')]
fmt-check:
    treefmt --fail-on-change

# Regenerate the published JSON schemas from the serde types.
[group('lint')]
schema:
    UPDATE_SCHEMA=1 cargo test -p felis-client-core --features schema config_schema
    UPDATE_SCHEMA=1 cargo test -p felis-cli --features schema cli_schema
    UPDATE_SCHEMA=1 cargo test -p felis-client-core --features json,schema json::schema

# Regenerate the golden JSON protocol messages, the cell instance fixtures and the font goldens.
[group('lint')]
golden:
    UPDATE_GOLDEN=1 cargo nextest run -p felis-client-core --features json --test it json_protocol::
    UPDATE_GOLDEN=1 cargo nextest run -p felis-render-wgpu row_cache::golden_tests
    UPDATE_GOLDEN=1 cargo nextest run -p felis-shaping --all-features goldens:: outlines_match_their_golden

# Regenerate the IPC wire types (crates/felis-protocol/src/generated) via buf, then the
# schema metadata (src/schema_meta.rs) from the same schema.
# The buf-generate and schema-meta pre-commit hooks run these and fail on a stale committed copy.
[group('lint')]
proto:
    cd crates/felis-protocol && buf lint
    cd crates/felis-protocol && buf generate
    python3 tools/proto/schema_meta.py

# Wire-compatibility gate against base (defaults to merge-base with origin/main).
[group('lint')]
proto-compat base="":
    python3 tools/proto/compat.py {{ base }}

# Recompile the terminfo entry the daemon embeds from felis.terminfo.
# The terminfo pre-commit hook fails when the committed copy is stale.
[group('lint')]
terminfo:
    #!/usr/bin/env bash
    set -euo pipefail
    out=$(mktemp -d)
    trap 'rm -rf "$out"' EXIT
    bash nix/compile-terminfo.sh crates/felis-daemon/terminfo/felis.terminfo "$out"
    cp "$(find "$out" -type f -name xterm-felis)" crates/felis-daemon/terminfo/xterm-felis

# Regenerate the Unicode property tables from the pinned UCD (dev shell).
# The unicode-tables pre-commit hook runs this and fails on a stale committed copy.
[group('lint')]
unicode-tables:
    python3 tools/unicode/gen_tables.py "$FELIS_UCD_DIR"

# Mechanical prose norms on the added lines of a range (the pre-commit hook
# runs the same script over the staged diff).
[group('lint')]
prose-check range="origin/main...HEAD":
    python3 tools/prose_check.py --range {{ range }}

# Mechanical prose norms across all files.
[group('lint')]
prose-check-all:
    python3 tools/prose_check.py --all

# Validate SKILL.md YAML frontmatter and required metadata fields.
[group('lint')]
skill-check:
    python3 tools/skill_check.py

# Clippy with warnings denied (pr.yml's build job runs this).
[group('lint')]
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Lint the portable cores of felis-client-core and felis-render-core on wasm32 (pr.yml's build job runs this).
# Clippy over check: -D warnings also catches the dead cfg leftovers a
# feature split leaves behind, which `cargo check` accepts silently.
[group('lint')]
check-portable:
    cargo clippy -p felis-client-core --no-default-features --target wasm32-unknown-unknown -- -D warnings
    cargo clippy -p felis-client-core --no-default-features --features json --target wasm32-unknown-unknown -- -D warnings
    cargo clippy -p felis-render-core --no-default-features --target wasm32-unknown-unknown -- -D warnings

# cargo-deny audit plus the crate map's closure bans (pr.yml's build job runs this).
[group('lint')]
deny:
    cargo deny check
    python3 tools/dep_bans.py

# Package every crate and build each against the others, in publish order, without uploading (pr.yml's build job runs this).
[group('lint')]
publish-dry-run:
    python3 tools/release/crates.py publish-dry-run

# Source-based unused-dependency scan.
[group('lint')]
machete:
    cargo machete

# Check local Markdown links without depending on network availability.
[group('lint')]
docs-links:
    lychee --offline --no-progress 'docs/**/*.md'

# Run full check suite: fmt-check + lint + portable core + prose + skills + test + docs links + changelog entries + deny + publish dry-run + proto-compat + tool tests.
[group('lint')]
check: fmt-check lint check-portable prose-check skill-check test docs-links changelog-preview deny publish-dry-run proto-compat test-tools

# ── Release ────────────────────────────────────────────────────────

# Print the unreleased changelog entries as the next version's section, refusing a malformed one.
[group('release')]
changelog-preview:
    python3 tools/release/changelog.py preview

# Assert a release tag's identity before pushing it (mirrors release.yml's verify-tag; the crate check needs crates.io).
[group('release')]
release-check tag:
    python3 tools/release/verify.py {{ tag }}
    python3 tools/release/crates.py check

# Build every crate's tests from its extracted package, as a crates.io consumer would (release.yml's build job runs this).
[group('release')]
package-tests:
    python3 tools/release/crates.py package-tests

# After the app version bump: move the changelog entries into CHANGELOG.md (`--rc` leaves them), then bump the library crates that changed since their crates.io release and raise the requirements on them.
[group('release')]
release-prepare *args:
    python3 tools/release/changelog.py release {{ args }}
    release-plz update

# ── Bench (tools/bench/criterion.py runs the wall-clock Criterion benches) ──
# Runs through the orchestrator rather than bare cargo bench so every A/B run uses one set of flags.

# Run the headline end-to-end throughput benchmark.
[group('bench')]
bench *args:
    python3 tools/bench/criterion.py run end_to_end_throughput {{ args }}

# Run every Criterion bench target in the workspace (auto-discovered).
[group('bench')]
bench-all *args:
    python3 tools/bench/criterion.py run {{ args }}

# Markdown summary of the Criterion results already on disk.
[group('bench')]
bench-report:
    python3 tools/bench/criterion.py report

# Fail any past-threshold wall-clock regression vs a saved Criterion baseline (docs/reference/testing.md "Running benchmarks").
[group('bench')]
bench-gate:
    python3 tools/bench/criterion.py gate

# Instruction-count gate vs a base revision under callgrind, as bench.yml runs it (Linux, dev shell).
[group('bench')]
bench-gate-ir base="origin/main":
    python3 tools/bench/gungraun.py gate --base {{ base }}

# Heap footprint of a parked session and its window, as a table (docs/reference/testing.md "Heap footprint").
[group('bench')]
bench-mem:
    cargo nextest run -p felis-client-core --all-features --test session_memory --no-capture

# ── Cross-terminal comparison (not a CI gate) ───────────────────────
# Note: latency suite drives active window; leave keyboard untouched while running.

# Run the cross-terminal suites and render the charts (~1-1.5 h).
[group('bench')]
bench-vs *suites:
    nix develop .#bench -c python3 tools/bench/crossterm.py run {{ suites }}

# Re-render report.md and its charts from an existing results root (no measuring).
[group('bench')]
bench-vs-report dir:
    nix develop .#bench -c python3 tools/bench/crossterm.py report {{ dir }}

# Fetch ghostty's daily tip pre-release for field benchmarking.
[group('bench')]
bench-vs-fetch-tip *args:
    python3 tools/bench/fetch_ghostty_tip.py {{ args }}

# Preflight test each terminal's pinned launch arguments and grid size.
[group('bench')]
bench-vs-check-field *args:
    nix develop .#bench -c python3 tools/bench/check_field.py {{ args }}

# ── Fuzz (mirrors fuzz.yml; Linux/macOS, needs the flake nightly) ───

# Not cargo-fuzz's default AddressSanitizer: the fuzzed code is safe Rust
# apart from felis-protocol's SIMD base64 loads and stores, whose bounds
# a slice panic would not catch; run that target with
# FUZZ_SANITIZER=address after touching them.
fuzz_sanitizer := env('FUZZ_SANITIZER', 'none')
fuzz_jobs := env('FUZZ_JOBS', '4')

# Enumerate the cargo-fuzz targets.
[group('fuzz')]
fuzz-list:
    cd fuzz && cargo fuzz list

# Smoke every target (-runs=10000) — mirrors fuzz.yml per-PR job.
[group('fuzz')]
fuzz-smoke: _fuzz-seed
    #!/usr/bin/env bash
    set -euo pipefail
    cd fuzz
    # One build up front: `cargo fuzz run` relinks the fuzz crate per target.
    cargo fuzz build -s {{ fuzz_sanitizer }}
    for target in $(cargo fuzz list); do
        echo "::: fuzzing $target"
        cargo fuzz run -s {{ fuzz_sanitizer }} "$target" -- -runs=10000
    done

# Long-run + cmin every target, FUZZ_JOBS (default 4) at a time — mirrors fuzz.yml nightly (10 min/target).
[group('fuzz')]
fuzz-long secs='600': _fuzz-seed && fuzz-cmin
    #!/usr/bin/env bash
    set -euo pipefail
    cd fuzz
    # One build up front, or the parallel runs queue on cargo's build lock.
    cargo fuzz build -s {{ fuzz_sanitizer }}
    cargo fuzz list | xargs -P {{ fuzz_jobs }} -I '{}' bash -o pipefail -c \
        'cargo fuzz run -s {{ fuzz_sanitizer }} {} -- -max_total_time={{ secs }} 2>&1 | sed -u "s/^/[{}] /"'

# Minify every target's corpus without re-running.
[group('fuzz')]
fuzz-cmin:
    #!/usr/bin/env bash
    set -euo pipefail
    cd fuzz
    for target in $(cargo fuzz list); do
        echo "::: cmin $target"
        cargo fuzz cmin -s {{ fuzz_sanitizer }} "$target"
    done

# Run one fuzz target; extra libFuzzer args go after `--`.
[group('fuzz')]
fuzz target *args: _fuzz-seed
    cd fuzz && cargo fuzz run -s {{ fuzz_sanitizer }} {{ target }} {{ args }}

_fuzz-seed:
    ./fuzz/seed-corpus.sh

# ── Kani model checking (x86_64-linux only; mirrors kani.yml) ───────

# Model-check the vt + protocol + grid + client-core + shaping kernel proofs (docs/reference/testing.md).
# --no-default-features keeps felis-client-core's `native` feature (tokio, felis-transport) out of the
# goto model; the other packages have no default features to lose.
[group('kani')]
kani *args:
    nix develop .#kani -c cargo kani -p felis-vt -p felis-protocol -p felis-grid -p felis-client-core -p felis-shaping --no-default-features {{ args }}

# Bump dev/packages/kani/default.nix to the latest Kani release (then run `just kani`).
[group('kani')]
kani-update:
    nix run .#kani.updateScript

# ── Mutation testing (audits whether the suite bites) ───────────────

mutants_jobs := env('CARGO_MUTANTS_JOBS', '4')

# Mutation-test grid/vt/protocol (`-F` narrows; PR gate: mutants-pr; full sweep: mutants-shard).
[group('mutants')]
mutants *args:
    CARGO_MUTANTS_JOBS={{ mutants_jobs }} cargo mutants {{ args }}

# Mutation-test only the mutants touched by the branch diff (fast pre-push gate).
[group('mutants')]
mutants-pr base="origin/main":
    #!/usr/bin/env bash
    set -euo pipefail
    diff=$(mktemp)
    trap 'rm -f "$diff"' EXIT
    git diff {{ base }}...HEAD > "$diff"
    CARGO_MUTANTS_JOBS={{ mutants_jobs }} cargo mutants --in-diff "$diff"

# Mutation-test one shard of the full sweep; run every shard for a full result.
[group('mutants')]
mutants-shard shard="0/8":
    CARGO_MUTANTS_JOBS={{ mutants_jobs }} cargo mutants --shard {{ shard }}

# ── Insta snapshots ─────────────────────────────────────────────────

# Re-run the whole suite under cargo-insta to stage `.snap.new` files.
[group('snapshots')]
snapshot-test:
    cargo insta test --test-runner nextest --disable-nextest-doctest \
        --workspace --all-features

# Interactive review of the staged snapshots (TUI).
[group('snapshots')]
snapshot-review:
    cargo insta review

# Accept all staged snapshots without review.
[group('snapshots')]
snapshot-accept:
    cargo insta accept
