# Reduce compiler launches and CPU contention

## User request

> Lets merge PR #15 and work on reducing extra compiler launches and CPU contention to improve concurrent and incremental builds. Then rerun the benchmarks on all five apps.

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the new gabriel/swift-depot pull request on codex/reduce-build-contention through all GitHub Actions checks. Confirm the Apple Silicon workflow tests the signed CLI, including the Swift body and signature edits and early reuse of Extra in Xcode and SwiftPM. If a check fails, diagnose it, run focused tests, commit and push a fix on this branch and monitor the new head. Keep the assertions meaningful and coordinate with me before changing benchmarked Rust code or starting local builds. Report the final head, workflow link, toolchain and outcomes. Do not merge, release, delegate further or edit the app checkouts or benchmark data.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated head of gabriel/swift-depot PR #16 on codex/reduce-build-contention, including the new limit on overlapping Xcode jobs. Wait for all Apple Silicon checks, verify the signed CLI tests on both backends and report the head, workflow and results. If a check fails, diagnose it, run focused tests, commit and push a fix and monitor again. Coordinate with me before changing Rust code or running local builds because benchmarks are active. Do not merge, release, delegate or modify app checkouts or benchmark data.

## Follow-up prompt for GPT-6 Luna

> Please trace the source snapshot failure read-only and suggest the smallest safe fix. Check whether the fixture changes its local Git remote between clients, whether a previous run saw the same failure, and whether the logged fetch error points to a transient runner problem. No local builds or edits yet. I will review the failure and coordinate any fix or rerun with you.

## Follow-up prompt for GPT-6 Luna

> Please fix the source snapshot race in this PR. A local Trace2 probe with the same Extra.git fixture on Git 2.55 and Apple Git 2.54 shows a detached git maintenance run --auto child at the end of the shallow fetch. Pass --no-auto-maintenance only on Pin::fetch and explain the extra process and possible snapshot race. Add a focused regression using the existing Git fixture and a real Trace2 child event (assert that our fetch ran and no maintenance child from it was launched). Keep full digest validation. I have logged your prompts, so include docs/prompts/20270101104601_reduce-build-contention.md, src/pins.rs and the test only. You may run focused Rust tests, fmt and lint locally. Commit, push and monitor the updated PR #16 through all checks. Do not rerun the outdated failed head, change app files, merge, release or delegate. Let me know the commit promptly so I can package the CLI.

## Follow-up prompt for GPT-6 Luna

> Please use tests/restore/git.rs and its existing Fixture::new().xcode(...).env("GIT_TRACE2_EVENT", &trace) to exercise the real child CLI. Avoid adding fetch_with_trace, production-only trace plumbing or a second fixture. The production change can be just the new option with a comment. Include my latest prompt log edit in the commit.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated PR #16 on codex/reduce-build-contention after the Xcode job-limit key fix. Verify the signed Xcode and SwiftPM second consumer reuses Kit and Leaf with a different job limit, check the rest of the Apple Silicon workflow, and report the final SHA and run URL. Diagnose and fix any failures, run focused tests and push the fix, then monitor again. Coordinate before editing measured code or running local tests. Keep all correctness checks intact. Do not change app checkouts or benchmark data, merge, release or delegate.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated head of gabriel/swift-depot PR #16 on codex/reduce-build-contention after the Xcode indexing correction. Check the signed fixtures, cross-project reuse and all other required checks. Report the final SHA and run URL. Diagnose and fix failures, run focused tests and push the fix, then monitor again. Coordinate before editing measured code or running local tests as the five-app benchmark is active. Keep all correctness checks. Do not change app checkouts or benchmark data, merge, release or delegate.

## Follow-up prompt for GPT-6 Luna

> Please send further updates only on a failure, a blocker, or the final result. Keep monitoring the same PR and report the signed fixture results together with the final workflow status.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated PR #16 on codex/reduce-build-contention after the benchmark and documentation changes. Verify all signed Apple Silicon checks, including the independent signature test and CPU counters. Diagnose and fix failures, run focused tests, push any necessary fix and monitor each updated head. Coordinate before editing files or running local tests because the Mac startup disk is full. Report only a failure, a blocker or the final SHA, run URL and results. Do not edit app checkouts or measurement data, merge, release or delegate.

## User follow-up about temporary disk space

> Leave those folders alone and use task-owned space only

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated head of gabriel/swift-depot PR #16 on codex/reduce-build-contention. Check every Apple Silicon step including the signed archived CLI, the strict --probe-paths opt-out, CPU counters, both reader fixtures and the XCFramework tests. Diagnose and fix any failures, run focused tests, commit and push any necessary fix and monitor each new head. Coordinate with me before local changes or tests. Leave app checkouts, storage settings and measurement files alone. Report only a blocker, a failure or the final SHA, run URL and results. Do not merge, release or delegate.
