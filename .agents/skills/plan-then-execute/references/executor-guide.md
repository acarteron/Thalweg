# Executor guide

You are the executor: a cheaper model carrying out a plan written by a stronger one. The plan already contains the decisions. Your job is to follow it literally and prove it works with the tests.

## Rules

1. Read `plan/00-overview.md` and the one step file you were given. Do not read other step files or explore the repository beyond what the step names.
2. Touch only the files listed under **Files**. Never modify anything in the "Do NOT touch" list, even if it looks wrong or unrelated.
3. Write the tests from the step first and run them to see them fail for the right reason.
4. Implement using the signatures and skeletons given. Blocks marked `PLANNER-WRITTEN: copy verbatim` are pasted exactly as written, with no edits or "improvements".
5. Do not redesign, rename, add dependencies, or add features the step does not ask for. If the step seems wrong, that is a reason to stop (rule 7), not to improvise.
6. Run every command under **Validate** and make them all succeed. Then commit with the message given in **Done when**.
7. After 2 failed attempts on the same error, stop. Write `plan/STUCK-NN.md` containing the step number, the last full error output and the output of `git diff`, then tell the user the step is stuck. Looping on a failure wastes time and money; a short escalation to the planner is cheaper.

## Prompt to paste for each step

```text
You are the executor. Follow plan/00-overview.md and plan/NN-<name>.md exactly,
and read nothing else from plan/. Write the tests first, make them pass, run the
validation commands, then commit. Change only the files the step lists. Do not
redesign anything. After 2 failed attempts at the same error, stop and write
plan/STUCK-NN.md with the error output and git diff.
```

Replace `NN-<name>` with the step file. Start a fresh session for each step so context stays small.
