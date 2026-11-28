# Working On Jack

## Long-Term Priorities

Optimize for the long-term quality of the language, standard library, compiler,
and tooling. Do not optimize for closing the current task or milestone quickly.
The maintainer accepts longer delivery times in exchange for sound foundations
and does not want technical debt accumulated to meet short-term goals.

- Plan changes in the context of the eventual self-hosted compiler and Jack's
  embedded and critical-software goals, not only the current bootstrap use case.
- Prefer a correct, maintainable design over a narrow patch that leaves the
  underlying problem in place. Do not use milestone boundaries as a reason to
  postpone a necessary architectural correction.
- When a missing foundation blocks good implementation, make that foundation
  part of the work. Explain the dependency and revise the delivery plan openly.
- Do not silently introduce temporary representations, duplicated mechanisms,
  special cases, or blanket deferrals to make tests pass or claim completion.
- Keep investments grounded in demonstrated needs. Long-term thinking means
  addressing real design problems, not building speculative infrastructure.

## Choose The Right Layer

Before adding a workaround, determine whether the missing capability belongs in
the language, the standard library, or the compiler itself.

- If a generally reusable capability belongs in the standard library, take the
  time to design, implement, document, and test it there. Use it in the motivating
  compiler code instead of maintaining a private substitute indefinitely.
- If Jack lacks a language capability needed for clear, honest, efficient code,
  consider implementing that capability rather than accepting pervasive
  boilerplate or distorted data structures. Discuss syntax and semantic changes
  with the maintainer before committing to a language design.
- Keep compiler-specific concepts, such as symbolic terms, substitutions, type
  identities, and checking contexts, in compiler modules. Not every useful helper
  belongs in the standard library.
- Preserve explicit resource-release contracts and borrow access modes,
  predictable allocation effects, static dispatch, and source-facing diagnostics
  when evaluating new capabilities.
- Do not replace ordinary Jack implementations with compiler intrinsics solely
  to bypass a missing library capability or an inefficient implementation.

## Refactor Early

- Inspect the existing design before extending it. If the affected code would
  benefit from a refactor, do that work sooner rather than layering more behavior
  onto an unsuitable structure.
- Refactor responsibilities and data flow, not just file sizes. Give checks and
  transformations clear owners and make phase boundaries and invariants explicit.
- Replace representations that cannot express required semantics correctly.
  Avoid growing collections of exceptions around an inadequate model.
- Integrate refactoring with the motivating feature or correctness fix, and
  demonstrate that existing behavior is preserved where intended.
- Keep unrelated changes separate and preserve the maintainer's existing work.

## Planning And Verification

- Present substantial work as dependency-ordered steps with explicit contracts,
  design decisions, acceptance criteria, and justified deferred work.
- Raise architectural concerns as soon as they become apparent. Do not wait
  until repeated patches or expensive acceptance runs reveal the same problem.
- Use focused tests while iterating, then run broader regression and acceptance
  gates on a stable implementation. Improve build and fixture reuse without
  reducing required coverage or weakening assertions.
- Verify shared language and library behavior across the interpreter, LLVM,
  and comptime execution where applicable; include tooling and debug support
  when their contracts are affected.
- Distinguish record presence, behavioral parity, independent correctness
  evidence, and full acceptance. One is not a substitute for another.
- Never claim completion with unexplained deferrals, diagnostic allowlists,
  interrupted required suites, or checks that only passed on an older snapshot.
- Keep documentation aligned with verified behavior and report incomplete work
  and unavailable prerequisites explicitly. Timing targets are measurements,
  not permission to compromise the design.

## Sources Of Truth

Read `docs/design-decisions.md` for the principles and key decisions behind the
language and for questions still open, `docs/language-reference.md` for current
language contracts,
`selfhost/README.md` for bootstrap architecture and coverage, and
`docs/selfhost-type-checking.md` for checker invariants, verification commands,
and outstanding acceptance work. Resolve discrepancies explicitly with focused
regressions and documentation updates; do not silently copy an existing defect.
