# Fuzzing

Coverage-guided fuzz targets for the text Lasair reads from other people:

| Target | What it feeds | Requires |
|---|---|---|
| `project_loader` | every project-folder reader (`project.toml`, networks, Packs, mappings, timeline, wedges, media bin index); the first byte picks the reader | a value or an error; what loads saves and loads back to the same value and text |
| `expression` | parameter expressions (`lsr_core::expr`) | a value or an error, the same twice |

A failure is a panic. The normal test run has fixed-seed twins of both
(`crates/lsr-format/tests/loader_fuzz.rs`, `crates/lsr-core/tests/expr_fuzz.rs`);
add each crash found here to those as a named regression test.

This folder is its own Cargo workspace (not a member of the root one), so
`cargo build --workspace` and `cargo deny` never see `libfuzzer-sys`.

## Running with cargo-fuzz (nightly)

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
cd fuzz
cargo +nightly fuzz run project_loader -- -max_total_time=600
cargo +nightly fuzz run expression -- -max_total_time=600
```

Crashes land in `fuzz/artifacts/<target>/`; replay one with
`cargo +nightly fuzz run <target> <file>`.

Seed the loader with the examples, the first byte naming the reader
(0 project, 1 network, 2 Pack, 3 mappings, 4 timeline, 5 wedge, 6 media bin):

```sh
mkdir -p corpus/project_loader
for f in ../examples/*/networks/*.toml ../packs/*/network.toml; do
  (printf '\001'; cat "$f") > "corpus/project_loader/$(echo "$f" | tr / _)"
done
for f in ../examples/*/project.toml; do
  (printf '\000'; cat "$f") > "corpus/project_loader/$(echo "$f" | tr / _)"
done
```

## Without nightly

The SanitizerCoverage flags cargo-fuzz passes are stable, so the targets
also build coverage-guided on the pinned stable toolchain (without
AddressSanitizer, which Rust code rarely needs). `--target` keeps the flags
off build scripts:

```sh
cd fuzz
RUSTFLAGS="-Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 \
  -Cllvm-args=-sanitizer-coverage-inline-8bit-counters \
  -Cllvm-args=-sanitizer-coverage-pc-table \
  -Cllvm-args=-sanitizer-coverage-trace-compares \
  --cfg fuzzing -Cdebug-assertions -Coverflow-checks" \
  cargo build --release --target "$(rustc -vV | sed -n 's/host: //p')"
./target/*/release/project_loader -max_total_time=600 corpus/project_loader
```

`cargo check` alone type-checks both targets on stable.
