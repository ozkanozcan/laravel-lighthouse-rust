# Released parser repeatability contract

`parser_repeatability.rs` demonstrates that crates.io `async-graphql-parser` **7.2.1** sets
`is_repeatable` to `true` for `directive @tag on OBJECT`. Its assertion expecting `false` deliberately fails.
Lighthouse retains the raw flag and defers enforcement; it does not add a second SDL lexer.
The ordinary suite covers this deferred contract in `tests/directive_compatibility.rs`.
This standalone probe stays outside Cargo's automatically discovered integration targets.

## Reproduce in an isolated checkout

Use a fresh crate checkout with its **tracked root `Cargo.lock`**, which resolves parser 7.2.1, and a supported
Rust toolchain. Do not regenerate or depend on an ignored contributor lock. From the crate root:

```sh
test -f Cargo.lock || exit 1
test ! -e tests/parser_repeatability_probe.rs || exit 1
cp tests/upstream/parser_repeatability.rs tests/parser_repeatability_probe.rs
trap 'rm -- tests/parser_repeatability_probe.rs' EXIT
trap 'exit 130' HUP INT TERM
cargo test --locked --no-default-features --test parser_repeatability_probe parser_preserves_absent_repeatable_keyword -- --exact
```

Expected on released 7.2.1: **exit 101**, `0 passed; 1 failed`, at
`a directive without the repeatable keyword must have is_repeatable == false`.
A compile/setup failure is not reproduction. Retain output, then verify the copied target is absent.
When a compatible released parser fixes the contract, the probe should pass; restoring enforcement needs its
own tests. No dependency/source overrides or ordinary-suite skips are involved.
