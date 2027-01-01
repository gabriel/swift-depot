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

## Follow-up prompt for GPT-6 Luna

The temporary benchmark directory is abbreviated as `$WORK`.

> Please keep local Xcode builds paused while the serial measurements finish. The same signed fixture has already passed twice locally on Xcode 27.3 (log in $WORK/logs/fixtureJ2). Inspect planner arguments for compatibility with CI's Xcode, and improve diagnostic stderr for planning and fixture failures as needed. Please report your diagnosis and intended edits before pushing so I can include prompt records. You can use remote CI for the Xcode 26-specific checks.

## Follow-up prompt for GPT-6 Luna

> Proceed with a bounded stderr diagnostic, a focused Rust test and push to CI. Note the fixture uses `build --precompiled package . --scheme First`, so BuildGraph::read uses `swift package ... --force-resolved-versions dump-pif`, not xcodebuild. CI's chosen Xcode is 26.6 (17F113) Swift 6.3.3. Please include docs/prompts/20261231142337_precompiled-artifacts.md in your commit, which I am updating now, then re-monitor and fix failures as needed. Keep native Xcode builds on the runner while the local study runs.

## Follow-up prompt for GPT-6 Luna

> I see the new error, PIF generation is not applicable to the native build system. Please explicitly request --build-system swiftbuild on both the SwiftPM dump-pif command and the SwiftPM build when using a precompiled view, covering producer and consumer. Leave non-precompiled and source fallback builds unchanged. Add focused coverage, push with the updated prompt log, and keep monitoring. Please let me know if 6.3 needs further compatibility work.

## Follow-up prompt for GPT-6 Luna

> The prompt is already in the log. Please include that modification with your fix.

## Follow-up prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the latest head of gabriel/swift-depot PR #14 after the runtime-linking and Xcode index fixes. Verify all Apple Silicon checks including the signed archive and runtime-only Xcode project. If CI fails, diagnose and fix it on codex/precompiled-artifacts, run focused tests, commit, push and monitor again. Coordinate before running local builds or changing measured code since the five-app series is running. Report the final head, workflow link and result. Do not merge, release, delegate or modify app checkouts.
