# SwiftDepot evaluation

SwiftDepot works best for developers and trusted macOS runners that
repeatedly restore the same locked dependencies into independent worktrees.
Keep the cache and worktrees on the same APFS volume where possible.
For a one-off build with no persistent cache, native resolution is simpler
and won both cold restore comparisons below.

## Performance

### Precompiled libraries

The [whitepaper](whitepaper.md) explains how to build remote Swift libraries
before the consumer starts. Use `build --precompiled` when separate worktrees
or different apps repeatedly compile the same targets. Keep an ordinary
incremental build as the comparison for a long-lived worktree.

```sh
mise exec -- cargo build --locked --release
python3 -B scripts/benchmark_precompiled.py --binary target/release/swiftdepot
python3 -B scripts/benchmark_precompiled.py --release-smoke
```

The [test](../scripts/benchmark_precompiled.py) creates local Git packages and
builds executable consumers through Xcode and SwiftPM. The second client adds
a resource package and changes the graph. After removing the producer's
scratch directory and compiler store, the second client must reuse Kit and
Leaf, build only Extra and print the value read from its resource bundle.

An Xcode project then reuses Kit and Leaf from the package build.
It selects a different DerivedData path and, in Debug, lets the project
choose the configuration. It uses Kit only for a class lookup by name.
Without a reference that pulls the object from its static library, the
app built successfully but the lookup failed. The fixture runs the executable and requires the class to be
present. The shorter Release check disables SwiftDepot's compiler cache
and exercises SwiftPM's default product selection. It checks the resulting
executables with `lipo`. Xcode 26 can request both Mac architectures by
default in Release. The precompiled path selects arm64 for both phases.
The fixture prints the number of temporary library builds and the lock
wait for each client. For a single build, `cpu` covers the command through
exit. During the contention check, the process-wide CPU counter covers
the lock holder, both clients, the reader and their verification commands
once as a group. This avoids counting a sibling's CPU time twice.
The second client sets a different native job limit and must still reuse
both libraries.
The replay also checks that an explicit arm64 request and an implicit one
share the same libraries.

The concurrency check removes the prepared libraries and uses a separate
process to lock Leaf. Two clients need Kit, which imports Leaf. The
second client also needs Extra. The test holds Leaf until Extra is
published and both clients have run out of ready work. It checks that
neither client published Kit or kept a lock on Kit or Extra. A third
client imports only Extra. It must reuse the archive, run and print
the value from its resource bundle while the other two are still
waiting. The lock owner then exits without publishing Leaf. Either
waiting client can take over. All three clients together must publish
exactly three libraries for six uses.

The two Kit consumers verify a Swift value, a call through a C target
and a custom compilation condition. A damaged library forces a targeted
repair. A broken app must fail after publication and leave reusable
libraries for the next app. These are correctness checks. The small
fixture's timings depend heavily on tool startup.

The iOS app also built for a generic arm64 phone after the simulator build.
The device build selected its own environment and published 17 libraries.
It reused none of the simulator slices. The unsigned executable reported
the iOS platform, with an arm64 iOS Swift module for each archive. This was
a build check only.

#### Measuring complete apps

We compared signed, optimized builds of [merged #15](https://github.com/gabriel/swift-depot/commit/5fb2296dfdba41affa7ab60f3aacc7f6a6e80c7c)
and [the changes in #16](https://github.com/gabriel/swift-depot/commit/5c7a1b060b3a94575941e3aee6e65f92bfded702).
The app labels and pinned revisions match the [previous study](https://github.com/gabriel/swift-depot/blob/5fb2296dfdba41affa7ab60f3aacc7f6a6e80c7c/docs/evaluation.md#measuring-complete-apps).
A and B are macOS Xcode projects. C and D are SwiftPM executables.
E is an arm64 iOS Simulator build. The local Mac had 10 logical CPUs, 32 GiB of memory, macOS 27.3 and Xcode 27.3.
C ran in a Mac mini guest with 8 logical CPUs, 8 GiB of memory, macOS 27.3 and Xcode 27.2.

We ran SwiftDepot on disposable checkouts with each project's original
lockfile, Debug configuration and native prerequisites. Each measured
command used `--offline --incremental`. We timed through process exit,
excluding downloads and the initial copy of each cache. We inspected
build products without launching, signing or distributing the five
apps. We did launch the synthetic test programs.

An ordinary build and a `build --precompiled` build on #15 primed
each project. Every fresh run used a new scratch directory. The Xcode
projects received an identical copy of the primed compiler store unless
stated otherwise. SwiftPM used its default Swift Build path. Each
matched round rotated through three methods.

1. Ordinary #15 used the native build with no prepared libraries.
2. Precompiled #15 used the stored libraries and plan.
3. Precompiled #16 used the same library bytes and plan.

Every app ran 12 fresh rounds. The first six included an unchanged
build and two edits in the same scratch directory. We added a private
Swift declaration in one file, then changed its value. The harness
restored the original file after each sequence. Each Xcode app also
ran six fresh rounds with an empty compiler store.

Wall time covers the command through exit. Child CPU seconds sum user
and system time from `getrusage`. The hosts also ran other work. We
allowed up to three minutes before starting a trial when the one-minute
load average exceeded six times the CPU count. We retained every round in
each completed series. Compare within rows. The small samples and
shared machines limit how far these results generalize.

#### Paired build results

Here both sides use prepared libraries. All values below are median
seconds for **#15 → #16**. This separates changes in SwiftDepot from the
benefit of having libraries ready in the first place.

| App | Libraries | Fresh (s) | First edit (s) | Second edit (s) | No-op (s) |
| --- | --- | --- | --- | --- | --- |
| A | 14 | 12.63 → 11.69 | 15.99 → 11.37 | 11.44 → 11.40 | 8.34 → 8.19 |
| B | 19 | 18.81 → 19.16 | 19.45 → 16.78 | 11.08 → 11.00 | 5.87 → 5.67 |
| C | 16 | 28.67 → 27.10 | 9.79 → 10.29 | 9.28 → 9.47 | 2.99 → 3.22 |
| D | 2 | 12.44 → 12.27 | 3.03 → 2.98 | 3.01 → 3.00 | 1.44 → 1.48 |
| E | 17 | 20.24 → 20.02 | 27.57 → 23.71 | 14.10 → 13.70 | 5.86 → 5.86 |

The new version finished first in **32/60** fresh pairs,
**15/30** no-ops, **27/30** first edits and
**16/30** second edits. Wins count lower wall time within
each round. Saved percentages compare the two medians. Positive values
mean the later method used less time.

On #16 the native step accounted for
94.4% to
99.2% of no-op time using
each app's median share. This includes configuring the compiler store,
setting up the command and running Xcode or SwiftPM. Median time
outside that step ranged from 32 to
203 ms. Subtract
`stats.build.native_build_ms` from the full wall time in milliseconds to
measure this on your own project.

##### Time from a fresh workspace through two edits

To include the cost of a fresh build, we summed the actual times
for the fresh build, no-op, first edit and second edit in each of the
first six rounds, then compared medians. Both builds used prepared
libraries. All three Xcode projects used less child CPU time in every
round. The two SwiftPM projects had slightly higher medians on #16.
Neither runs the Xcode correction. With libraries ready they also
skip the temporary stage where SwiftDepot now disables indexing.

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 49.82 → 43.46 | +12.8% | 6/6 | 78.0 → 51.0 | +34.7% |
| B | 53.49 → 50.48 | +5.6% | 5/6 | 118.9 → 88.5 | +25.5% |
| C | 56.85 → 57.74 | -1.6% | 1/6 | 140.2 → 144.2 | -2.9% |
| D | 19.71 → 20.08 | -1.9% | 1/6 | 59.4 → 59.7 | -0.6% |
| E | 66.58 → 63.79 | +4.2% | 5/6 | 152.4 → 139.7 | +8.3% |

##### First edit after replay

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 15.99 → 11.37 | +28.8% | 6/6 | 40.2 → 13.9 | +65.4% |
| B | 19.45 → 16.78 | +13.7% | 6/6 | 63.3 → 33.1 | +47.7% |
| C | 9.79 → 10.29 | -5.0% | 3/6 | 16.2 → 17.1 | -5.7% |
| D | 3.03 → 2.98 | +1.6% | 6/6 | 4.8 → 4.7 | +1.2% |
| E | 27.57 → 23.71 | +14.0% | 6/6 | 89.1 → 77.3 | +13.3% |

| App | Swift files | Compile actions | Observed Swift processes | CPU (s) |
| --- | --- | --- | --- | --- |
| A | 35 → 1 | 10 → 1 | 11 → 2 | 40.2 → 13.9 |
| B | 73 → 8 | 10 → 8 | 11.5 → 10 | 63.3 → 33.1 |
| E | 279 → 159 | 15 → 14 | 17 → 16 | 89.1 → 77.3 |

Swift files count primary inputs in the SwiftCompile action log.
An action can be served from cache. We separately sampled descendant
processes about every 100 ms and counted distinct Swift frontend process
IDs. Short-lived processes may escape observation. A no-op had to
preserve the edited file's object, and both edits had to replace it.
SwiftPM does not use Xcode's driver records.

The [incremental correction](whitepaper.md#the-first-edit-after-a-cache-hit)
requires a verified full replay. It leaves partially populated build
records, custom DerivedData and unknown formats to the native driver.
The synthetic [compiler test](../scripts/benchmark_compiled.py) also
changes a function signature and runs the result to check that its
caller was invalidated. On the local Mac two fresh test builds each
replayed all nine inputs. A body edit in one workspace scheduled one
compile action and left the unrelated object untouched. A signature
change in the other scheduled two actions. Both programs printed the
expected results. The test logs wall time, child CPU seconds and the
number of SwiftCompile batch headers.

With `--probe-paths`, the `strict` control leaves compiler caching on
and omits `--incremental`. It checks that SwiftDepot leaves the driver
record alone both on replay and after the first body edit. On Xcode
27.3 the control and the corrected workspace each reported 16 of 16
hits on the fresh build. The first body edit then scheduled three
SwiftCompile actions in the control and one with the correction.
Both executables printed the new value. This small example tests
invalidation and counts work. The timings above come from the apps.

##### A return value as the first edit

Adding a declaration can invalidate other sources. In a separate
six-round Xcode series we put a function in the app before priming the
cache and changed only its three-digit return value after replay. The
signature and file length stayed the same. The harness required unchanged
object timestamps and bytes on the no-op and new bytes after each edit.
Both versions used the same prepared dependencies.

| App | Time (s) | Wins | CPU (s) | Swift inputs | Swift actions | Observed Swift processes |
| --- | --- | --- | --- | --- | --- | --- |
| A | 15.59 → 11.13 | 5/6 | 38.5 → 13.3 | 35 → 1 | 10 → 1 | 11 → 2 |
| B | 23.95 → 13.85 | 6/6 | 60.8 → 16.6 | 73 → 1 | 10 → 1 | 12 → 2 |
| E | 26.07 → 14.64 | 6/6 | 86.2 → 17.6 | 276 → 1 | 12 → 1 | 13 → 2 |

The new build scheduled **one Swift input** in all 18 pairs. It used
less child CPU in every pair and finished sooner in 17. One edit for
A took 34.64 seconds on #16 and 24.98 seconds on #15. Both runs are
included in the medians.

The startup volume filled during the last link of an earlier attempt
at this additional probe for A. We excluded that series, restarted
both primers on the original volume and ran all six rounds again.
The five-app comparison had already finished.

##### Ordinary builds with incremental verification

A separate six-round series tested ordinary #15, ordinary #16 and
precompiled #16 in balanced order on the three Xcode apps. The first
comparison below enables no precompiled libraries on either side.

| App | Fresh (s) | First edit (s) | First edit CPU (s) | Swift files | All four (s) |
| --- | --- | --- | --- | --- | --- |
| A | 16.02 → 15.39 | 13.34 → 10.69 | 35.9 → 13.1 | 35 → 1 | 47.43 → 44.07 |
| B | 23.13 → 23.90 | 20.24 → 17.47 | 62.8 → 34.1 | 73 → 8 | 61.31 → 59.72 |
| E | 26.76 → 26.56 | 25.40 → 23.85 | 86.6 → 75.4 | 279 → 159 | 74.21 → 72.36 |

The first edit finished sooner in all 18 ordinary Xcode pairs.
Fresh builds alone were slower in all six pairs for B. Counting the
fresh build, no-op and both edits still favored #16 in all 18 pairs.
These gains require `--incremental` from the fresh build. They also apply
when `--precompiled` is off.

On #16 alone, ordinary → prepared gave these results in the same series.

| App | Fresh (s) | First edit (s) | Second edit (s) | No-op (s) |
| --- | --- | --- | --- | --- |
| A | 15.39 → 11.81 | 10.69 → 11.12 | 10.27 → 10.60 | 8.01 → 8.11 |
| B | 23.90 → 17.81 | 17.47 → 17.45 | 11.86 → 11.57 | 6.11 → 6.12 |
| E | 26.56 → 19.53 | 23.85 → 22.96 | 14.91 → 13.91 | 6.82 → 6.00 |

##### Checking the iOS edit

All three fresh links for E contained the same 120,799 Swift names.
After the edit, #15 with a primed compiler store scheduled 279 Swift
files and produced 120,809 names, matching a clean build of the edited
app. The #16 replay scheduled 159 files and produced 120,802 names.
Two independent #15 incremental builds started with empty compiler
stores, one ordinary and one with prepared libraries. Both matched #16
on the exact set of inputs and all defined Swift names.

All 32,255 externally visible Swift symbols agreed. We inspected
the 29 names specific to the larger compile and the 22 specific to the
smaller one with `nm -m` and `swift-demangle`. They were non-external
SwiftUI helpers for metadata, witness tables, copies and destruction.
Both outputs included all ten names introduced by the test declaration.
Symbol agreement does not prove identical runtime behavior.

#### How consistent were the savings?

The next table answers a different question. It compares the full
workflow from **ordinary #15 → prepared #16** on fresh workspaces.
It includes skipping work by reusing libraries and excludes the cost of
preparing them. Both the time and CPU columns use 12 matched rounds.

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 16.95 → 11.69 | +31.0% | 12/12 | 38.6 → 16.4 | +57.6% |
| B | 24.19 → 19.16 | +20.8% | 12/12 | 65.8 → 34.1 | +48.1% |
| C | 49.56 → 27.10 | +45.3% | 12/12 | 188.4 → 104.7 | +44.4% |
| D | 12.83 → 12.27 | +4.4% | 9/12 | 48.9 → 48.6 | +0.5% |
| E | 28.04 → 20.02 | +28.6% | 10/12 | 64.3 → 36.0 | +44.0% |

The five primary series included 504 timed builds after priming.
Across 168 prepared #16 builds the harness verified
**2,340** archive uses. No selected module was rebuilt. Across all five apps, each method produced
the same set of defined Swift symbols at the first fresh link. We also
checked both edits in that round. A through D agreed across methods.
The [iOS check](#checking-the-ios-edit) covers E. Each project kept its original
lockfile, package revisions, dynamic library requirements and bundle
contents. The harness also checked the Xcode link commands.

| App | Libraries | Store (MiB) | Fresh Swift symbols | Bundle files |
| --- | --- | --- | --- | --- |
| A | 14 | 25.2 | 58,523 | 33 |
| B | 19 | 43.3 | 129,918 | 35 |
| C | 16 | 43.3 | 167,296 | 49 |
| D | 2 | 0.9 | 15,183 | 0 |
| E | 17 | 32.9 | 120,799 | 114 |

#### First use and empty compiler caches

First use must pay to create a plan and publish libraries.
The [first fills](#first-fills) below measure that work. Here the library
store was prepared but each Xcode invocation got a fresh compiler cache.
Every app ran six rounds of **ordinary #15 → prepared #16**.

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 34.47 → 20.06 | +41.8% | 6/6 | 153.5 → 50.2 | +67.3% |
| B | 53.08 → 35.59 | +33.0% | 6/6 | 290.3 → 136.3 | +53.0% |
| E | 53.63 → 32.70 | +39.0% | 6/6 | 259.8 → 138.1 | +46.8% |

With both versions using prepared libraries, the same six rounds gave the following times.

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 20.14 → 20.06 | +0.4% | 2/6 | 50.3 → 50.2 | +0.2% |
| B | 37.20 → 35.59 | +4.3% | 4/6 | 137.2 → 136.3 | +0.7% |
| E | 33.17 → 32.70 | +1.4% | 4/6 | 137.4 → 138.1 | -0.5% |

#### First fills

Each app ran four rounds of **precompiled #15 → precompiled #16**
under each of two conditions, alternating which version went first.
For a solo fill, the app had a fresh workspace, no library plan or
prepared libraries and its existing package inputs. Xcode used its
primed compiler cache. Each version had to issue exactly one dependency
build, publish every selected library and build the consumer.

| App | Wall (s) | Saved | Wins | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| A | 31.36 → 34.66 | -10.5% | 0/4 | 74.0 → 75.2 | -1.7% |
| B | 35.79 → 36.88 | -3.1% | 1/4 | 80.8 → 81.4 | -0.7% |
| C | 50.81 → 50.59 | +0.4% | 3/4 | 193.1 → 186.8 | +3.3% |
| D | 22.96 → 20.67 | +10.0% | 4/4 | 72.1 → 62.5 | +13.4% |
| E | 41.43 → 41.94 | -1.2% | 1/4 | 84.9 → 85.5 | -0.7% |

A's first four fills all took longer on #16. Most of the difference
was in the final app build (15.69 → 19.69 seconds). We repeated the
comparison at a different time, reversing the starting order and
requiring the same 14 libraries and 310 Swift inputs. Across eight new
pairs the whole fill took 31.03 → 30.50 seconds. #16 finished sooner in
five. The final app build took 15.75 → 15.85 seconds. These two series
give no clear direction for a solo fill.

For the controlled wait, we restored the plan and held all keys in
its first product, sorted by package identity and product name. Ten
seconds after the first build or wait message we supplied the verified
libraries and released the locks. This models a producer that occupies
no CPU. Every app with independent work had to start it before the
release, then join the held results. D had no independent work.

| App | Keys held | Independent | Wall (s) | Wins | CPU (s) | Lock wait (s) |
| --- | --- | --- | --- | --- | --- | --- |
| A | 1 | 13 | 28.08 → 29.60 | 1/4 | 71.1 → 72.0 | 0.00 → 0.00 |
| B | 1 | 18 | 29.68 → 30.21 | 1/4 | 74.2 → 74.4 | 0.00 → 0.00 |
| C | 6 | 7 | 58.78 → 55.52 | 4/4 | 200.5 → 182.2 | 0.00 → 0.00 |
| D | 2 | 0 | 23.06 → 22.96 | 3/4 | 49.6 → 49.4 | 10.01 → 10.01 |
| E | 1 | 16 | 35.41 → 35.30 | 2/4 | 77.8 → 78.5 | 0.00 → 0.00 |

#### Concurrent builds

A and B used their own lockfiles and private workspaces with matched
build settings. Their 33 uses required 28 distinct library recipes. The
five common entries matched in source identity, imported revisions,
build environment and archive bytes. Seven more names occurred in both
graphs with different pinned inputs and stayed separate.

Each row below has six matched rounds. We timed both processes
through the last exit and summed child CPU time. The first two rows use
empty library stores, with empty and primed compiler stores respectively.
The third starts A after B claims the shared libraries. The edit sequence
uses prepared libraries and primed compiler entries. Unless explicitly
stated both sides use `build --precompiled`.

| Both apps | Wall (s) | Wins | Wall saved | CPU (s) | CPU saved |
| --- | --- | --- | --- | --- | --- |
| First fill | 77.45 → 76.55 | 4/6 | +1.2% | 394.5 → 386.3 | +2.1% |
| Primed first fill | 39.38 → 39.69 | 3/6 | -0.8% | 147.2 → 146.1 | +0.8% |
| B claims first | 79.30 → 78.37 | 4/6 | +1.2% | 398.1 → 390.8 | +1.8% |
| Prepared, empty compiler store | 37.59 → 36.69 | 5/6 | +2.4% | 181.1 → 178.3 | +1.5% |
| Prepared, primed | 21.33 → 22.30 | 1/6 | -4.5% | 80.1 → 78.8 | +1.6% |
| No changes | 10.15 → 9.93 | 2/6 | +2.2% | 13.5 → 13.6 | -0.6% |
| First edit | 24.05 → 19.43 | 6/6 | +19.2% | 81.7 → 49.7 | +39.2% |
| Second edit | 13.71 → 13.65 | 3/6 | +0.4% | 31.4 → 31.1 | +1.3% |
| Six and four jobs | 83.99 → 86.29 | 2/6 | -2.7% | 388.0 → 371.0 | +4.4% |
| Job limit in isolation | 91.16 → 93.39 | 3/6 | -2.5% | 396.1 → 398.3 | -0.5% |

In the six-and-four job comparison, A requested six Xcode jobs and B
requested four. The harness checked the requested count on every native
app and dependency invocation. #15 put A and B in separate environments
and published 33 libraries. #16 published 28 and reused five. A user
limit still takes precedence over the automatic one.

The last row isolates the automatic job limit. It compares
a diagnostic build with the [measured source](https://github.com/gabriel/swift-depot/commit/5c7a1b060b3a94575941e3aee6e65f92bfded702).
The control changes one line in `overlap_jobs` to return `None` for eligible batches.
The automatic limit applied to an overlapping Xcode library build in
all six trials. We saw fewer Swift frontends in five pairs and fewer
Clang module cache misses in all six. Wall time and CPU time each
improved in three pairs. The median paired change was 0.15 seconds
slower. The first series showed no consistent elapsed-time benefit.

We repeated the comparison in the opposite starting order at a
different time. The one-minute load average at launch had a median
of 38.9 in the first series and 28.0 in the repeat on this ten-core
Mac. In six new pairs the median wall time went from 81.57 to 81.36
seconds, with four wins. Child CPU time fell from 415.42 to 405.09
seconds and observed Swift frontends fell from 724.5 to 692.5.
Both fell in every new pair. Across the two series, the more reliable
effect was fewer Swift processes (11 of 12 pairs). The automatic
limit improved elapsed time in seven of 12 pairs.

##### What the compiler did

| Both apps | Library runs | Swift processes | Metal actions | PCM misses | Peak | Over (s) |
| --- | --- | --- | --- | --- | --- | --- |
| First fill | 3 → 3 | 712 → 681 | 66 → 33 | 572.5 → 544 | 20 → 17 | 12.0 → 10.7 |
| Primed first fill | 3 → 3 | 19.5 → 18.5 | 66 → 33 | 0 → 0 | 10.5 → 10 | 0.1 → 0.0 |
| B claims first | 3 → 2 | 699 → 680 | 66 → 33 | 574 → 558 | 20 → 20 | 12.7 → 8.4 |
| Prepared, empty compiler store | 0 → 0 | 264 → 259.5 | 33 → 33 | 241 → 241 | 20 → 20 | 6.9 → 6.5 |
| Prepared, primed | 0 → 0 | 13 → 13.5 | 33 → 33 | 0 → 0 | 11 → 11 | 0.1 → 0.1 |
| No changes | 0 → 0 | 0 → 1 | 0 → 0 | 0 → 0 | 0 → 1 | 0.0 → 0.0 |
| First edit | 0 → 0 | 13 → 11.5 | 0 → 0 | 0 → 0 | 12 → 9 | 4.3 → 0.0 |
| Second edit | 0 → 0 | 4 → 4.5 | 0 → 0 | 0 → 0 | 4 → 4 | 0.0 → 0.0 |
| Six and four jobs | 2 → 3 | 667.5 → 671 | 66 → 33 | 542 → 552 | 10 → 10 | 0.0 → 0.0 |
| Job limit in isolation | 3 → 3 | 741.5 → 690 | 33 → 33 | 575 → 533.5 | 20 → 19 | 14.8 → 12.6 |

Library runs count native dependency invocations. Swift processes
count observed Swift frontends. Metal actions count shader compilation.
PCM misses count explicit Clang module generation actions immediately
followed by a reported cache miss. Peak is the highest observed number
of live compiler processes in each trial. Over is the time with more
live compilers than logical CPUs, including processes awaiting work.
Neither measure is a CPU utilization percentage.

| Condition | A (s) | B (s) | Total lock wait (s) |
| --- | --- | --- | --- |
| First fill | 52.22 → 49.48 | 77.45 → 76.55 | 4.36 → 0.00 |
| Primed first fill | 31.04 → 30.83 | 39.38 → 39.69 | 0.18 → 0.00 |
| B claims first | 69.12 → 68.38 | 79.30 → 78.37 | 14.47 → 26.22 |

When B claimed first, A had four libraries ready and five more to
build after the shared work finished. Waiting once let A build all nine
together in each of the six rounds. The peak stayed at 20 observed
compilers. Time with more than ten live compilers fell from 12.7 to
8.4 seconds at the median. Both apps finished less than a second sooner.
With explicit job limits, sharing five more libraries reduced child CPU
time in all six pairs but improved elapsed time in only two.

##### Repeating the concurrent edits

One priming pass built A and then B with #15. We kept the
libraries fixed, primed a copy of the compiler store once more and ran
another six pairs with the starting order reversed. Fresh misses count
Xcode cache misses on the two builds before the edit. The remaining
columns cover the first edit in both apps together.

| Passes, path | Fresh misses | Edit inputs | Swift processes | Edit (s) | Wins | CPU (s) |
| --- | --- | --- | --- | --- | --- | --- |
| One, moved | 12 → 12 | 74 → 9 | 13 → 11.5 | 24.05 → 19.43 | 6/6 | 81.7 → 49.7 |
| Two, moved | 12 → 12 | 74 → 9 | 13.5 → 11 | 22.10 → 18.21 | 6/6 | 81.0 → 49.3 |
| Two, fixed | 0 → 0 | 108 → 9 | 22 → 12 | 24.71 → 18.37 | 6/6 | 105.3 → 48.9 |

We gave each build a new scratch directory. The first two series
also moved the shared cache. The third used the same compiler entries
as the second, restored to their original path. A separate four-build
control crossed two cache locations with two scratch locations. For A,
both runs at the original cache path gave 99 hits. Both at the other
path recorded 12 misses. The command stored under the precompiled
header key included the absolute cache path in `-Xcc -fcas-path`.
The two command records matched after replacing that path alone.

At the fixed path both projects replayed all their compiler tasks.
For the first edit Xcode scheduled **108 → 9 Swift inputs** across
20 → 9 compile actions. The observed Swift frontend count fell from
22 to 12 and peak live compilers fell from 20 to nine. Time with more
live compilers than logical CPUs fell from 7.70 seconds to zero.
Paired wall savings ranged from 5.90 to 6.85 seconds with a median of
6.42 seconds.

| Fixed cache path | Both done (s) | Child CPU (s) | Wall wins |
| --- | --- | --- | --- |
| Fresh build | 18.80 → 19.02 | 52.20 → 52.31 | 2/6 |
| No changes | 8.68 → 8.79 | 13.16 → 13.24 | 3/6 |
| First edit | 24.71 → 18.37 | 105.27 → 48.93 | 6/6 |
| Second edit | 12.30 → 12.19 | 30.11 → 30.01 | 4/6 |
| All four commands | 64.56 → 58.47 | 200.71 → 144.48 | 6/6 |

The last row takes the median of the six measured sequence totals.
The first edit accounted for most of the saving. The fresh build and
unchanged build had slightly higher median times.

##### Cost of creating libraries

The following six-round comparison used an empty compiler store
in every case. The precompiled rows use #16. Timings exclude preparing
the stores copied into the final row.

| Starting condition | Both done (s) | CPU (s) | Libraries built | Reused |
| --- | --- | --- | --- | --- |
| Ordinary #15 | 59.04 | 392.8 | — | — |
| Separate library keys | 75.66 | 424.5 | 33 | 0 |
| Shared, empty | 76.55 | 386.3 | 28 | 5 |
| Shared, prepared | 36.69 | 178.3 | 0 | 33 |

Different environment IDs forced the separate-key case. The shared
case required a single producer for each of the five common recipes and
identical archive bytes in both clients. The [previous scheduler
comparison](https://github.com/gabriel/swift-depot/blob/5fb2296dfdba41affa7ab60f3aacc7f6a6e80c7c/docs/evaluation.md#concurrent-builds) measured the change from #14
to #15 on these projects.

#### Earlier experiments with aligned revisions

[Before this scheduling change](https://github.com/gabriel/swift-depot/blob/c1dc4bb1039e0eba4ac7723177219cc014bff977/docs/evaluation.md#concurrent-builds),
we aligned two revisions in a disposable copy of B with A. B reused 12
of its 19 libraries, up from five. We also built D through an Xcode
package scheme to match A's build engine. A direct dependency had the
same commit in both projects but imported different revisions of another
library. Both libraries stayed separate. Aligning the imported revision
in a temporary copy of D let it reuse both. The measured builds above
used each app's original pins.

### Cross-project reuse

Run the [revision benchmark](../scripts/benchmark_revisions.py) from the
repository root on Apple Silicon. It builds real executables against
temporary Git repositories. No app sources, network remotes or global
package settings are needed.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_revisions.py
# Also require full reuse on a toolchain that supports relocated outputs
python3 scripts/benchmark_revisions.py --require-hits
```

The first two clients have different names, lockfiles and graph IDs. The
second adds an unrelated dependency. Both use a Swift library called Kit,
a C target in the same repository and a separate Swift dependency called
Leaf. Every build uses new private directories. Each backend starts with
an empty compiler store. The last two builds use offline restores. The
script prints elapsed seconds and child CPU seconds for each build,
excluding the checks that run the resulting program.

On an M2 Pro running Xcode 27.3 and Swift 6.4.4, the following counts were
reported for the **Kit repository alone**. Xcode counts the C compilation
and two Swift jobs. The opt-in SwiftPM mode reports only the two Swift jobs.

| Build | Xcode hits | SwiftPM hits | Expected behavior |
| --- | ---: | ---: | --- |
| First client | 0 / 3 | 0 / 2 | Compile Kit and Leaf. |
| Second client | 3 / 3 | 2 / 2 | Replay both packages and compile the new dependency. |
| New Kit commit with identical sources | 0 / 3 | 0 / 2 | Rebuild Kit and reuse Leaf. |
| Fork of Kit at the original commit | 0 / 3 | 0 / 2 | Keep repositories separate even at the same Git revision. |
| Original Kit with a changed Leaf API | 1 / 3 | 0 / 2 | Rebuild the Swift importer. The C input stays compatible. |
| Change just the C header | 0 / 3 | 0 / 2 | Both executables change their output from 42 to 48. |
| Add a Swift compilation condition | 1 / 3 | 0 / 2 | Select the alternate code path. |
| Return to the second client's original settings | 3 / 3 | 2 / 2 | Reuse the earlier result and print the original values. |

The script checks lock bytes, workspace revisions, the virtual source path
or its physical fallback, and each executable's output. On macOS it also
verifies SwiftPM debug symbols. Use `--backend xcode` or `--backend swiftpm`
to isolate a backend. Reuse depends on the toolchain. See the
[older Xcode measurements](#compiled-builds) before enabling strict hit
checks on a runner.

The [Xcode 26.6 and Swift 6.3.3 run](https://github.com/gabriel/swift-depot/actions/runs/53040456821)
produced the expected outputs but replayed just 1 of 3 Kit jobs in the
second Xcode client and 0 of 2 in SwiftPM. Use `--explain-keys` to compare
the compiler inputs for Leaf, which has a single Swift file and no package
imports. The diagnostic checks both the client change and the flag change.
When the toolchain exposes the records through `llvm-cas`, it lists differing
options and module counts without printing the compiler command or local
paths. The diagnostic only inspects this temporary benchmark's store.

#### How the key works

Each verified checkout already has a source ID derived from the exact HTTPS
URL and 40-character Git commit. SwiftDepot maps its private path to
`/^swiftdepot/<source_id>` for compilation. The ID is independent of the
consuming app, manifest, complete lockfile and scratch path. Repository
forks remain distinct even at the same commit. Both the long and short
spellings of macOS temporary paths are mapped when they identify the same
directory. Xcode's generic project mapping can also match a package, so
SwiftDepot puts the revision mapping last for Swift and first for Clang.

This gives the native compiler a stable input path. It still computes the
final cache key using source contents, its own version, the target, options,
generated inputs and imported modules. A whole-graph key would discard
good work when an unrelated pin changes. A commit alone would miss changes
to imported APIs. Linked apps and build databases stay private. Logs only
feed diagnostics. They never authorize reuse.

With `--json-stats build --cache-remarks`, compare `stats.build.dependencies`
across the two reports. The `source_id` matches the corresponding source
entry in `cache inspect --json`. A pin's `replay` counts attributable Swift
or Clang remarks. Xcode batches source files and can also report SDK jobs
separately. Per-pin totals can therefore differ from file counts or Xcode's
overall total. An absent count gives no evidence of a hit or a miss.

### Compiled builds

Run the [Xcode package benchmark](../scripts/benchmark_compiled.py) on
Apple Silicon from the repository root. It creates Git repositories locally,
builds one executable package with four library dependencies, and removes
the remotes after the first build.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_compiled.py --runs 4 --pins 4 --files 20
```

On an M2 Pro with 32 GiB of memory, macOS 27.3, Xcode 27.3 and Swift 6.4.4,
the first build took 4.757 s with no cached compile tasks. Subsequent trials
used a warm dependency store and different package and DerivedData paths.
Both modes ran `swiftdepot --offline --incremental build package . --scheme Client`
with the same cache and private scratch settings. The control used
`--no-compiler-cache` and `COMPILATION_CACHE_ENABLE_CACHING=NO`. Trial order
alternated. The timer includes CLI startup, verification, Xcode and linking.
The script checks the lockfile, all workspace revisions, the dependency
fingerprint and executable output after timing.

| Fresh build | Cache off | Cache on | Compiler hits |
| --- | ---: | ---: | ---: |
| 1 | 4.084 s | 3.477 s | 54 / 54 |
| 2 | 4.041 s | 3.482 s | 54 / 54 |
| 3 | 4.094 s | 3.451 s | 54 / 54 |
| 4 | 4.001 s | 3.454 s | 54 / 54 |
| Median | 4.063 s | 3.466 s | |

This saved **15%** of fresh build time in this fixture. A client
edit took 1.829 s with caching off and 1.799 s with it on. Both executables
printed the new value. The two changed compilation jobs missed as expected.
A hit count only covers eligible compile jobs. In a small or unchanged
build the time spent starting Xcode, loading manifests, running scripts
and linking can dominate. Measure your workload before choosing a backend.

The default build path caches compiler results. Each build uses a private workspace
and native build database. A new graph can resolve and compile in a
single process at its final path. A failed first build removes that new
workspace without publishing a graph. When an existing workspace survives
a cache clear, a separate resolver reconstructs the receipt inputs before
SwiftDepot checks the surviving files. A failed build never deletes an
existing workspace. Build scripts still run with the caller's privileges.

Xcode sometimes uses `/var` in prefix mappings and `/private/var` for the
same Swift package sources. In a two-package test this produced 6 hits out
of 14 even when all inputs were unchanged. After checking that the shorter
system path resolves to the private package directory, SwiftDepot supplies
the alternate source mapping too. The same test then reported 14 hits.

Xcode can also pass the app workspace as the compiler's working directory
for a dependency. Mapping the dependency project alone left that path
specific to one worktree. In a separate two-package trial, moving the
client reduced reuse from 14 hits to 6. Mapping `$(WORKSPACE_DIR)` for
both Swift and Clang restored all 14 hits after the move.

Generated Clang module maps have a separate path. Xcode can place them
under `$(PROJECT_TEMP_ROOT)/GeneratedModuleMaps`, outside each target's
project directory. A miss for one precompiled module can invalidate every
Swift job that imports it. SwiftDepot maps the intermediates root for
both compilers, including the alternate spelling of a temporary directory.

After the timing trials, the benchmark copies the client into a different
worktree, removes the original and recompiles with a changed Swift condition.
It runs each executable and checks its output, `#fileID` and `#filePath`.
On Xcode 27.3, project prefix mapping preserved `Client/main.swift` as
the file ID and produced `/^src/Sources/Client/main.swift` as the path.
The control without mapping reported the new physical source location.

Compiler hits vary between Xcodes. On the [Xcode 26.6 runner](https://github.com/gabriel/swift-depot/actions/runs/52901875431)
the smaller fixture reused 14 of 14 jobs at fixed paths and 4 of 14
after changing only DerivedData. The Swift driver had the source and
workspace mappings but lacked the product and intermediate output
mappings seen on Xcode 27.3. [Supplying both mappings explicitly](https://github.com/gabriel/swift-depot/actions/runs/52903284278)
still yielded just 2 of 12 hits after moving the outputs and 12 of 12
at fixed paths. The module map fix above targets the intermediate
directory. On Xcode 26, keep a stable private scratch and DerivedData
path per worktree. Run the diagnostic before estimating savings.

```sh
python3 scripts/benchmark_compiled.py --runs 1 --pins 2 --files 3 --probe-paths
```

The diagnostic prints the active toolchain and the cache and prefix
mapping options Xcode gave the Swift driver. After the timed comparisons,
it clears all build outputs and tests a rebuild at the same paths, then
changes only DerivedData and only the package directory in turn.
Compare the hit counts with the same-path result. A passing correctness
check alone gives no guarantee of a high hit rate.

The last probe creates a C library and a Swift executable that imports
its header. It changes both private paths, then edits the header without
changing the Swift source. On Xcode 27.3 the fresh build went from 3 of
6 hits to 6 of 6 with the intermediate directory mapped. The executable
printed 42 before the edit and 43 after it.

Ordinary `build package` leaves the SwiftPM engine unchanged. Forcing cache
flags through the default Swift Build engine on Swift 6.4.4 reproduced
[SwiftPM issue #10562](https://github.com/swiftlang/swift-package-manager/issues/10562).
For compatible standalone packages, prefer an Xcode scheme. As an explicit
alternative, `build --swiftpm-compiler-cache package .` selects SwiftPM's
deprecated `native` engine, enables explicit modules and maps the package
working directory as well as the pins. Swift stores that working directory
even for a job compiling a dependency. The compiler uses a separate store
under `CompilationCache.noindex/swiftpm`. During that build a temporary
[Swift driver tool override](https://github.com/swiftlang/swift-driver/blob/main/Sources/SwiftDriver/Toolchains/Toolchain.swift)
passes the store to `dsymutil -cas` so debug symbols can resolve cached
module references. No global configuration changes.

### Incremental builds in v0.2.2

On the M2 Pro described below, a warm standalone package spent most of
its restore time starting the Swift driver. Checking the active compiler
and reusing its last version output cut that stage from 141 ms to 6 ms.
The default also streams files through a reusable 64 KiB buffer, uses the
updated `sha2` implementation and checks local frameworks in parallel with
the private workspace. The digest format stays the same.

The table shows medians from 12 rounds with the published v0.2.1 binary
and the [release-mode build of PR #8](https://github.com/gabriel/swift-depot/pull/8)
that introduced the v0.2.2 performance changes. All columns use the same
primed scratch path.
The last column opts in to reusing previously verified tree digests.

| Warm operation | v0.2.1 | v0.2.2 default | With `--incremental` |
| --- | ---: | ---: | ---: |
| Toolchain lookup, 6 pins | 140.6 ms | 6.1 ms | 6.4 ms |
| Restore, 6 pins × 100 files | 158 ms | 21 ms | 14 ms |
| Restore, 12 pins × 500 files | 225 ms | 88 ms | 21 ms |
| Restore and build unchanged client, 6 pins | 1.382 s | 1.233 s | 1.235 s |
| Restore and build after one source edit, 6 pins | 1.631 s | 1.495 s | 1.517 s |

Toolchain lookup is included in restore time. Each total is the median of
paired restore and build times. The native build dominated the small
fixture. Skipping content reads saved time during restore, but the default
had slightly lower median totals in both build tests. Start with the default
and measure your own end-to-end build, especially for small graphs.

To repeat the comparison, set `BASELINE` to the extracted
[v0.2.1 executable](https://github.com/gabriel/swift-depot/releases/tag/v0.2.1).
Omit `--baseline` to compare the two verification modes alone.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_incremental.py --baseline "$BASELINE" --runs 12 --build
python3 scripts/benchmark_incremental.py --baseline "$BASELINE" --runs 12 --pins 12 --files 500
```

The script creates local Git remotes, resolves the lockfile, then lets the
baseline fill a single cache. After warm-up it cycles through all six orders.
Each restore runs offline in a new process. The script checks the original
graph ID, fingerprint, revisions, lockfile, package path and reuse counters.
With `--build` it runs `swift build --force-resolved-versions` directly on
the restored path. It runs the client outside the timed interval to check
the result, including after each edit to `main.swift`. The last columns
show child CPU milliseconds for the restore and, with `--build`, the
native build. CI checks the behavior without imposing a timing threshold.

### SwiftPM comparison

The comparison used the same PR #8 build with full content
checks on an Apple M2 Pro with
32 GiB RAM, APFS, macOS 27.3, Xcode 27.3, Swift 6.4.4, Git 2.55.0 and
Rust 1.100.0. Run the following from the repository root with Python 3 and
the development toolchain installed.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark.py --runs 7
python3 scripts/benchmark.py --runs 3 --pins 12 --files 500
```

Each row shows median wall time. The percentage compares SwiftDepot with
native SwiftPM for that row. Positive values mean more time spent.

| Workload | State | SwiftDepot | SwiftPM | Difference |
| --- | --- | ---: | ---: | ---: |
| 6 pins × 100 files | Empty caches | 1.368 s | 1.261 s | +8% |
| | Warm caches, new workspace | 0.087 s | 0.475 s | −82% |
| | Warm caches, same workspace | 0.020 s | 0.282 s | −93% |
| 12 pins × 500 files | Empty caches | 2.798 s | 2.529 s | +11% |
| | Warm caches, new workspace | 0.605 s | 1.076 s | −44% |
| | Warm caches, same workspace | 0.085 s | 0.287 s | −70% |

Empty caches cost an additional 107–269 ms in these trials. On the larger
fixture, creating private copies was the most expensive part of a fresh
warm restore. Copy-on-write can save data blocks, but traversing
directories, creating files and reading every verified byte still costs time.

### What the comparison measures

- The script creates one-commit Git repositories with 4 KiB generated Swift
  files and uses SwiftPM to produce a real lockfile. Git redirects the HTTPS
  names to temporary local repositories and only allows file transport.
- Each tool starts each trial with a separate home and empty tool caches.
  Within a trial the second run changes scratch paths and the third reuses
  the second path. Tool order alternates. The OS file cache stays warm.
- Timing includes process startup and the restore itself. The baseline is
  `swift package --scratch-path PATH --force-resolved-versions resolve`.
  SwiftDepot uses six workers and `--json-stats`. Outside the timed region,
  the script checks locked revisions, an unchanged lockfile and the expected
  fetch, resolution and reuse behavior.
- These operations serve the same build preparation goal with different
  checks. SwiftDepot verifies cached files and can skip manifest evaluation.
  The numbers exclude compilation, network latency, XCFramework downloads
  and CI cache transfer. They do not measure an end-to-end Xcode speedup.

For a project-specific trial, time both restore and full build separately.
Use the same toolchain, lockfile and machine, give each tool a fresh private
workspace, then repeat with a warm cache. Record `stats.fetched_pins`,
`stats.native_resolution` and `stats.reused_workspace` alongside the times.
Include the cost of saving and restoring a CI cache before deciding to keep it.

## Architecture and correctness review

| Area | What works | What still matters |
| --- | --- | --- |
| Inputs (`src/swiftpm.rs`) | Raw input bytes and toolchain identity make cache decisions reproducible. Changing a versioned root manifest now invalidates a standalone graph. | All versioned candidates participate, even inactive ones. Formatting changes can also miss. Environment variables and arbitrary files read by manifests are outside this key. |
| Source reuse (`src/pins.rs`) | A URL and commit identify one shallow source entry. Different graphs can reuse unchanged pins. | A Git host must allow fetching the pinned commit. A package needing tags, submodules or history should use native resolution. |
| Workspace integrity (`src/store.rs`) | Hashes cover paths, bytes, executable bits and relative symlink targets. Private copies isolate edits. | Empty directories and Git's mutable index are excluded. Git objects and configuration are included, so different Git storage representations can invalidate a receipt even for the same revision. |
| Native boundary (`src/swiftpm.rs`) | The resolver owns manifest evaluation and remote archive checksums. The CLI now applies identical path checks before caching and replaying artifact records. | Workspace state is coupled to SwiftPM v7. A new layout should fail closed until tested. A local digest cannot authenticate a cache supplied by an untrusted writer. |
| Concurrency (`src/main.rs`) | Locks guard each destination, graph fill, source and artifact. Processes waiting for a fill now release the graph lock before copying an already published result. | Each process owns its worker pool. Several simultaneous worktrees can still compete for disk bandwidth. Never clear a live cache. |
| Native builds (`src/build.rs`) | By default a locked Xcode or SwiftPM build can fill the dependency cache in one invocation. Prefix mappings allow Xcode to replay compiler output across private directories. | Xcode still loads the package graph. A cold fill holds the graph lock through the first build. Linked products, script results and DerivedData stay in the worktree. |
| Precompiled libraries (`src/build/precompiled/`) | Preparation uses the native target graph, groups ready products and publishes verified libraries before starting the app. Waiting clients release their library locks first. | Assumes stable pinned inputs and conventional manifests. The PIF format and product layout are toolchain-specific. Unsupported inputs can add planning time before a source build. |
| Integration and releases | Tests cover offline restores, corruption, failed publication, concurrent worktrees, cache eviction and a Swift build after removing the remote. CI also runs the archived executable against two packages. | CI tests a generated XCFramework and a two-project workspace on the oldest and newest eligible Xcodes installed on the runner. The archive is seeded locally, so the test excludes HTTP and authentication. |

The review reproduced a stale hit by adding `Package@swift-6.swift` with
a different dependency to an already restored package. SwiftPM selected the
new dependency while the previous CLI returned the old directory. The new
key includes filenames and contents and rechecks them during restore.
Version 0.2.0 also changes the source and graph keys for all projects to
isolate checkouts created with the new Git configuration.

An Xcode fixture also returned an artifact path containing `..` that resolved
inside the workspace. The old reader could publish that record before the
writer rejected it. Regression tests now require an offline miss after this
failure, a linked state file, a bad checksum or mismatched pins.

## Profiling restores

Use the current release build to reproduce the following experiments. The
benchmark prints wall times in seconds and stage medians in milliseconds.
With `--worktrees`, compare the longest lock wait with the elapsed time
and total child CPU seconds across all simultaneous restores.
Each individual CLI report uses `stats.elapsed_ms` and `stats.timings_us`.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark.py --runs 3 --pins 12 --files 500 --jobs 6 --worktrees 3
python3 tests/xcframework.py target/release/swiftdepot --payload-mib 64
```

The following earlier observations predate the incremental improvements.
They come from three trials per workload on the same M2 Pro under heavy
concurrent load. Treat them as examples of interpreting the counters.

| Workload | Observation | What to try |
| --- | --- | --- |
| 12 pins, 6,000 files, fresh warm-cache restore | Median wall time was 1.203 s. Workers spent a cumulative 4.003 s copying and 1.213 s hashing. | Compare `--jobs 1`, `--jobs 3` and `--jobs 6` on the same volume. Reuse scratch when possible to skip copying. |
| Three simultaneous worktrees, empty shared cache | All three finished in a median 8.762 s. The longest cumulative lock wait per trial had a median of 6.808 s. Each trial fetched 12 pins in total and resolved once. | Populate the shared graph before launching dependent jobs if the wait is on their critical path. |
| One XCFramework with a 64 MiB static library payload | Median internal elapsed time was 5.782 s cold, 520 ms for fresh offline scratch and 314 ms in place. On fresh scratch, verification took 484 ms and copying took 16 ms. | Check artifact size and storage throughput. Increasing the pin worker count cannot split a single artifact tree across workers. |

Worker times accumulate across tasks. A summed copy time greater than wall
time is expected when several copies overlap. The counters cover toolchain
lookup, lock acquisition, Git fetch and checkout, tree copies, hashing and
native resolution. Process startup, graph parsing and miscellaneous file
operations also contribute to elapsed time. Keep the six-worker default
until measurements on your own runners support changing it.

### What an incremental restore verifies

The version hint lives in `<cache>/.swiftdepot-swift-version`. For the
system Swift launcher, `xcrun --find swift` selects the current compiler on
each invocation. The hint binds the exact version output to the selected
driver and frontend, their file metadata, host version, architecture and
SDK settings. A miss runs `swift --version` and checks the selection again
before recording a result. A wrapper, a custom toolchain or a driver
override bypasses the hint. Xcode projects keep their existing lookup via
`xcode-select` and the selected Xcode's version property list. SwiftDepot
reads the XML in process and falls back to `xcodebuild -version` for
unrecognized layouts. It retains parsed local package references only for
the current invocation, keyed by the project bytes. It still rereads the
project, referenced manifests, lockfile and scheme inputs.

With `--incremental`, SwiftDepot records a small set of digests in
`<scratch>/<graph_id>.verified` under the private workspace lock. Each
entry binds the expected content digest to sorted paths, symlink targets
and file metadata. The scan includes device, inode, size, mode and
nanosecond modification and change times. As in a normal restore, it
ignores empty directories and Git's mutable index.

- The first run takes each file's metadata from the same open file used
  for content verification. Later metadata scans distribute directories
  across the worker pool and sort paths in the same order as the full walk.
  This preserves existing verification hints and content digests.
- Subsequent runs still validate
  workspace records, locked pins and symlink containment. Missing or changed
  entries trigger a full check of the affected tree.
- A metadata match assumes a trusted local filesystem whose file identities
  and change times reliably distinguish edits. Use the default if another
  writer can preserve or roll back this information.
- Neither hint changes the graph ID, receipt format or fingerprint. Both
  are disposable and replaced atomically. Deleting them only costs a fresh
  probe or a full verification. The counters in `--json-stats` include the
  time spent scanning metadata in `timings_us.verification`.

### Binary integration test

The test builds a C static library and packages it with
`xcodebuild -create-xcframework`. It places the ZIP in a temporary SwiftPM
download cache under a remote URL and creates a local Git repository. The
first manifest has a deliberately wrong checksum. The test requires Xcode
to reject it and SwiftDepot to leave no usable graph. A second manifest
specifies the correct checksum. After native resolution, the test removes
the Git remote and download cache, restores offline into a new scratch
directory, builds the client, checks that it prints `42` and confirms an
edit to the restored framework is detected. A second cache exercises
`build xcode` with one cold build, a new offline workspace and an edit
that makes the executable print `43`. The test also builds a standalone
SwiftPM client with a symlink to a local XCFramework. It moves the client, restores
offline and checks the executable's output and fingerprint after compilation.
The optional payload pads the compiled library. The benchmark excludes compilation and ZIP creation.

### Workspace invalidation

For a shared `.xcworkspace`, the CLI reads the workspace lockfile and XML,
follows project references through groups and hashes their project files
and shared schemes. It also hashes workspace-level shared schemes. Sorting
scheme filenames and using the XML reference order keeps equivalent
relative checkouts independent of their absolute locations. Even inactive
shared scheme edits invalidate the graph. Unsupported location kinds, a
missing project, malformed XML and nested workspaces fail before fetching.
Use native resolution for user-specific schemes and local packages listed
directly in the workspace XML. The CLI reads relative local package references
in the individual project files.

### Compatibility checks for v0.2.0

Five application dependency graphs exposed several differences between the
original fixtures and actual builds. These cases now have focused regression
tests in [tests/restore](https://github.com/gabriel/swift-depot/tree/v0.2.0/tests/restore).

| Condition | Previous result | What to verify now |
| --- | --- | --- |
| Git's filesystem monitor is enabled globally | A live socket appeared in a source checkout, or native resolution waited on the daemon's inherited pipes. | The managed repositories and resolver subprocesses disable the monitor. The user's Git settings stay intact. |
| A dependency contains an unused gitlink and no `.gitmodules` | Installation stopped as if a submodule needed fetching. | The directory stays empty. A configured submodule still requires the native client. |
| A project references a local package | SwiftPM could add a valid `fileSystem` record to the locked Git dependencies, causing a layout error. | The exact local record must match a declared package. The Git pins, revisions and remaining v7 fields must still match. |
| Local and remote XCFrameworks coexist | The reader expected every binary to be a verified download. | Local binaries must be present under a declared package path. The CLI hashes their current contents in place and verifies cached remote files separately. |
| A worktree changes names | A parent package can have a different SwiftPM identity in the new checkout. | Receipts use declaration order. An offline restore reconstructs paths, names and identities from the current checkout. |

Standalone Swift manifests are executable code. Explicit `--local-package`
arguments identify local inputs without evaluating that code on a cache hit.
The graph tracks the declared manifests and their versioned variants. It
does not track arbitrary inputs read by those manifests. A local binary may
be a symlink to a trusted build. Its target stays outside the cache and a
rebuild changes the reported fingerprint. Cache inventory and pruning do
not count or delete locally supplied binaries.

Measure time to a usable build as well as restore time. An explicit second
`xcodebuild -resolvePackageDependencies` can evaluate manifests again. Pass
the restored directory directly to the build and compare it with a native
build using the same destination, cache warmth and compiler settings.

### Prebuilt libraries in v0.2.1

A SwiftSyntax 603.0.2 graph resolved successfully on Xcode 27.3. Xcode 27.2
and its standalone SwiftPM client downloaded MacroSupport for the same pin.
Both wrote a nonempty `prebuilts` array in workspace state v7. SwiftDepot
v0.2.0 expected an empty list and refused to publish either graph.

Version 0.2.1 matches the identity and version to a Git pin,
checks the private checkout and include directories, and requires a separate
library directory under `prebuilts/<identity>/<version>/`. Receipts store both
paths relative to the workspace. The native tool owns discovery and download.
The prebuilt tree contributes its own digest to the fingerprint. A missing
tree requires native resolution for a fresh scratch path. A changed tree
fails verification, including when applying a prune.

### Cache maintenance

`precompiled_bytes` reports the separate library store and saved plans.
The same target can be useful to graphs the cache has never seen. Graph
pruning leaves these entries in place. Remove only the `precompiled`
directory inside an idle cache to evict the libraries and plans.


`cache inspect --json` reports schema version 1, graph receipts, source
objects and artifact trees. The `graph_ids` on each object list its owners.
Graphs with a prebuilt tree also report `prebuilt_hash`. Both binary trees
contribute to `missing_artifacts` and share the existing artifact store.
Missing digests and absent artifact trees are reported per graph. Inspection
reads metadata and source digest markers. A restore still checks contents.

`cache prune` returns the same inventory with selection flags and
`prunable_bytes`. Its `operation` is `dry_run` by default or `applied` after
successful deletion. With `--apply`, the report describes the plan just
executed. Inspect again for the remaining totals. Object sizes count
logical file and symlink bytes once per cache entry. They exclude scratch
copies, temporary files, lock files and filesystem overhead.

Readers hold a shared directory lock throughout restore. Applying a prune
requires an exclusive lock and checks for busy entry writers. Stop legacy
clients before applying. The plan protects all source copies whose digest
matches a retained receipt, even when their URL and revision keys differ.
The CLI verifies all removal candidates first, removes selected receipts,
then moves each unreferenced object aside before deleting it. An interrupted
prune can leave orphaned objects. Preview again before retrying.
