# Extract and publish SwiftDepot

## User requests

> we should make swiftdepot a dependency via mise which means versioning and publishing right? It should have it's own repo?

> Ok let's do it. Create gabriel/swiftdepot, extract the CLI, add the --json interface, publish v0.1.0 and update Hancho to use it via mise.

## Delegated PR monitoring

> Monitor the standalone SwiftDepot pull request in gabriel/swiftdepot on branch codex/standalone-swiftdepot in /Users/local/projects/swiftdepot. Check the latest head, CI tests and packaged CLI. Diagnose failures, fix change-specific failures and push fixes if needed, then monitor any updated head. Do not merge, tag, publish releases or modify Hancho. Keep task-owned build processes tidy and use .active markers for any Machine worktree builds. This delegation is already logged.
