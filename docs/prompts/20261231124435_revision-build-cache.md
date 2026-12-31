# Reuse dependency builds across projects by Git revision

## User request

> Can we create builds for dependencies that are keyed to their git commit and so we never have to rebuild them among any of the projects that use them?

## Delegated prompt for GPT-6 Luna

> Monitor the open gabriel/swift-depot PR on codex/revision-build-cache in GPT-6 Luna. Check the latest head through all Apple Silicon CI checks, including the archived revision benchmark on both backends. If the change causes a failure, diagnose and fix it on this branch, run targeted tests, commit and push, then monitor the new head. Report the final SHA, run URL, Xcode and Swift versions and per-backend revision benchmark results. Do not merge, tag, publish, delegate further or modify any app checkout.

## Follow-up delegated prompt for GPT-6 Luna

> Monitor SwiftDepot PR #13 again in GPT-6 Luna for the new compiler key diagnostics on codex/revision-build-cache. Verify the latest head passes all Apple Silicon checks. Report the SHA, run URL, toolchain, Leaf key differences for clients and flags on both backends, and Kit replay counts. Partial reuse on Xcode 26 is an expected observation. If the change causes a check failure, diagnose and fix it on this branch, test, commit, push and monitor again. Do not merge, tag, publish, delegate further or modify app checkouts.
