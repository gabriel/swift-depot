# Isolated macOS builds

## User requests

> I moved the Builds folder to /Volumes/Artifacts/Builds ... can we change all the projects to use that.

> Leave those folders alone and use task-owned space only

> Yes, remount it when idle and use the exact path

> Include other local projects with separate build folders too

> Can we make builds happen in a VM or only have access to the specific Builds folder so they cannot write to any other place?

> how much does a VM slow things down?

> Yes, compare native and VM on the Mac mini

> Set up a dedicated local guest on Artifacts if possible

## Delegated prompt for GPT-6 Luna

> In GPT-6 Luna, monitor the SwiftDepot PR on codex/isolated-macos-builds. Verify the VM launcher tests, signed package and all other Apple Silicon checks at the latest SHA. Diagnose failures, run focused tests, commit and push any needed fix, and monitor each new head. Coordinate with me before changing files or running local tests. Do not start or change a VM, touch app checkouts or storage settings, merge, publish or delegate. Report only blockers, failures or the final head, run URL and result.

## Follow-up for GPT-6 Luna

> Monitor the updated head of SwiftDepot PR #17 in GPT-6 Luna. Verify the VM launcher tests, signed package and full Apple Silicon job on the latest commit. Follow the same coordination and scope limits as before. Report the final SHA, run URL, result or any failure.
