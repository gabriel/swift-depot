# Reduce compiler launches and CPU contention

## User request

> Lets merge PR #15 and work on reducing extra compiler launches and CPU contention to improve concurrent and incremental builds. Then rerun the benchmarks on all five apps.

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the new gabriel/swift-depot pull request on codex/reduce-build-contention through all GitHub Actions checks. Confirm the Apple Silicon workflow tests the signed CLI, including the Swift body and signature edits and early reuse of Extra in Xcode and SwiftPM. If a check fails, diagnose it, run focused tests, commit and push a fix on this branch and monitor the new head. Keep the assertions meaningful and coordinate with me before changing benchmarked Rust code or starting local builds. Report the final head, workflow link, toolchain and outcomes. Do not merge, release, delegate further or edit the app checkouts or benchmark data.
