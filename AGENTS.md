# AGENTS.md

`oar-rs` is the Rust SDK and CLI for Open Agent Runtime, tracking upstream [`botiverse/oar`](https://github.com/botiverse/oar).

## Core Principles

1. **First-principles, independent thinking**: Reason from protocol invariants, process lifecycles, and long-term API soundness—never accept a surface fix or assumption at face value.
2. **Reference upstream `botiverse/oar` first**: Check the TS upstream before changing public APIs, capabilities, error types, or runtime semantics. Do not diverge unilaterally in Rust; align contract changes upstream first while keeping internals idiomatic Rust.
3. **Protect shared contracts**: Do not leak single-runtime knobs into shared cross-runtime types, silently bypass explicit session policies (approvals, redaction, bounds), or make unnecessary breaking API changes.
4. **Verify feature gates and determinism**: Keep `text` and `local` dependency trees lean, preserve MSRV (`Cargo.toml`), and back fixes with deterministic tests.
5. **Keep it simple**: Favor clear state ownership and direct changes over speculative abstractions.

## Checks

```sh
cargo fmt --all --check
cargo clippy --locked --no-default-features --features text --all-targets -- -D warnings
cargo clippy --locked --no-default-features --features local --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features --all-targets
```
