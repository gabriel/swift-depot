# Build independent dependencies while other builds publish shared ones

## User request

> Lets merge PR #14 and improve first-fill concurrency so independent dependencies can build while waiting for shared ones. Then rerun the benchmarks on all five apps.

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the new gabriel/swift-depot pull request on codex/first-fill-concurrency through all Apple Silicon checks. Confirm the signed CLI publishes Extra while Leaf and Kit are blocked. If a check fails, diagnose it, fix it on the PR branch, run focused tests, commit, push and keep monitoring. Coordinate before changing measured code or running heavy local builds since the five-app benchmark is running. Report the final commit, toolchain, workflow link and outcome. Do not merge, release, delegate further or change app checkouts.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the updated head of gabriel/swift-depot PR #15 on codex/first-fill-concurrency through all Apple Silicon checks. Verify the signed Xcode and SwiftPM runs each say Reader ran with Extra while Leaf and Kit were blocked. If a check fails, diagnose it, run focused tests, commit and push a fix on this branch and monitor again. Keep the assertions meaningful and coordinate before changing benchmarked Rust code. Report the final head, workflow link, toolchain and results. Do not merge, release, delegate further or modify app checkouts.
