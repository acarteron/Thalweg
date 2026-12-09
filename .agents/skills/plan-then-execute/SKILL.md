---
name: plan-then-execute
description: Split coding work between a strong, expensive model that writes a very detailed plan and a cheaper, weaker model that executes it step by step. Use this whenever the user asks for a detailed plan to hand to a smaller model (Mistral Vibe, Devstral, Kimi, DeepSeek, GLM, Qwen...), says "fais le plan", "plan détaillé", "découpe en étapes", "plan for the small model", "escalate this failed step", or "review this diff", or when a step of an existing plan/ directory failed twice. Also use it when the user wants to keep API or subscription costs low on Rust, Bevy, FFI/C ABI or Unreal-adjacent work. Covers three roles, namely planner (write plan/), executor (follow one step file), and escalation/review (cheap targeted calls back to the strong model).
---

# Plan with the strong model, execute with the cheap one

The expensive model thinks once; the cheap model types many times. Weak models rarely fail at writing code, they fail at **deciding** things: which file, which signature, which crate, which edge case. So the plan's job is to remove every decision, and the tests are the contract the executor must satisfy.

First work out which role you are in, then read only that part:

- Asked to write or revise a plan → **Planner** (below).
- Handed a step file from `plan/` to carry out → **Executor** (read `references/executor-guide.md`, it is short).
- Given a failure report, a `plan/STUCK-NN.md`, or a diff to review → **Escalation / Review** (below).

## Planner

### 1. Scope in a few lines

Restate the goal in 3 lines at most, list non-goals, and list the assumptions you are making. Ask the user at most one question, and only if the answer would change the plan's structure. Otherwise assume and write the assumption down.

### 2. Read only what you need

Every token you read costs money at the strong model's rate. Read the manifests (`Cargo.toml`, lockfile versions of the crates involved), the public types and traits you will extend, the files that will change, and the existing tests next to them. Do not read the whole repository.

Your knowledge of fast-moving libraries (Bevy above all) may be older than the version the project pins. Look at the pinned version's actual source or docs (for Rust, the sources under the cargo registry directory, or `cargo doc`) and copy the exact signatures and short usage snippets into the plan instead of relying on memory.

### 3. Write the plan as files, not one long document

Create a `plan/` directory:

- `plan/00-overview.md`: goal, non-goals, assumptions, pinned versions, the commands that validate the whole project, the ordered list of steps with one line each, and the "do not touch" list (public ABI headers, core crates, anything frozen).
- `plan/NN-short-name.md`: one file per step, using `references/step-template.md`.

One file per step lets the executor load only its step plus the overview, which keeps its context small and its work focused.

### 4. Step design rules

- **One step is one small, reviewable change**: roughly one file or about 100 lines. If a step needs "and then also", split it.
- **Green to green**: the project compiles and previously passing tests still pass at the end of every step. Order steps so this holds.
- **Tests first.** Write the failing tests out in full, as code, and say where they go. The executor's task is then "make these pass", the thing weak models are best at.
- **Give signatures, not intentions.** Write struct and enum definitions, trait impl skeletons with `todo!()`, error types, derive lists and visibility. Name the crates and versions to use; never leave the choice to the executor.
- **Settle every edge case in the step**, as a numbered list of behaviours. Ban vague words in the plan ("appropriate", "as needed", "handle errors properly"): replace each with the concrete behaviour.
- **Exact commands and expected outcomes** for validation, scoped to the crate when possible (for example `cargo check -p <crate>`, `cargo test -p <crate>`, `cargo clippy -p <crate> -- -D warnings`, `cargo fmt --all -- --check`).
- **Risky code is written by you.** For `unsafe`, FFI and C ABI boundaries, determinism-critical logic and public headers, write the final code in the step and mark it `PLANNER-WRITTEN: copy verbatim`. The executor only places it and runs the tests.
- **Stuck rule in every step**: after 2 failed attempts the executor stops and writes `plan/STUCK-NN.md` instead of looping (see Executor).

Domain notes, apply when relevant:

- **Bevy**: state the pinned version and the exact plugin set. For headless or logic-only work, say explicitly which plugins to add and that no rendering plugins are wanted. List components, resources, systems and their schedule ordering, and paste the API snippets you verified against the pinned version.
- **C ABI and engines (Unreal and others)**: the header is the contract. Specify ownership and lifetime of every pointer, error codes, and thread-safety expectations. Give the host-side skeleton for the engine language in full, and state the engine version.
- **Determinism**: if the project promises deterministic output, require a test that runs the same input twice and compares results.

### 5. Keep the planning pass cheap

Dense beats thorough prose: code and lists over paragraphs, no repeating what is already in the repo, no motivational text. Do the planning in one pass. Do not start implementing the plan yourself and do not run an agent loop: the point is that the cheaper model does that.

### 6. Check before delivering

Walk through every step and confirm: files named exactly, signatures present, tests written, commands exact, no forbidden vague words, no hidden dependency on a decision made elsewhere, each test fails before the step and passes after, and the order keeps the build green. Fix the plan rather than noting problems.

### 7. Hand off

End with a short message to the user: how many steps, which ones are `PLANNER-WRITTEN`, and the prompt to give the executor for each step (`references/executor-guide.md` has the ready-to-paste prompt).

## Escalation (a step failed twice)

You receive the step file, the error output and the `git diff`. Keep this call small and cheap:

1. Diagnose in 5 lines or fewer: is the step wrong, the plan wrong, or the executor's code wrong?
2. Output a corrected `plan/NN-*.md` (full replacement) or a minimal patch to the code if that is faster.
3. If later steps depend on what changed, list exactly which ones and amend them.

Do not rewrite the whole plan, and do not take over the execution of the following steps.

## Review (final diff)

Review the `git diff` for what the executor is most likely to get wrong and tests cannot see: `unsafe` and FFI soundness, ownership and lifetime across the ABI, determinism, invariants of the core, and breaking changes to public headers or APIs. Report blocking issues with file and line and a one-sentence fix. Skip style nitpicks and do not rewrite working code.
