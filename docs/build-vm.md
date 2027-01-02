# Build inside a disposable macOS guest

Use [vm_build.py](../scripts/vm_build.py) on an Apple Silicon Mac to
keep build scripts, compilers and Xcode services in a separate macOS
installation. The launcher takes a snapshot of a Git directory, starts
a copy of a stopped [Tart](https://tart.run/quick-start/) VM or a
[clean snapshot](#start-from-a-clean-snapshot) and runs your command there.
It returns logs and, optionally, one opaque archive.
It stops and deletes that job's copy on exit. Native SwiftDepot commands
continue to work independently.

```text
Host                                 Disposable guest
tracked working files   ---------->  private source tree
optional input archive  ---------->  private inputs
                                     Xcode, SwiftPM, SwiftDepot
job log and archive     <----------  command output
```

## Run a job

After [setup](#set-up-the-base), run the trusted copy of the launcher
from your build disk. The default input is the current Git directory
and its descendants. Select a smaller subtree with `--source`.

```sh
"$vm/vm_build.py" --source "$PWD" -- swift test
"$vm/vm_build.py" --source "$PWD" --export .build/debug/MyTool -- swift build
```

For an unsigned Xcode target with local dependencies, choose an output
location inside the guest source tree.

```sh
"$vm/vm_build.py" --source "$PWD" --export out/Build/Products/Debug/MyApp.app -- \
  xcodebuild -project MyApp.xcodeproj -scheme MyApp -configuration Debug \
  -destination 'platform=macOS,arch=arm64' -derivedDataPath out \
  CODE_SIGNING_ALLOWED=NO build
```

The host prints the job directory. It contains `vm.log` for the launcher
and `build.log` for the command. `result.json` records the command's
exit status, boot time, transfer time, command time and total wall time
for completed jobs. If you requested an export and the command succeeded,
look for `product.tar.gz` and its SHA-256 digest. The guest compares the
digest of the received bytes with its original archive before the host
renames the file. This detects incomplete transfers. It cannot establish
that a product is safe to use. Setup and transfer failures also fail
the job. A failed export can leave `product.partial`.
A hard interruption may leave a clone. Inspect the job name with
`"$tart" list --source local` before deleting any leftover.

## Offline dependencies

The launcher provides no network backend. Use local dependencies or provide
the inputs the build needs. `--inputs FILE` copies an explicitly selected
tar archive. The guest checks the SHA-256 of each assembled upload before
extracting sources or dependencies. It unpacks the extra archive in
`$VM_INPUTS`. The host never opens
its members. Use a dedicated, trusted SwiftDepot cache with the matching
package versions and toolchain. Stop other users of the cache before
taking the snapshot. Exclude unrelated projects, tokens and credentials.

```sh
tar -C "$cache" -cf "$vm/dependencies.tar" .
"$vm/vm_build.py" --inputs "$vm/dependencies.tar" -- /bin/sh -ec '
  swiftdepot --cache "$VM_INPUTS" --scratch "$SWIFTDEPOT_SCRATCH" \
    --offline --json-stats build package .
'
```

The launcher also sets `$SWIFTDEPOT_CACHE` and `$SWIFTDEPOT_SCRATCH`
to empty directories in the guest. Keep related commands in one job to
reuse compilers and intermediate results. Use a single-quoted shell
command when expanding guest variables. Each new job starts from the
base again, so include boot time when comparing against a local build.

### Carry prepared libraries between guests

When using a SwiftDepot build with [precompiled packages](../README.md#swiftpm-prebuilt-libraries),
export the cache from a trusted job. For example, the first command
below assumes `dependencies.tar` contains the contents of a compatible
cache at its root. The package must have a lockfile. Make sure the
archive has the required Git revisions and binary dependencies.

```sh
"$vm/vm_build.py" --inputs "$vm/dependencies.tar" --export prepared -- /bin/sh -ec '
  swiftdepot --offline --cache "$VM_INPUTS" --scratch "$SWIFTDEPOT_SCRATCH" \
    --incremental --json-stats build --precompiled package .
  mkdir prepared
  for part in sources graphs artifacts precompiled; do
    if test -d "$VM_INPUTS/$part"; then
      mv "$VM_INPUTS/$part" prepared/
    fi
  done
'
```

Set `job` to the printed job directory. Pass its archive to the next
job without unpacking it on the host. The second guest gets a private
copy. Compare `published`, `reused` and `dependency_build_ms` in the
JSON output. Compatible libraries can be reused across a fresh workspace.
Treat the cache like executable code. Only reuse it within the same trust
boundary and verify its provenance before granting it to another build.

```sh
"$vm/vm_build.py" --inputs "$job/product.tar.gz" -- /bin/sh -ec '
  swiftdepot --offline --cache "$VM_INPUTS/prepared" --scratch "$SWIFTDEPOT_SCRATCH" \
    --incremental --json-stats build --precompiled package .
'
```

The example leaves out Xcode's compilation cache. On an iOS Simulator
build this reduced the compressed input from 299 MiB to 72 MiB. A new
guest still reused all 17 prepared libraries. An app can need additional
inputs. Check the lockfile and the JSON report before using a smaller
archive. If you need the entire cache, replace the `mkdir` and loop with
`mv "$VM_INPUTS" prepared`.

### Diagnose an unexpected rebuild

The package graph and the compiled libraries have separate keys. Compare
`stats.build.precompiled.environment` from the two jobs even when the
graph is a cache hit. Keep the same launcher, flags, SDK selection and
environment in the producing and consuming jobs.

For example, on Xcode 27.3 a command launched through Apple's system
Python inherited an `SDKROOT` ending in `MacOSX.sdk`. The same build
invoked directly from the shell had no `SDKROOT`. Supplying the versioned
`MacOSX27.3.sdk` path produced a third key. With the original variable and
the same explicit iOS Simulator destination, a fresh guest reused all
17 prepared libraries. Set or clear the variable consistently **before
both builds** when the project permits it. Keep the intended SDK and
architecture explicit. Avoid editing cache keys or receipts.

## Set up the base

The launcher requires macOS 14 or later, Python 3.9 or later, Git, and a dedicated directory
on trusted APFS storage with space for the image and build changes. Use
a local macOS image with Xcode and the
[Tart Guest Agent](https://tart.run/blog/2025/06/01/bridging-the-gaps-with-the-tart-guest-agent/).
Check the source and digest of any third-party image before using it.
The [image templates](https://github.com/cirruslabs/macos-image-templates)
describe available Xcode versions. An image can require tens of GB.

From a trusted SwiftDepot checkout or extracted archive, start with a new directory.
Set `vm` to the destination, `tart_archive` to a verified Tart release
archive, and `image` to your chosen image reference pinned by digest.

```sh
umask 077
mkdir -p "$vm/tools" "$vm/tart" "$vm/tmp"
export TART_HOME="$vm/tart" TMPDIR="$vm/tmp/" TART_NO_AUTO_PRUNE=1
tar -xzf "$tart_archive" -C "$vm/tools" tart.app
codesign --verify --deep --strict "$vm/tools/tart.app"
spctl --assess --type execute "$vm/tools/tart.app"
tart="$vm/tools/tart.app/Contents/MacOS/tart"
"$tart" clone "$image" sd-base
"$tart" set sd-base --cpu 8 --memory 8192
install -m 700 scripts/vm_build.py "$vm/vm_build.py"
"$vm/vm_build.py" --check
```

The check boots a disposable clone, verifies the guest setup, compiles
and runs a tiny Swift program and checks its answer. It sends no project
files. Read the reported job's `build.log` for the toolchain versions.

Adjust CPU and memory to your Mac. Use Tart 2.43.0 or a compatible
version. Keep the base stopped and free of user accounts with access
to sensitive systems, signing identities, developer credentials and
previous projects. To provide `swiftdepot` inside each clone, install
a trusted signed arm64 CLI as `"$vm/tools/swiftdepot"`. The launcher
copies it into each guest and checks the signature there. Use a build
of SwiftDepot that includes the subcommands you plan to run. The
launcher is a separate script in this repository.

## Start from a clean snapshot

On a host and image that support suspend and resume, you can save
startup time without keeping a guest running. The optional warm
template requires extra storage for VM memory. Prepare it once.

```sh
"$vm/vm_build.py" --prepare-warm
"$vm/vm_build.py" --warm --check
"$vm/vm_build.py" --warm --source "$PWD" -- swift test
```

`--prepare-warm` starts a new copy of `sd-base`, checks isolation and
lists simulator runtimes. It generates a dependency-free executable
package inside the guest, builds it once each with SwiftPM and Xcode,
checks for both executables, removes the temporary project and suspends
the VM as `sd-warm`. This pays for tool initialization once. It accepts
no project, user command or archive and will not overwrite an existing
template. It never saves a build job as a template. Protect both the
disk and the saved memory.

`--warm` clones the suspended template for each job. It sets the
clock **inside the clone** with `sudo -n /bin/date` and checks it
against host time before copying files. The guest account must be
able to run that command without a password. The launcher also
checks for shared mounts and usable default routes on every start.
Leave off `--warm` if the guest cannot set its clock or the saved
state is incompatible after an update. To refresh a snapshot, stop
any jobs, confirm the identity and state of `sd-warm` with
`"$tart" list --source local`, then remove only that template with
`"$tart" delete sd-warm` and repeat the setup above.

## What crosses the boundary

- The host runs its own Git to enumerate the index. It reads the current
  bytes of tracked files, including edits. Untracked files, deleted
  files, Git history and Git configuration stay behind. Resolve merge
  conflicts and supply any submodules separately. The launcher rejects
  common credential filenames, absolute links and links pointing above
  the selected directory. Review the inputs yourself. Other names and
  source files can still contain secrets.
- Tart receives no host directories or extra disks. It runs headless
  with clipboard, USB accessories and audio disabled. Cold boots also
  disable keyboard and pointing devices. [Tart requires the virtual
  input devices for suspend and resume](https://github.com/openai/tart/blob/2.43.0/Sources/tart/Commands/Run.swift).
  It connects the network device to an isolated Unix datagram socket
  with no forwarding. The guest agent carries commands and bytes over
  a VM socket. No SSH or host shell evaluates the build command.
- The guest can write anywhere its account allows on its own disk.
  The host launcher writes under the configured root. macOS and the
  virtualization service can still write system files elsewhere.
  Protect the build disk, launcher, base image and host Git metadata.
  Run a trusted copy of the launcher outside the project being built.
- Treat logs and exports as untrusted. The launcher never extracts or
  runs an export on the host. Inspect products in isolation before
  opening, signing or distributing them. Keep signing separate.
- `--timeout` limits the build command to 1,800 seconds by default.
  The command log has a 128 MiB file limit and the compressed export
  has a 4 GiB file limit. Clones, inputs and retained jobs consume disk
  space. Leave room for the compressed export inside the guest and on the
  host, as well as the input archives and their extracted files.
  These limits do not provide a disk or CPU quota for the VM.
  The guest image and virtualization stack remain part of the trusted
  computing base.
