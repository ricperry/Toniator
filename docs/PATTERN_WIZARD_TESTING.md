# Pattern Wizard regression checks

From the repository root:

```sh
bash scripts/test-pattern-wizard
bash scripts/test-pattern-wizard --gtk
```

The first command runs focused model, preview, and construction checks. The
second also exercises production GTK controls and asynchronous workers in a
private headless Sway session, leaving your desktop untouched. It requires the
dependencies listed by `.agents/skills/gtk-wayland-debug/scripts/preflight`.
Use `--gtk-only` to repeat just the widget workflow after a UI change.

Coverage includes:

- Every bundled Pattern's neutral preview, using both immutable source assets.
- All and named-channel materialization, private edits, Apply, and Undo.
- Shared and Mixed effective Feature size readback, including main-panel 0.1.
- Increasing geometry counts and changed pixels at finer Feature sizes.
- Clustered to Poisson selection with relaxation and density settings retained.
- Invalid zero input, correction, Back/Next, superseded preview requests, and
  Cancel while rendering, including Keep editing and Discard confirmation.
- Current-revision construction admission, stale completion rejection, and
  parametric construction failures.
- Scatter ordering, cancellation, and reserved effort fields that must not
  impose normal rendering limits.

The GTK workflow saves raw screenshots under
`target/validation/pattern-wizard-suite/`. Its deadlines fail the test; they
never reduce the requested density or disable relaxation. The final Review
check uses native document geometry, independently of the small preview.
The 90-second Review watchdog detects stalls; it is not an acceptable artist
latency target. The historical September check took about 50 seconds and remains
part of [TON-003](../ISSUES.md#ton-003--fine-pattern-sizes-have-slow-full-resolution-previews)'s
history. The matched 2026-10-31 finer native evaluator instead measures
97.58 → 76.53 seconds under its exact saved calibrated workload. Different
recipe, build and timing boundaries must not be combined. See
[measured results and remaining costs](PERFORMANCE.md#2026-10-31-personal-gallery-and-dense-pattern-previews).

For a bounded current production Wizard projection of the Poisson/weighted-Lloyd
recipe, use the ignored diagnostic explicitly:

```sh
TONIATOR_TEST_FEATURE_SIZE=0.1 TONIATOR_PROFILE_SOURCE=vector-sample.svg \
  cargo test --release --locked --offline -p toniator-app \
  wizard_workflow_tests::poisson_native_profile \
  -- --ignored --exact --nocapture --test-threads=1
```

Without a calibrated fixture/native flag, this uses the actual Wizard neutral
projection at 128×128. It preserves the recipe's weighted Lloyd toggle, four
iterations and seed 19; it is not a full native Main/Review benchmark. Use
`raster-sample.png` to exercise the other immutable source.

The diagnostic supports these explicit controls:

| Environment variable | Meaning |
| --- | --- |
| `TONIATOR_TEST_FEATURE_SIZE` | Feature size; default 0.1. |
| `TONIATOR_PROFILE_SOURCE` | `vector-sample.svg` (default) or `raster-sample.png`. |
| `TONIATOR_PROFILE_CALIBRATED` | Existing genuine current project: validate source/base binding and reopen, retaining calibration; absent path: prepare through the production calibration path and save there. Separates calibration setup from evaluation. |
| `TONIATOR_PROFILE_CALIBRATION_DONOR` | Optional genuine donor for a new fixture; attachment still requires the existing exact typed binding and production guards. Failure falls back to ordinary preparation. |
| `TONIATOR_PROFILE_PROJECT_OUTPUT` | Save the requested derived current project through ordinary container IO. |
| `TONIATOR_PROFILE_PREPARE_ONLY=1` | Stop after guarded preparation/save; do not evaluate. |
| `TONIATOR_PROFILE_NATIVE=1` | Intrinsic 900×620 SVG or 1024×1024 PNG target. Use with a genuine calibrated fixture for authoritative native evidence. |
| `TONIATOR_PROFILE_WARM=1` | One fresh-cache evaluation followed by one retained-cache evaluation, reported separately. |
| `TONIATOR_PROFILE_OUTPUT` | Directory for untouched RGBA PNGs after evaluator timing; filenames include source/size/target/run. |

Native fine workloads need explicit resource admission before starting them.
Do not treat the small default diagnostic as a memory forecast for native
output: the completed vector 0.1 baseline peaks near 8.1 GiB. The
[2026-10-31 report](../target/validation/ton002-ton003-20261031/report.md)
retains pinned before/current executables, exact command JSON, fresh/warm logs,
Hyperfine/time results and the evidence-owned monitor/driver scripts. Runs are
serial, with owned process/cgroup identity checks, graceful soft-memory and
host-headroom/watchdog stops, finite hard backup and no cgroup swap. Reproduction
requires fresh output/report paths; existing evidence is never overwritten.
The recorded guards are benchmark-only settings, not product limits. Full
native 0.1 uses soft 10/hard 12 GiB only after at least 20 GiB host availability and
retains a 10 GiB reserve. Smaller native cases use the bounds recorded in the
performance report. A graceful stop is a noncompleted case, never an elapsed-time
success. Use the documented installed profiler commands/flags and preserve
optimized debug symbols for profiling; do not compare instrumented timing with
uninstrumented timing.

The ignored `personal_thumbnail_native_profile` is a private-GTK-only heartbeat
diagnostic. It requires the verified owned session and all four disposable XDG
roots from the GTK skill; it must never initialize GTK against the user's
desktop. Its custom gallery timing complements the actual normal-app Wizard
Cancel/reopen/Refresh/current-card checks; it does not replace them. Ordinary
matched records use `TONIATOR_PROFILE_SIMPLE_THUMBNAILS=1`. Report the synchronous
append interval, 5 ms heartbeat window/sample count and cold image completion
separately; a cached warm population must observe at least three heartbeat ticks.

Performance timings depend on hardware. Passing construction or exact-pixel
checks does not establish acceptable interactive latency or user artistic
acceptance. Preserve both immutable assets and their documented font caveat:
SVG live text requires matching font/XDG environment for portable exact-pixel
comparisons. Private Sway evidence does not replace GNOME/Mutter, screen-reader
user or human visual acceptance.

## 0.4.6 artistic geometry evidence

The scoped 2026-10-19 [Phase 5 report](../target/validation/artistic-geometry-20261019/phase5/report.md)
records the exact focused commands and private GTK witnesses for the new controls;
the general script above is not a claim that it exercises this entire milestone.
Check tone applicability, positive validation, proportional resolved help and
retained Wizard input; candidate versus final connection limits, tree loop state,
minimum distinct-point counts, Apply/Undo/Redo/Cancel and save/reopen. Follow
[the native control contract](GTK_ACCESSIBILITY.md#unpublished-artistic-geometry-controls)
for roles, state, labels, keyboard and semantic readbacks. Do not replace Text
entries with invented finite ranges in automation.

Preparation evidence distinguishes the initial all-14 run (13 passes and Skinny
Curve failure) from the corrected Skinny Curve retry, and the initial affected
gallery run (four passes and tree failure) from its corrected tree retry. It is
not one final-source all-14 refit. Twenty-eight current both-source reopens have
complete authority and explicitly empty preparation plans. Eight final intrinsic
PNG/SVG fixtures use genuine current fitting, separate from earlier synthetic
visual/performance fixtures. Original shipped archives remain preserved.

Advanced Apply automatically prepares missing active/baseline fits before one
history publication. Verify Cancel/failed/stale rejection separately from success;
manual Recalibrate is not a required preliminary action. Live rapid edits establish
coalescing/current acceptance; the focused test establishes stale-ticket rejection.
No package/workspace sweep or old-artifact regeneration is required for this scope.

## 0.4.6 coverage-intent evidence

The coverage fix accepted for 0.4.6 uses the checkout-local
[Stage C verification](../target/validation/offset-coverage-20261019/implementation/stage-c/verification.json)
and [sequential roundtrip follow-up](../target/validation/offset-coverage-20261019/implementation/stage-c-roundtrip/report.md),
rather than an assertion that the general Wizard script covers the milestone.
The follow-up carries one evolving document through zero, reported placement,
combined per-channel X/Y/rotation and restored zero. Eight groups retain strict
saved numeric/profile/binding and All/named/nonempty End responses with no new
fits, exact cold/warm pixels and restored-zero pixels.

The existing **Revolutions** control retains its visible name/hierarchy, text role,
value, enabled state and activation action. Typed recipe policy and descriptors
supply truthful Cover-minimum versus Fixed-finite help. Private AT-SPI evidence
checks the label relation, description, semantic action/readback and committed
keyboard edits 6→5; screenshots and logs cover customization, Apply, placement,
Undo/Redo and save/reopen. Final release-binary screenshots cover the corrected
Round Spiral and the formerly failing combined-ray project. No new control or
parallel accessibility schema is introduced. These are private Sway checks and
parent image inspection, not human GNOME/Mutter or physical-print acceptance.

Supported source-free Preset tests preserve original bytes and authored responses,
convert absent former policy to Fixed, retain explicit generic Cover, drop known
obsolete companions and genuinely prepare the new producer. Unknown profiles and
old ordinary project schemas reject. The corrected current-format reported-project
copy is an explicit offline evidence derivation, not a general project migration.

## 2026-11-28 current stabilization checks

The twelve stale domain construction sites are updated to current recipe fields.
The final locked/offline library run actually executes all 47 tests: 47 pass,
with zero failed, ignored or filtered. Additional focused current checks cover
connection descriptors/history, construction topology, adaptive Square/Blue
Noise, and pruning stale calibration companions when All-channel guide edits
change a recipe. A no-op recipe edit retains accepted calibration; Undo restores
the prior measured document exactly. `OutputPrototype` now reports its actual
structure-dependent descriptor contract.

The private authoring and preview coordination code lives in `wizard_state.rs`
and `wizard_preview.rs`; GTK widget construction remains in `main.rs`. Current
preview-coordinator tests cover cancellation and obsolete completion rejection.
The focused Triagrid Spanning Tree gallery/New comparison normalizes only the
inactive dormant cycle preference in its test oracle. The actual recipe retains
that preference, and the domain test verifies restoration when switching to an
applicable connection program.

Private GTK checks reproduce the formerly blocked Grid Voronoi Guide Editor and
verify the repaired All-channel route. Two authored opposing cubic guides can be
applied, then Create new → Guides presents the same single-guide/Shapes defaults
as a fresh process on the same source. The original claim of retained New-guide
state is not reproduced; artist confirmation remains open in TON-020.

Native dense preview supersession submits Feature size 0.2, replaces it with 1
while in flight, and accepts only the latest request; the initial/final displayed
regions are byte-identical. An actual fine 0.1 project exceeded a disposable 6 GiB
no-swap GTK test cap before the lifetime repair. These are automated Sway/input,
semantic and pixel checks, not GNOME/Mutter or human usability acceptance.

All 47 domain library unit tests pass under the current single-drawing contract.
The suite checks channel-local and shared edits, graph ordering and cycles,
fanout across independent guide copies, Undo and End-frame preservation. It
also exercises both source-independent Uniform and source-dependent Variable
mark placement. Six earlier multi-output assertions now cover the current
document boundary and the lower-level graph operations independently.
Historical Stage 9 integration tests use superseded SVG group and byte assertions. The current SVG guard test compares
native output and independent Inkscape rasterization against analytic clipped
area and interior/exterior samples without freezing an SVG element spelling or
floating-point serialization. Architecture validation checks Cargo's real
normal/dev/build dependency kinds; only the two explicit IO/engine → patterns
test edges are permitted. Eight negative dependency mutations are rejected.

Raw commands, logs and artifacts remain local under
`target/validation/stabilization-20261128/`; the independent actual GTK runs are
under the sibling Suite's matching validation directory. Neither is distributed
artwork or a packaged release certification.

The final dense CPU path is checked against native output on both immutable
sources: vector Feature 0.1 and raster Feature 0.2 keep all sites and produce
byte-identical complete cold/warm PNGs. Partition tests exercise clipping, holes,
self-crossings, coincident boundaries, cumulative work/refinement/error budgets
and cancellation. Actual GTK opens the fine project below its 6 GiB no-swap cap
with 2.249 GiB peak and the same preview pixels.

Source-color SVG qualification independently rasterizes the emitted live geometry
in Inkscape and librsvg, including overlapping primary marks, moderate dark
swatches, actual move/recolor edits and an exact opaque-only bypass. Dark filter
intermediate quantization and edge antialiasing remain bounded qualified
differences. Dense translucent SVG viewer cost remains material; see the directly
reachable Help and user guide. The Size/Blend coverage repair keeps exact flat
reference profiles; final optimized geometry and PNGs equal the user-preferred
revised placement. It is not a source-tone or radius boost.

Final native GNOME/Wayland AppImage and Flatpak checks exercise project Save As,
PNG export, portal-authorized normalized basenames, cancellation, existing-file
collision preservation/Replace and saved-byte readback. The shared save chooser
reobtains authorization for the actual suffixed destination; native adjusted
collisions retain explicit Replace confirmation. Feature size 3 remains displayed
as 3 after edit, Undo/Redo and cold reopen in both packages without altering stored
density authority. Keyboard F1 opens the existing modal Help. These package checks
are automated native GNOME evidence, separate from the private Sway wizard tests
and from human aesthetic or print acceptance.

The five named integration targets exposed by the wider qualification check now
compile and execute through their normal locked/offline Cargo entry point. The
original 34 API diagnostics remain archived in local
`tests/historical-compile-limit.json`; they describe the earlier snapshot.

| Current target | Executed result | Current supported contract |
| --- | --- | --- |
| `random_sites` | 12 pass | Physical Scatter at canonical Feature size 1; fixed current coordinates; reserved effort fields preserve identity/sites/diagnostics; source-owned weighting, controlled midtone survival, both immutable artworks; bounded limits, representability, cancellation and progress. |
| `grid_family` | 13 pass | Bound receiving-channel weighting, nonempty populations and achieved counts, complete provenance counts before positional comparisons. |
| `connection_programs` | 15 pass; 1 ignored | Feature-scaled connection reach; complete requested Euclidean Maze guard domain, intrinsic complete-cell support at zero extra guard, real perimeter/solution and exact broader-cache replay; strokes plus source-identified singleton circles. |
| `preset_registry` | 12 pass | Twenty current catalog entries, independent frozen ranked/hatch profiles, case-insensitive name ownership, direct recipe transitions and receiving-channel weighting preservation. |
| `stage20h_capability_projection` | 2 pass | Current output, prototype and random-process projection for definition-only and resource-backed recipes. |

The ignored connection test is the pre-existing diagnostic overlay writer; it
would write a historical validation directory and is deliberately not run. No
current behavioral test is filtered out. Superseded canvas-only Maze admission,
recipe-owned weighting and accepted Scatter count expectations are replaced by
the protected Addendum's current contracts; obsolete product behavior is not
restored. Ordinary projects remain current-only; no compatibility migration or
historical fixture regeneration is introduced.

The exact runnable check is:

```sh
cargo test --locked --offline -j 2 -p toniator-patterns \
  --test random_sites --test grid_family --test connection_programs \
  --test preset_registry --test stage20h_capability_projection -- --test-threads=1
```

All 54 tests pass. The same five targets pass strict Clippy with warnings denied.
The production-only `cargo check --locked --offline --workspace --lib --bins -j 2`
also passes. These checks use a four-core CPU quota, 4 GiB memory cap and zero
swap; final compile/test/lint peaks at 1.44 GiB and production checking at 2.52 GiB,
with no OOM or remaining owned processes. The former synthetic near-usize test
was representable and could allocate; its replacement proves unrepresentable
spatial population before allocation while retaining a separate legitimate
caller-limit witness. Test-only changes leave the qualified app/CLI, lock,
current production-source pins and immutable artwork hashes exact. Final logs
and guards are under local `integration-repair/`; no blanket workspace test or
unrelated historical target sweep is claimed.

The immutable vector sample contains a live white “T” (`Arial, sans-serif`, weight
800). Package-vs-host checks initially differ in 17 of 9,008 sampled source fills,
all within that glyph, while geometry/order remain exact. A read-only normal
fontdb probe chooses host user Arial Black; isolated XDG font discovery chooses
FreeSans Bold. The same Fedora binary under isolated XDG roots reproduces every
packaged SVG primitive attribute exactly. This confirms a source-font environment
difference upstream of export. Compare decoder batching with the same decoded
source/font environment; the immutable sample's live text is not a portable pixel
golden, as documented in `assets/README.md`. No source or package change is made
to substitute a different authored font.

Final matched packaged SVG viewer checks use the recovered prior single-decoder
CLI and identical isolated source/font inputs: all raster/vector mark attributes
and order match apart from filter references. Vector Inkscape/librsvg full RGBA
outputs are exact; actual Inkscape raster page-fit has an exact 510,250-pixel crop.
Bounded decoder assignment has explicit small/huge-count/cyclic bounds tests and
an independent 512-mark full-pixel single-decoder comparison in both viewers.
See current `docs/PERFORMANCE.md` and the Suite qualification ledger for clocks.

The resumed review additionally executes 14 current vector-occupancy/proof tests
and true fresh Poisson/Lloyd calibration with exact saved-artifact parity. Final
Size/Blend fits also return their accepted profiles exactly. A 20-second-in-flight
cancel trace reaches 51 logical fitting probes, then returns the ordinary
cancellation result without changing the source document.

Advanced Settings retains its calibration notice by private history revision.
Late source readiness, progress, successful textures and preview failures can
refresh their own preview/Details state without hiding active calibration or its
completed result. A real edit, including Undo/Redo, advances revision and releases
that notice; no duplicate domain authority or document field is added. The native
isolated GTK regression drives actual preview handlers across pending calibration,
completion, refreshed texture and a subsequent edit, then verifies Cancel leaves
main history unchanged. A separate real-history test covers Undo to equal document
bytes. Eighteen focused current app tests and strict app Clippy pass. Wizard
calibration uses a separate primary status and preview-status label; the ordinary
packaged Red-only four→three relaxation-step Apply preserves its measuring text.
The private GNOME package ledger retains full numerical fitting/Apply/cancel
checks and the separate rebuilt-package rendered-status receipt. The private
Sway regression alone is not GNOME acceptance.

Final rebuilt AppImage and Flatpak private GNOME checks both keep progress and
completion notices readable throughout genuine fits and subsequent preview
refresh. Cancel acknowledges in 0.456 / 0.481 seconds and preserves the marked
Red draft; Recalibrate restores the exact accepted artifact, Apply reuses it in
0.45 / 0.48 seconds, and the saved project cold-reopens through its portal.
Green, Blue and the ALL baseline remain exact. The ordinary Wizard four→three
relaxation-step edit performs a fresh Red-only fit (125 calibration points),
applies, saves and cold-reopens on both packages. Full fit observations are in
the performance guide and Suite ledger; they are not a matched GUI speedup trial.
