# Pinned iOverlay source and local checked patch

Upstream crate: i_overlay 9.0.0, crates.io package checksum
`a518dce2d7cf7e3758159747e7175c8b86ccdcd8d333dfcb7dbeb3eac2e324fc`.
Repository: https://github.com/iShape-Rust/iOverlay . Published VCS commit:
`26782e3b93f9b7d2516e7653f3d56eebc31af798`, package subdirectory `iOverlay`.

The exact published library `src/` and package metadata/README/changelog are copied
from the locally resolved crate. Upstream external test data and README images
are omitted; they are not runtime sources. UPSTREAM-SHA256.json records every
original copied file before the local patch. LICENSE-MIT and LICENSE-APACHE are
exact upstream repository texts from the pinned commit (the crate archive omitted
them). Upstream offers MIT OR Apache-2.0; both notices are retained.

Local modifications, 2026-10-13:

- `core/checked.rs` and `core/mod.rs`: opt-in i64 control, errors, fixed radii
  1/2/4, at most 16 split rounds per attempt shared across strategy fallback,
  common request-work accounting, and exact absolute split-mutation certificates.
- `float/overlay.rs`: opt-in checked method with cleanup disabled. The default
  floating overlay method and its cleanup behavior remain available unchanged.
- `split/{solver,solver_list,solver_tree,solver_fragment,grid_layout}.rs` and
  `segm/merge.rs`: thread compile-time optional controls through the original
  enumeration, ordering, central split application, deduplication and merge.
  Every actual edge split certifies its current directed remainder before mutation.
  Existing ordinary routes supply a no-op control. No replacement all-pairs engine
  or copied geometry solver is introduced.
- The existing pinned i_tree 0.19.0 has a companion opt-in iterator callback;
  see its separate provenance. Fragment column scans, expired/duplicate tree
  entities, merges, deduplication and submark traversal/reversal are charged and
  polled in their expensive loops.

The doubled-area certificate bounds only local split-mutation winding changes
relative to already-quantized integer input. It does not certify float input
quantization, curve flattening, graph extraction, or unrelated geometry code.
Discarded attempts contribute work but contribute no accepted geometry/certificate.
The resource allowance is not a complexity proof. Synchronous upstream allocation,
sort, fill/graph construction, extraction and float conversion retain cancellation
latency gaps; pre/post checks and phase allowances do not prove in-phase polling.

Maintenance: retain the exact dependency pin, compare changed files against the
original SHA inventory, and reapply/review this small opt-in patch when upgrading.
Run the current renderer checked/area/coverage/SVG regressions and the direct
certificate/fragment/tree callback tests; do not treat a new upstream version as
automatically equivalent. Do not run omitted historical upstream fixture suites
from this source-only vendor package.

Local correction, 2026-10-19:

- `split/solver.rs`: order snapped marks along directed Y when the original edge
  is strictly steeper than 45 degrees, with ascending-X ties. Widen integer
  endpoint differences before comparing unsigned magnitudes. Preserve the
  existing shallow/equal-slope ordering, exact coordinates, snap radii, checked
  split certificates, round/work bounds and caller-owned sort charging/polling.
  This corrects shared checked/ordinary traversal: one-unit X endpoint snaps
  must not make a vertical or steep original edge backtrack across distant Y
  positions. The exact six-shape zoom/clip regression and independent rational
  clipped-area oracle are retained in Toniator's current renderer tests.

Local optional certificate support, 2026-11-18:

- `core/checked.rs`: opt-in bounded spatial metadata groups each accepted nonzero
  split triangle exactly once into at most 32×32 buckets. Each bucket retains
  the union of every triangle's full three-vertex integer bounding box and its
  exact unsigned doubled-area sum. Zero and single-bucket paths allocate no
  scratch table; a second occupied bucket lazily promotes to a fixed-size,
  fallibly allocated table. Refusal disables only the optional proof. Accepted
  attempt resets clear scalar and spatial debt together; discarded work remains
  charged. Ordinary solver output, scalar certificates, fixed radii, bounded
  attempts/rounds and operation accounting are unchanged.
- The renderer alone encloses final adapter readbacks and decides visibility.
  Group boxes are conservative supports, not geometry or a per-tile error budget.
  Missing metadata requires the original scalar certificate in full. Export
  and normalization do not request this final-preview proof.

Local optional final-overlay refinement, 2026-11-19:

- `core/checked.rs`: an opt-in checked operation lifts original integer segments
  exactly by four, retaining their common origin, winding counts and ordering.
  Every lifted source and accepted output coordinate must remain within the
  inclusive f64 exact-integer range `[-2^53, 2^53]`, which is stricter than the
  solver's conservative i64 coordinate range. Checked multiplication and exact
  reversal validate the lift. Unsupported nonzero area filters, range failures
  or unavailable fallible input storage decline the optional route. Scans and
  ordinary checked solver attempts share the supplied work/cancellation control.
- `float/overlay.rs`: an f64-only opt-in wrapper preserves the common adapter
  origin and validates its fourfold scale and exact reciprocal relation. Input
  endpoints retain byte-identical floating readback under this binary lift.
  Accepted integer output casts are exact before the existing affine floating
  readback; the cast-range guard precedes publication. As in the original API,
  split certificates concern integer winding changes, not floating multiply/add,
  curve flattening or graph extraction. The renderer converts the accepted exact
  area certificate on its actual grid and encloses optional spatial readbacks
  outward; no error budget or claimed certificate scope is enlarged.
- Ordinary checked calls remain unchanged. Toniator requests this bounded
  refinement only after its former successful rendering and complete-stroke
  fallback routes fail an independently over-budget final split certificate.
  Discarded coarse attempts retain all consumed work. Missing refinement keeps
  the original geometry, certificate and earlier debt. Current focused tests
  cover rational-node improvement, unchanged source endpoints, range/cancellation/
  work refusal, and same-origin endpoint readback beyond the rejected64-lift
  mantissa boundary. Omitted historical upstream suites remain out of scope.

Local disposable checked-overlay storage, 2026-11-28:

- `core/checked.rs`: the borrowed API and a new consuming API share one unchanged
  checked algorithm. Every retriable split retains immutable original segments.
  Only the consuming route releases originals after successful split/sort, before
  graph allocation. Both routes drop local split scratch before graph construction
  and local split segments before extraction; the graph borrows only builder storage.
- `float/overlay.rs`: consuming checked readback drops the integer overlay, including
  retained graph scratch, before the unchanged adapter converts accepted integer
  shapes to floats. Callers requiring optional later refinement keep the borrowed API.
- The renderer uses this last-owner route only when no subsequent refinement of that
  overlay is possible. The optional final-refinement route retains its original input.
  Geometry order, radii/attempts/round limits, charged work, cancellation polls, scalar
  and spatial certificates, adapter readback and all error rules remain unchanged.
  Focused parity tests cover coordinate bits, work/poll/attempt/round counts,
  cancellation/work refusal, three-attempt nonconvergence and existing refinement.

Local shared positive-winding coverage depths, 2026-11-29:

- `core/checked_depth.rs` and `build/depth.rs` provide an opt-in depth operation
  for normalized positive subject footprints under a positive clip. It runs one
  checked split arrangement and one winding sweep. All occupied threshold graphs
  reuse the same split edges and exact adjacent subject/clip counts; thresholds
  never resplit the same intersections or introduce artificial enclosing edges.
- `build/sweep.rs` exposes adjacent windings through a default handler hook; all
  ordinary handlers retain their existing fill behavior. `segm/winding.rs` and
  its implementations expose absolute current merged multiplicities to the
  checked split hook. Ordinary Boolean certificates remain unweighted.
- For maximum depth M, a directed split mutation of subject/clip counts (s,c)
  charges its exact swept doubled-triangle area times `abs(s) + M * abs(c)`.
  The sum of differences of positive threshold indicators equals the difference
  of integer winding clamped to 0..M; changing the clip indicator affects at
  most M thresholds. Triangle inequality therefore bounds the SUM of absolute
  threshold fill errors by this single certificate. Normalization/incurred debt
  stays independently cumulative. Weighted bucket areas sum to the weighted
  scalar; spatial proof never divides the allowance between tiles or levels.
- New explicit segment, count and level storage uses fallible reservation.
  Split attempts, threshold scans and extracted points share the existing
  request work/cancellation control. The float wrapper preserves the original
  adapter and polls between synchronous per-level readbacks. In-phase upstream
  sweep, graph extraction/allocation and one-level readback gaps remain.
- Toniator uses this operation only for uniform-ink coverage depths. Its normal
  path retains the existing grid and numerical limits; alpha does not weight
  or bypass geometric certification. The former bounded per-threshold exact
  fourfold final-grid retry remains available only on its existing typed
  exceptional whole-layer retry, with unchanged representability/origin guards.
- Focused tests cover weighted coincident crossings, clip crossings, holes,
  unrelated high depth, count bounds, weighted overflow, cancellation/work
  refusal, spatial support sums and the unchanged absolute layer allowance.
