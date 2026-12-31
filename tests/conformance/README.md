# Execution conformance suite

`src/engine.rs` is the only file that names the GraphQL engine. This suite describes what an engine behind it has to
do: it sends requests through the public API and compares the responses with what the
[GraphQL specification, October 2021](https://spec.graphql.org/October2021/) asks for. It covers sections 6
(Execution) and 7 (Response), the coercion rules of section 3 that execution relies on, and a few introspection
queries. Validation (section 5) appears only where a missed rule would change what runs.

The suite needs no database and no framework, so it runs with and without default features:

```sh
cargo test --locked --test conformance
cargo test --locked --no-default-features --test conformance
```

## Writing a case

`fixture.rs` has the schema and its resolvers, which return fixed data and record when they start and end.
`harness.rs` has the table helpers. The other files hold the cases, one file per area.

```rust
case(name, query, variables, operation_name, expected_response)
data(name, query, expected_data) // no variables, no operation name, no errors
```

- `data` is compared in full, including the order of the response keys.
- Errors are compared by `path`, in any order. Each needs a message and a location. The specification does not fix the
  wording of messages, so an expected error names `message`, `locations` or `extensions` only when the query or the
  resolver determines them.
- `request_error()` expects a request that fails before execution: errors without a path, no data, and no resolver
  that ran.
- `.resolves(&[...])` checks which resolvers ran, in any order. `.runs(&[...])` checks the exact order of their starts
  and ends.
- `.known_failure("reason")` marks a case that the current engine fails. The expectation stays what the specification
  says. When the case starts to pass, the test fails and asks for the mark to be removed. Remove its row below as well.

Test one rule per case and put the section number next to it. Keep unrelated known failures out of a new case. For
example, give `y` in a `Point` unless the case is about its default.

To see the response of every known failure, run the suite with `-- --nocapture`.

## Known failures

A reason that starts with `crate:` comes from code outside the engine. A new engine alone does not fix it.

| Section | Request | Expected | Now |
| --- | --- | --- | --- |
| 3.5 | `query($v: Int) { args(int: $v) }` with `{"v": 1.0}` | `1` | the request is rejected |
| 3.5.1 | `{ args(int: 2147483648) }`, also as a variable | request error | accepted |
| 6.4.1 | `query($v: Int = 3) { required(n: $v) one }` with `{"v": null}` | field error on `required` | the request is rejected |
| 7.1 | `{ unknown }` | no `data` entry | crate: `data` is null |
