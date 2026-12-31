# Reuse dependency builds across projects by Git revision

## User request

> Can we create builds for dependencies that are keyed to their git commit and so we never have to rebuild them among any of the projects that use them?

## Delegated prompt for GPT-6 Luna

> Monitor the open gabriel/swift-depot PR on codex/revision-build-cache in GPT-6 Luna. Check the latest head through all Apple Silicon CI checks, including the archived revision benchmark on both backends. If the change causes a failure, diagnose and fix it on this branch, run targeted tests, commit and push, then monitor the new head. Report the final SHA, run URL, Xcode and Swift versions and per-backend revision benchmark results. Do not merge, tag, publish, delegate further or modify any app checkout.
