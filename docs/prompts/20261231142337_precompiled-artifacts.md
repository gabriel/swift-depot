# Precompile dependencies by Git revision and build environment

## User requests

> why can't we just assume builds from a git hash will be correct and not worry about everything else?

> Lets merge PRs #12 and #13 and implement precompiled dependency artifacts keyed by git commit and build environment. Then rerun the benchmarks on all five apps.
>
> Lets simplify the process and make assumptions. Create a whitepaper document/site with the details (keep the side very basic, just text and links and simple diagrams as needed.

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, recheck the latest head and CI for gabriel/swift-depot PR #13 after retargeting it to main following the merge of #12. Verify that the main tree matches #12, report whether #13 has any pending or failing checks, and monitor any new PR run to completion. If a change causes failure, diagnose and fix it on the PR branch in a separate worktree, run targeted tests, commit, push and monitor again. Do not merge, publish, tag, delegate further or modify app checkouts.

## Follow-up user request

> when building and using dependencies.. we should build dependencies at that hash first.. then any other builds also running could get that one for free right... then at the end, build the app and all the dependnecies are already built

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the new gabriel/swift-depot pull request on codex/precompiled-artifacts through all Apple Silicon CI checks, including the signed archive's precompiled library tests. If the change causes a failure, diagnose it and fix it on this branch, run focused tests, commit and push the fix and monitor the new head. Keep the checks meaningful. Coordinate with me before running any heavy local builds because the app benchmarks are running. Report the final head SHA, workflow link, toolchain and outcome. Do not merge, tag, publish, delegate further or modify any app checkout.
