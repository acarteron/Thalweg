# Step template

Copy this structure for every `plan/NN-short-name.md`. Keep each section dense; delete a section only if it truly has nothing to say.

````markdown
# Step NN: <short name>

## Goal
One sentence: what exists after this step that did not before.

## Context
Only what the executor needs and cannot see in the files: versions, a snippet of an existing signature it must call, a link to the relevant overview section. Nothing else.

## Files
- Create: `path/to/new_file.rs`
- Modify: `path/to/existing.rs` (only the `impl Foo` block)
- Do NOT touch: `crates/<core>/...`, `include/<header>.h`, everything not listed above

## Tests (write these first)
Put in `path/to/tests.rs`. They must fail before the step and pass after.

```rust
// the complete test code, copy-paste ready
```

## Signatures and skeleton
```rust
// complete type definitions, derives, visibility, trait impl skeletons with todo!()
// mark verbatim blocks: PLANNER-WRITTEN: copy verbatim
```

## Behaviour
1. Concrete rule, with the exact value or the exact error returned.
2. Edge case: input X gives output Y.
3. Invariant that must always hold.

## Validate
```bash
cargo check -p <crate>
cargo test -p <crate>
cargo clippy -p <crate> -- -D warnings
cargo fmt --all -- --check
```
Expected: all commands succeed; the tests listed above pass.

## Done when
- [ ] The new tests pass and no previously passing test fails
- [ ] Only the files listed above changed (`git status` shows nothing else)
- [ ] Committed with message `step NN: <short name>`

## If stuck
After 2 failed attempts, stop. Write `plan/STUCK-NN.md` with the last error output and `git diff`, then wait for escalation. Do not redesign the step.
````
