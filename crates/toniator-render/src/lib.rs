#![forbid(unsafe_code)]

//! Headless consumers for immutable canonical circle geometry.
//!
//! `RenderScene` deliberately knows nothing about source artwork, sampling, or
//! pattern settings. Raster compositing happens in linear premultiplied RGBA;
//! `RasterSurface` exposes only straight sRGBA bytes at the output boundary.

mod materialization;
pub use materialization::prepare_geometry_for_canvas;
mod area_raster;
#[cfg(test)]
mod preview_pixel_tail_tests;
mod preview_plates;
pub use preview_plates::PreviewPlateCache;
/// Optional approximate circle-only GPU final consumer; never an Accurate raster authority.
#[cfg(feature = "fast-preview")]
pub mod fast_preview;

#[cfg(feature = "prepared-crop-pilot")]
pub mod prepared_crop_pilot;
pub mod preview_tiles;
mod sampled_predicates;
mod streaming_png;
pub use streaming_png::{
    PngStreamOptions, PngStreamSummary, StreamingRasterTarget, write_png_streaming,
};
mod svg_clip;
mod svg_join;
mod svg_source_alpha;
mod vector_occupancy;
pub use vector_occupancy::{
    VectorOccupancyMeasurement, VectorOccupancyPrecision, measure_geometry_vector_occupancy,
};

use std::{collections::HashSet, error::Error, fmt, sync::Arc};

use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};
use rayon::prelude::*;
use toniator_domain::{CanvasSpec, ChannelId, ColorValue, HalftoneChannelModel};
use toniator_geometry::{
    CanonicalCircleMark, CanonicalFillRule, CanonicalMark, CanonicalRegionSet, CanonicalStroke,
    CurveSegment, Point2, StructuralPathInstanceId, StructuralPathLocationProvenance,
    StructuralPathSourceId,
};

const SUBPIXEL_GRID: u32 = 8;
/// Fixed independent pixel batches bound cancellation gaps without a callback per component.
const RASTER_PIXEL_CHUNK: usize = 512;
const MAX_PREVIEW_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_OUTPUT_PIXELS: u64 = 64 * 1024 * 1024;
/// Exact Stage 20E2 upper bound for adaptive flattened edges in one raster request.
pub const DEFAULT_MAX_FLATTENED_RASTER_EDGES: usize = 4_194_304;

/// Bounded consumer-side resource limits for adaptive canonical-path rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterizationLimits {
    max_flattened_edges: usize,
    max_boolean_operations: usize,
}

#[cfg(test)]
mod stage20r_composite_tests {
    use super::*;
    use toniator_domain::PatternMechanismId;
    use toniator_geometry::{
        CanonicalRegionLimits, CanonicalRegionProposal, CanonicalRegionSourceGroup,
        CanonicalRegionSourceId, CurvePath, FamilySiteId, FamilySiteProvenance, PathClosure,
        SiteScope, build_canonical_regions_cancellable,
    };

    /// Builds an empty-geometry witness whose output IDs make painter ordering directly inspectable.
    fn composite_scene(output_ids: [u64; 2]) -> RenderScene {
        let outputs = output_ids
            .into_iter()
            .map(|id| {
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(id),
                    GeometryOutput::CanonicalMarks(vec![CanonicalMark::Circle {
                        source_site_id: FamilySiteId {
                            mechanism_id: PatternMechanismId(3),
                            ordinal: usize::try_from(id).expect("small fixture ID"),
                        },
                        center: Point2::new(id as f64, 12.0),
                        radius: 1.0,
                        scope: SiteScope::Canvas,
                        provenance: FamilySiteProvenance::Random {
                            candidate_ordinal: usize::try_from(id).expect("small fixture ID"),
                            accepted_ordinal: usize::try_from(id).expect("small fixture ID"),
                            exclusion_neighbor_ordinal: None,
                        },
                        fill_rule: CanonicalFillRule::EvenOdd,
                    }]),
                    None,
                )
            })
            .collect();
        RenderScene::new(
            CanvasSpec {
                width: 32.0,
                height: 24.0,
            },
            "stage-20r-family".into(),
            format!("stage-20r-realization-{output_ids:?}"),
            vec![
                RenderLayer::new_outputs(
                    ChannelId(1),
                    true,
                    ColorValue {
                        red: 0.1,
                        green: 0.2,
                        blue: 0.3,
                        alpha: 1.0,
                    },
                    0.75,
                    outputs,
                )
                .expect("composite layer validates"),
            ],
        )
        .expect("composite scene validates")
    }

    /// Proves SVG consumes authored painter order and a swap changes presentation identity only.
    ///
    /// # Panics
    /// Panics if fixture construction, serialization, artifact I/O, or the asserted consumer behavior fails.
    #[test]
    fn svg_and_scene_preserve_composite_painter_order() {
        let first = composite_scene([9, 7]);
        let swapped = composite_scene([7, 9]);
        assert_eq!(
            first.layers()[0]
                .outputs()
                .iter()
                .map(|output| output.output_layer_id.0)
                .collect::<Vec<_>>(),
            vec![9, 7]
        );
        let svg = write_svg(&first).expect("SVG serialization");
        let first_position = svg.find("cx=\"9\"").expect("first output geometry");
        let second_position = svg.find("cx=\"7\"").expect("second output geometry");
        assert!(first_position < second_position);
        assert_ne!(first.identity(), swapped.identity());
        assert_eq!(
            rasterize(&first, RasterBackground::Transparent)
                .expect("empty composite rasterizes")
                .pixels(),
            rasterize(&swapped, RasterBackground::Transparent)
                .expect("swapped empty composite rasterizes")
                .pixels()
        );
    }

    /// Proves the legacy geometry accessor borrows the first ordered output without a backing clone.
    ///
    /// This focused ownership witness keeps the ordered-output contract intact:
    /// it projects output zero only, counts every output in the diagnostic
    /// total, and performs no rasterization, I/O, or unsafe pointer operation.
    #[test]
    fn legacy_geometry_projects_first_ordered_output_without_duplicate_backing_storage() {
        let marks = (0..4_096)
            .map(|ordinal| CanonicalMark::Circle {
                source_site_id: FamilySiteId {
                    mechanism_id: PatternMechanismId(3),
                    ordinal,
                },
                center: Point2::new(ordinal as f64, 12.0),
                radius: 1.0,
                scope: SiteScope::Canvas,
                provenance: FamilySiteProvenance::Random {
                    candidate_ordinal: ordinal,
                    accepted_ordinal: ordinal,
                    exclusion_neighbor_ordinal: None,
                },
                fill_rule: CanonicalFillRule::EvenOdd,
            })
            .collect::<Vec<_>>();
        let backing = marks.as_ptr();
        let layer = RenderLayer::new_outputs(
            ChannelId(1),
            true,
            ColorValue {
                red: 0.1,
                green: 0.2,
                blue: 0.3,
                alpha: 1.0,
            },
            0.75,
            vec![
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(9),
                    GeometryOutput::CanonicalMarks(marks),
                    None,
                ),
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(7),
                    GeometryOutput::CanonicalMarks(vec![CanonicalMark::Circle {
                        source_site_id: FamilySiteId {
                            mechanism_id: PatternMechanismId(3),
                            ordinal: 4_096,
                        },
                        center: Point2::new(4_096.0, 12.0),
                        radius: 1.0,
                        scope: SiteScope::Canvas,
                        provenance: FamilySiteProvenance::Random {
                            candidate_ordinal: 4_096,
                            accepted_ordinal: 4_096,
                            exclusion_neighbor_ordinal: None,
                        },
                        fill_rule: CanonicalFillRule::EvenOdd,
                    }]),
                    None,
                ),
            ],
        )
        .expect("ordered ownership witness validates");
        let GeometryOutput::CanonicalMarks(projected) = layer.geometry() else {
            panic!("legacy projection must remain the first canonical-mark output");
        };
        let GeometryOutput::CanonicalMarks(first) = layer.outputs()[0].geometry() else {
            panic!("first ordered output remains canonical marks");
        };
        assert_eq!(projected.as_ptr(), backing);
        assert_eq!(projected.as_ptr(), first.as_ptr());
        let scene = RenderScene::new(
            CanvasSpec {
                width: 8_192.0,
                height: 24.0,
            },
            "legacy-projection-family".into(),
            "legacy-projection-realization".into(),
            vec![layer],
        )
        .expect("legacy projection scene validates");
        assert_eq!(scene.circular_mark_count(), 4_097);
    }

    /// Proves sampled channel authority rejects a partially solid ordered output collection.
    #[test]
    fn sampled_composite_requires_paint_for_every_output() {
        let base = composite_scene([9, 7]);
        let mut layer = base.layers()[0].clone();
        layer.outputs[0].primitive_paints = Some(Arc::new(vec![ColorValue {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        }]));
        let error = RenderScene::new_modeled(
            CanvasSpec {
                width: 32.0,
                height: 24.0,
            },
            "stage-20r-sampled-family".into(),
            "stage-20r-sampled-realization".into(),
            HalftoneChannelModel::SourceColorAlpha,
            vec![layer],
        )
        .expect_err("partially sampled composite rejects atomically");
        assert_eq!(error.path(), "scene.layers");
        assert_eq!(
            error.message(),
            "SourceColorAlpha requires sampled paint for every ordered output"
        );
    }

    /// Proves heterogeneous sampled regions and marks preserve painter and paint alignment.
    ///
    /// # Panics
    /// Panics if fixture construction, serialization, artifact I/O, or the asserted consumer behavior fails.
    #[test]
    fn heterogeneous_region_and_mark_outputs_composite_in_authored_order() {
        let site_id = FamilySiteId {
            mechanism_id: PatternMechanismId(3),
            ordinal: 1,
        };
        let regions = build_canonical_regions_cancellable(
            CanonicalRegionProposal {
                output_layer_id: toniator_domain::PatternOutputLayerId(9),
                source_groups: vec![CanonicalRegionSourceGroup {
                    source_id: CanonicalRegionSourceId::SiteOwners(vec![site_id]),
                    components: vec![
                        CurvePath::polyline(
                            vec![
                                Point2::new(4.0, 4.0),
                                Point2::new(28.0, 4.0),
                                Point2::new(16.0, 21.0),
                            ],
                            PathClosure::Closed,
                        )
                        .expect("region closes"),
                    ],
                }],
            },
            CanonicalRegionLimits::default(),
            || false,
        )
        .expect("region canonicalizes")
        .0;
        let region_output = RenderOutputLayer::new(
            toniator_domain::PatternOutputLayerId(9),
            GeometryOutput::CanonicalRegions(regions),
            Some(vec![ColorValue {
                red: 1.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            }]),
        );
        let mark_output = RenderOutputLayer::new(
            toniator_domain::PatternOutputLayerId(7),
            GeometryOutput::CanonicalMarks(vec![CanonicalMark::Circle {
                source_site_id: site_id,
                center: Point2::new(16.0, 12.0),
                radius: 6.0,
                scope: SiteScope::Canvas,
                provenance: FamilySiteProvenance::Random {
                    candidate_ordinal: 1,
                    accepted_ordinal: 1,
                    exclusion_neighbor_ordinal: None,
                },
                fill_rule: CanonicalFillRule::EvenOdd,
            }]),
            Some(vec![ColorValue {
                red: 0.0,
                green: 0.0,
                blue: 1.0,
                alpha: 1.0,
            }]),
        );
        let empty_output = RenderOutputLayer::new(
            toniator_domain::PatternOutputLayerId(8),
            GeometryOutput::CanonicalRegions(CanonicalRegionSet::empty()),
            Some(Vec::new()),
        );
        let build = |outputs| {
            RenderScene::new_modeled(
                CanvasSpec {
                    width: 32.0,
                    height: 24.0,
                },
                "stage-20r-heterogeneous-family".into(),
                "stage-20r-heterogeneous-realization".into(),
                HalftoneChannelModel::SourceColorAlpha,
                vec![
                    RenderLayer::new_outputs(
                        ChannelId(1),
                        true,
                        ColorValue {
                            red: 0.0,
                            green: 0.0,
                            blue: 1.0,
                            alpha: 1.0,
                        },
                        0.6,
                        outputs,
                    )
                    .expect("heterogeneous layer validates"),
                ],
            )
            .expect("heterogeneous scene validates")
        };
        let region_then_mark = build(vec![
            region_output.clone(),
            empty_output.clone(),
            mark_output.clone(),
        ]);
        let mark_then_region = build(vec![mark_output, empty_output, region_output]);
        assert_eq!(
            region_then_mark.layers()[0]
                .outputs()
                .iter()
                .map(|output| output.output_layer_id.0)
                .collect::<Vec<_>>(),
            vec![9, 8, 7]
        );
        assert_ne!(
            rasterize(&region_then_mark, RasterBackground::Transparent)
                .expect("region-first scene rasterizes")
                .pixels(),
            rasterize(&mark_then_region, RasterBackground::Transparent)
                .expect("mark-first scene rasterizes")
                .pixels()
        );
        let svg = write_svg(&region_then_mark).expect("SVG serialization");
        assert!(
            svg.find("<path").expect("sampled region path emits")
                < svg.find("<circle").expect("solid mark emits")
        );
    }
}

impl RasterizationLimits {
    /// Builds a nonzero flattened-edge admission limit and separate saturated 256-times Boolean allowance.
    /// The Boolean allowance bounds charged resource work without changing canonical scene identity.
    ///
    /// # Errors
    ///
    /// Returns a stable raster-limit diagnostic when the caller disables the required bound.
    pub fn new(max_flattened_edges: usize) -> Result<Self, RenderError> {
        if max_flattened_edges == 0 {
            return Err(RenderError::new(
                "raster.limits.flattened_edges",
                "flattened raster edge limit must be nonzero",
            ));
        }
        Ok(Self {
            max_flattened_edges,
            max_boolean_operations: max_flattened_edges.saturating_mul(256),
        })
    }

    /// Overrides the separate Boolean operation allowance without changing flattened-edge admission.
    ///
    /// Zero deterministically rejects Boolean work. The allowance bounds charged work rather than
    /// proving algorithmic complexity; fixed split-round caps remain active even for usize::MAX.
    pub const fn with_max_boolean_operations(mut self, max_boolean_operations: usize) -> Self {
        self.max_boolean_operations = max_boolean_operations;
        self
    }

    /// Returns the separate request-wide Boolean work allowance, including discarded attempts.
    pub const fn max_boolean_operations(self) -> usize {
        self.max_boolean_operations
    }

    /// Returns the exact maximum number of concrete flattened edges accepted per request.
    pub const fn max_flattened_edges(self) -> usize {
        self.max_flattened_edges
    }
}

impl Default for RasterizationLimits {
    /// Supplies finite flattened-edge admission and independent native-AA Boolean work allowances.
    fn default() -> Self {
        Self {
            max_flattened_edges: DEFAULT_MAX_FLATTENED_RASTER_EDGES,
            max_boolean_operations: DEFAULT_MAX_FLATTENED_RASTER_EDGES.saturating_mul(256),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderScene {
    canvas: CanvasSpec,
    layers: Vec<RenderLayer>,
    /// `None` is the accepted Stage 5 single-layer scene contract. Modeled
    /// scenes opt into the fixed Stage 9C equations without reinterpreting
    /// existing callers before complete-document evaluation is authorized.
    model: Option<HalftoneChannelModel>,
    identity: SceneIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneIdentity {
    family_fingerprint: String,
    realization_fingerprint: String,
    scene_fingerprint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderLayer {
    channel_id: ChannelId,
    visible: bool,
    /// Canonical linear RGBA. It is converted only at output boundaries.
    color: ColorValue,
    opacity: f64,
    outputs: Vec<RenderOutputLayer>,
}

/// One output-owned canonical geometry payload in painter order within a channel.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderOutputLayer {
    /// Stable structural output identity supplied by the domain/pattern pipeline.
    pub output_layer_id: toniator_domain::PatternOutputLayerId,
    /// Canonical geometry consumed only by raster and SVG final consumers.
    pub geometry: Arc<GeometryOutput>,
    /// Optional sampled paint, cardinally aligned to canonical marks or canonical regions.
    pub primitive_paints: Option<Arc<Vec<ColorValue>>>,
    /// Binds producer-owned cell coverage to this exact immutable geometry allocation.
    cell_partition_geometry: Option<Arc<GeometryOutput>>,
}

impl RenderOutputLayer {
    /// Wraps renderer-owned geometry and optional paint for immutable, ordinarily ordered sharing.
    pub fn new(
        output_layer_id: toniator_domain::PatternOutputLayerId,
        geometry: GeometryOutput,
        primitive_paints: Option<Vec<ColorValue>>,
    ) -> Self {
        Self {
            output_layer_id,
            geometry: Arc::new(geometry),
            primitive_paints: primitive_paints.map(Arc::new),
            cell_partition_geometry: None,
        }
    }

    /// Retains shared cache payloads in ordinary paint order without cloning geometry or paint.
    pub fn from_shared(
        output_layer_id: toniator_domain::PatternOutputLayerId,
        geometry: Arc<GeometryOutput>,
        primitive_paints: Option<Arc<Vec<ColorValue>>>,
    ) -> Self {
        Self {
            output_layer_id,
            geometry,
            primitive_paints,
            cell_partition_geometry: None,
        }
    }

    /// Attaches the canonical producer's cell-partition declaration to this immutable payload.
    /// Only a producer that confines each primitive to a distinct complete structural cell may
    /// declare DisjointCells. Replacing geometry or using Arc::make_mut invalidates the attachment;
    /// this method does not inspect shapes, infer Pattern behavior, or authorize arbitrary unions.
    pub fn with_mark_paint_partition(
        mut self,
        partition: toniator_geometry::CanonicalMarkPaintPartition,
    ) -> Self {
        self.cell_partition_geometry = matches!(
            partition,
            toniator_geometry::CanonicalMarkPaintPartition::DisjointCells
        )
        .then(|| Arc::clone(&self.geometry));
        self
    }

    /// Reports whether construction's disjoint-cell invariant still names this exact mark payload.
    /// Geometry replacement drops eligibility; sampled paint is excluded by the consuming layer.
    fn has_disjoint_cell_partition(&self) -> bool {
        self.cell_partition_geometry
            .as_ref()
            .is_some_and(|geometry| Arc::ptr_eq(geometry, &self.geometry))
            && matches!(self.geometry(), GeometryOutput::CanonicalMarks(_))
    }

    /// Returns the immutable canonical geometry behind this painter-ordered output.
    pub fn geometry(&self) -> &GeometryOutput {
        self.geometry.as_ref()
    }

    /// Returns sampled primitive paint without exposing shared-storage mutation.
    pub fn primitive_paints(&self) -> Option<&[ColorValue]> {
        self.primitive_paints.as_deref().map(Vec::as_slice)
    }

    /// Clones only the immutable geometry handle for cache/scene publication.
    pub fn shared_geometry(&self) -> Arc<GeometryOutput> {
        Arc::clone(&self.geometry)
    }

    /// Clones only the optional immutable paint handle for cache/scene publication.
    pub fn shared_primitive_paints(&self) -> Option<Arc<Vec<ColorValue>>> {
        self.primitive_paints.as_ref().map(Arc::clone)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GeometryOutput {
    CircularMarks(Vec<CanonicalCircleMark>),
    CanonicalMarks(Vec<CanonicalMark>),
    CanonicalStrokes(Vec<CanonicalStroke>),
    /// One connected output shares paint across paths and ordinary isolated-point circles.
    CanonicalConnections(toniator_geometry::CanonicalConnections),
    /// Geometry-owned, closed positive regions with fixed nonzero fill semantics.
    CanonicalRegions(CanonicalRegionSet),
}

/// Borrowed primitive batches preserve one output's identity and paint while sharing consumer logic.
#[derive(Clone, Copy, Debug)]
pub enum GeometryOutputPart<'a> {
    CircularMarks(&'a [CanonicalCircleMark]),
    CanonicalMarks(&'a [CanonicalMark]),
    CanonicalStrokes(&'a [CanonicalStroke]),
    CanonicalRegions(&'a CanonicalRegionSet),
}

impl GeometryOutput {
    /// Visits retained primitives without cloning geometry, inventing output layers or resampling.
    /// Connected strokes precede circles inside their single solid-painted output.
    pub fn parts(&self) -> impl Iterator<Item = GeometryOutputPart<'_>> {
        let (first, second) = match self {
            Self::CircularMarks(value) => (GeometryOutputPart::CircularMarks(value), None),
            Self::CanonicalMarks(value) => (GeometryOutputPart::CanonicalMarks(value), None),
            Self::CanonicalStrokes(value) => (GeometryOutputPart::CanonicalStrokes(value), None),
            Self::CanonicalRegions(value) => (GeometryOutputPart::CanonicalRegions(value), None),
            Self::CanonicalConnections(value) => (
                GeometryOutputPart::CanonicalStrokes(&value.strokes),
                Some(GeometryOutputPart::CanonicalMarks(&value.isolated_points)),
            ),
        };
        [Some(first), second].into_iter().flatten()
    }

    /// Counts all retained primitives across a single canonical output, including isolated points.
    pub fn primitive_count(&self) -> usize {
        self.parts().fold(0_usize, |total, part| {
            total.saturating_add(match part {
                GeometryOutputPart::CircularMarks(value) => value.len(),
                GeometryOutputPart::CanonicalMarks(value) => value.len(),
                GeometryOutputPart::CanonicalStrokes(value) => value.len(),
                GeometryOutputPart::CanonicalRegions(value) => value.regions().len(),
            })
        })
    }
}

/// Renderer-owned immutable source-colored circle. Stage 9D may adapt the
/// accepted Stage 9B realization into this DTO without making rendering depend
/// on pattern realization or source sampling crates.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceColorCircle {
    pub mark: CanonicalCircleMark,
    pub paint: ColorValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderError {
    path: &'static str,
    message: &'static str,
}

impl RenderError {
    pub const fn new(path: &'static str, message: &'static str) -> Self {
        Self { path, message }
    }

    pub const fn path(&self) -> &'static str {
        self.path
    }

    pub const fn message(&self) -> &'static str {
        self.message
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

impl Error for RenderError {}

impl RenderScene {
    /// Builds one unmodeled scene after validating every layer and complete canonical identity.
    ///
    /// # Errors
    ///
    /// Returns stable canvas, layer, geometry, paint, or duplicate-channel diagnostics.
    pub fn new(
        canvas: CanvasSpec,
        family_fingerprint: String,
        realization_fingerprint: String,
        layers: Vec<RenderLayer>,
    ) -> Result<Self, RenderError> {
        Self::build(
            canvas,
            family_fingerprint,
            realization_fingerprint,
            None,
            layers,
        )
    }

    /// Constructs a Stage 9C scene with fixed, non-selectable model semantics.
    pub fn new_modeled(
        canvas: CanvasSpec,
        family_fingerprint: String,
        realization_fingerprint: String,
        model: HalftoneChannelModel,
        layers: Vec<RenderLayer>,
    ) -> Result<Self, RenderError> {
        Self::build(
            canvas,
            family_fingerprint,
            realization_fingerprint,
            Some(model),
            layers,
        )
    }

    /// Validates ordered scene authority and computes its complete canonical geometry fingerprint.
    ///
    /// # Errors
    ///
    /// Source-colored scene paint resolves to solid/absent ink only after full domain validation;
    /// original geometry and already opaque sampled paint remain shared.
    /// Returns stable canvas, identity, model topology, geometry, paint, or channel diagnostics.
    fn build(
        canvas: CanvasSpec,
        family_fingerprint: String,
        realization_fingerprint: String,
        model: Option<HalftoneChannelModel>,
        mut layers: Vec<RenderLayer>,
    ) -> Result<Self, RenderError> {
        validate_canvas(&canvas)?;
        if family_fingerprint.is_empty() || realization_fingerprint.is_empty() {
            return Err(RenderError::new(
                "scene.identity",
                "family and realization identities must not be empty",
            ));
        }
        if layers.is_empty() {
            return Err(RenderError::new(
                "scene.layers",
                "at least one layer is required",
            ));
        }
        if matches!(model, Some(HalftoneChannelModel::SourceColorAlpha)) && layers.len() != 1 {
            return Err(RenderError::new(
                "scene.layers",
                "SourceColorAlpha requires exactly one ordered source-colored layer",
            ));
        }
        let mut channel_ids = HashSet::new();
        for layer in &layers {
            validate_layer(layer)?;
            match model {
                None => {
                    if layer
                        .outputs
                        .iter()
                        .any(|output| output.primitive_paints.is_some())
                    {
                        return Err(RenderError::new(
                            "scene.layers",
                            "unmodeled legacy scenes cannot carry sampled per-mark paints",
                        ));
                    }
                }
                Some(HalftoneChannelModel::Rgb | HalftoneChannelModel::Cmyk) => {
                    if layer
                        .outputs
                        .iter()
                        .any(|output| output.primitive_paints.is_some())
                    {
                        return Err(RenderError::new(
                            "scene.layers",
                            "RGB and CMYK layers must use solid paint",
                        ));
                    }
                }
                Some(HalftoneChannelModel::SourceColorAlpha) => {
                    if layer
                        .outputs
                        .iter()
                        .any(|output| output.primitive_paints.is_none())
                    {
                        return Err(RenderError::new(
                            "scene.layers",
                            "SourceColorAlpha requires sampled paint for every ordered output",
                        ));
                    }
                }
            }
            if !channel_ids.insert(layer.channel_id) {
                return Err(RenderError::new(
                    "scene.layers",
                    "layer channel IDs must be unique while preserving supplied order",
                ));
            }
        }
        if model == Some(HalftoneChannelModel::SourceColorAlpha) {
            normalize_source_ink(&mut layers)?;
        }
        let scene_fingerprint = scene_fingerprint(
            &canvas,
            &family_fingerprint,
            &realization_fingerprint,
            model,
            &layers,
        );
        Ok(Self {
            canvas,
            layers,
            model,
            identity: SceneIdentity {
                family_fingerprint,
                realization_fingerprint,
                scene_fingerprint,
            },
        })
    }

    /// Counts every retained primitive across every ordered channel output.
    ///
    /// The count is a diagnostic projection only: it neither merges ordered
    /// outputs nor changes their painter order or canonical geometry.
    pub fn circular_mark_count(&self) -> usize {
        self.layers
            .iter()
            .flat_map(|layer| layer.outputs())
            .map(|output| match output.geometry() {
                GeometryOutput::CircularMarks(marks) => marks.len(),
                GeometryOutput::CanonicalMarks(marks) => marks.len(),
                GeometryOutput::CanonicalStrokes(strokes) => strokes.len(),
                GeometryOutput::CanonicalConnections(value) => value
                    .strokes
                    .len()
                    .saturating_add(value.isolated_points.len()),
                GeometryOutput::CanonicalRegions(regions) => regions.regions().len(),
            })
            .sum()
    }

    pub fn canvas(&self) -> &CanvasSpec {
        &self.canvas
    }
    pub fn layers(&self) -> &[RenderLayer] {
        &self.layers
    }
    pub const fn model(&self) -> Option<HalftoneChannelModel> {
        self.model
    }
    pub fn identity(&self) -> &SceneIdentity {
        &self.identity
    }
}

/// Resolves validated renderer-owned source paint to solid ink without changing original geometry.
/// Positive source paint becomes opaque; zero remains absent. Authored channel opacity stays
/// separate and applies once to the completed local plate. Existing
/// opaque paint allocations stay shared. Authored project values and upstream mark selection stay
/// outside this consumer boundary; invalid domains are rejected before this function is called.
/// # Errors
/// Returns a fallible paint allocation diagnostic before any scene is published.
fn normalize_source_ink(layers: &mut [RenderLayer]) -> Result<(), RenderError> {
    for layer in layers {
        for output in &mut layer.outputs {
            let Some(paints) = &output.primitive_paints else {
                continue;
            };
            if paints
                .iter()
                .any(|paint| paint.alpha > 0.0 && paint.alpha < 1.0)
            {
                let mut opaque = Vec::new();
                opaque.try_reserve_exact(paints.len()).map_err(|_| {
                    RenderError::new(
                        "scene.layer.source_color",
                        "solid source paint allocation failed",
                    )
                })?;
                opaque.extend(paints.iter().cloned().map(|mut paint| {
                    if paint.alpha > 0.0 {
                        paint.alpha = 1.0;
                    }
                    paint
                }));
                output.primitive_paints = Some(Arc::new(opaque));
            }
        }
    }
    Ok(())
}

impl SceneIdentity {
    pub fn family_fingerprint(&self) -> &str {
        &self.family_fingerprint
    }
    pub fn realization_fingerprint(&self) -> &str {
        &self.realization_fingerprint
    }
    pub fn scene_fingerprint(&self) -> &str {
        &self.scene_fingerprint
    }
}

impl RenderLayer {
    /// Admits one construction-owned disjoint-cell output with uniformly opaque solid source paint.
    /// Channel opacity stays separate from local paint; sampled/translucent paints retain painter
    /// order and authored-alpha overlap buildup. Admission is constant work at every density.
    fn has_disjoint_solid_partition(&self) -> bool {
        let [output] = self.outputs.as_slice() else {
            return false;
        };
        self.color.alpha == 1.0
            && output.primitive_paints().is_none()
            && output.has_disjoint_cell_partition()
    }
    /// Builds one solid-paint output layer with its structural output identity retained for rendering.
    ///
    /// # Errors
    ///
    /// Returns stable presentation or geometry diagnostics before scene construction.
    pub fn new_for_output(
        channel_id: ChannelId,
        visible: bool,
        color: ColorValue,
        opacity: f64,
        output_layer_id: toniator_domain::PatternOutputLayerId,
        geometry: GeometryOutput,
    ) -> Result<Self, RenderError> {
        Self::new_outputs(
            channel_id,
            visible,
            color,
            opacity,
            vec![RenderOutputLayer::new(output_layer_id, geometry, None)],
        )
    }

    /// Builds one legacy single-output layer without retaining a duplicate geometry projection.
    ///
    /// # Errors
    ///
    /// Returns stable presentation or geometry diagnostics before scene
    /// construction. The legacy [`Self::geometry`] accessor projects the sole
    /// normalized output by reference.
    pub fn new(
        channel_id: ChannelId,
        visible: bool,
        color: ColorValue,
        opacity: f64,
        geometry: GeometryOutput,
    ) -> Result<Self, RenderError> {
        let layer = Self {
            channel_id,
            visible,
            color,
            opacity,
            outputs: vec![RenderOutputLayer::new(
                toniator_domain::PatternOutputLayerId(0),
                geometry,
                None,
            )],
        };
        validate_layer(&layer)?;
        Ok(layer)
    }

    /// Builds the one SourceColorAlpha layer from Stage 9B's immutable marked
    /// paint. The per-mark source alpha has already determined inclusion and
    /// color sampling; it is applied here exactly once with layer opacity.
    pub fn new_source_color(
        channel_id: ChannelId,
        visible: bool,
        opacity: f64,
        marks: Vec<SourceColorCircle>,
    ) -> Result<Self, RenderError> {
        let geometry = GeometryOutput::CircularMarks(
            marks
                .iter()
                .map(|source_mark| source_mark.mark.clone())
                .collect(),
        );
        let mark_paints: Vec<ColorValue> = marks
            .into_iter()
            .map(|source_mark| ColorValue {
                red: source_mark.paint.red,
                green: source_mark.paint.green,
                blue: source_mark.paint.blue,
                alpha: source_mark.paint.alpha,
            })
            .collect();
        let layer = Self {
            channel_id,
            visible,
            color: ColorValue {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
            opacity,
            outputs: vec![RenderOutputLayer::new(
                toniator_domain::PatternOutputLayerId(0),
                geometry,
                Some(mark_paints),
            )],
        };
        validate_layer(&layer)?;
        Ok(layer)
    }

    /// Builds one source-colored layer over generalized canonical mark geometry.
    ///
    /// # Errors
    ///
    /// Returns stable geometry/paint cardinality or presentation diagnostics.
    pub fn new_source_color_geometry(
        channel_id: ChannelId,
        visible: bool,
        opacity: f64,
        marks: Vec<CanonicalMark>,
        paints: Vec<ColorValue>,
    ) -> Result<Self, RenderError> {
        let layer = Self {
            channel_id,
            visible,
            color: ColorValue {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
            opacity,
            outputs: vec![RenderOutputLayer::new(
                toniator_domain::PatternOutputLayerId(0),
                GeometryOutput::CanonicalMarks(marks),
                Some(paints),
            )],
        };
        validate_layer(&layer)?;
        Ok(layer)
    }

    pub const fn channel_id(&self) -> ChannelId {
        self.channel_id
    }
    pub const fn visible(&self) -> bool {
        self.visible
    }
    pub fn color(&self) -> &ColorValue {
        &self.color
    }
    pub const fn opacity(&self) -> f64 {
        self.opacity
    }
    /// Returns every channel output in deterministic painter order.
    pub fn outputs(&self) -> &[RenderOutputLayer] {
        &self.outputs
    }
    /// Returns the first ordered output geometry as the legacy read-only projection.
    ///
    /// The reference aliases the canonical first output; this compatibility
    /// accessor never retains or clones a second geometry payload.
    pub fn geometry(&self) -> &GeometryOutput {
        self.outputs[0].geometry()
    }

    /// Builds an ordered output layer with channel-owned presentation authority.
    ///
    /// # Errors
    ///
    /// Returns stable presentation, output identity, geometry, or sampled-paint diagnostics.
    pub fn new_outputs(
        channel_id: ChannelId,
        visible: bool,
        color: ColorValue,
        opacity: f64,
        outputs: Vec<RenderOutputLayer>,
    ) -> Result<Self, RenderError> {
        if outputs.is_empty() {
            return Err(RenderError::new(
                "scene.layer.outputs",
                "at least one ordered output is required",
            ));
        }
        let layer = Self {
            channel_id,
            visible,
            color,
            opacity,
            outputs,
        };
        validate_layer(&layer)?;
        Ok(layer)
    }

    /// Retargets the sole legacy output projection to an explicit structural output ID.
    ///
    /// # Errors
    ///
    /// Returns an output validation diagnostic if the retained layer invariant is violated.
    pub fn with_output_layer_id(
        mut self,
        output_layer_id: toniator_domain::PatternOutputLayerId,
    ) -> Result<Self, RenderError> {
        self.outputs[0].output_layer_id = output_layer_id;
        validate_layer(&self)?;
        Ok(self)
    }
}

fn validate_canvas(canvas: &CanvasSpec) -> Result<(), RenderError> {
    if !canvas.width.is_finite()
        || !canvas.height.is_finite()
        || canvas.width <= 0.0
        || canvas.height <= 0.0
    {
        return Err(RenderError::new(
            "scene.canvas",
            "canvas dimensions must be positive and finite",
        ));
    }
    Ok(())
}

/// Validates one immutable layer's presentation, geometry, and optional per-mark paint contract.
///
/// # Errors
///
/// Returns the first stable non-finite, invalid-radius, paint-cardinality, or alpha diagnostic.
fn validate_layer(layer: &RenderLayer) -> Result<(), RenderError> {
    for value in [
        layer.color.red,
        layer.color.green,
        layer.color.blue,
        layer.color.alpha,
        layer.opacity,
    ] {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(RenderError::new(
                "scene.layer.presentation",
                "color and opacity must be finite values within 0.0..=1.0",
            ));
        }
    }
    if layer.outputs.is_empty() {
        return Err(RenderError::new(
            "scene.layer.outputs",
            "at least one ordered output is required",
        ));
    }
    let mut ids = HashSet::new();
    for output in &layer.outputs {
        if !ids.insert(output.output_layer_id) {
            return Err(RenderError::new(
                "scene.layer.outputs",
                "output layer IDs must be unique in painter order",
            ));
        }
        validate_output_geometry(output)?;
    }
    Ok(())
}

/// Validates one output geometry and its optional sampled paint without changing channel presentation.
///
/// # Errors
///
/// Returns stable geometry or sampled-paint diagnostics before scene construction.
fn validate_output_geometry(output: &RenderOutputLayer) -> Result<(), RenderError> {
    validate_geometry(output.geometry())?;
    if let Some(paints) = &output.primitive_paints {
        if matches!(
            output.geometry(),
            GeometryOutput::CanonicalStrokes(_) | GeometryOutput::CanonicalConnections(_)
        ) {
            return Err(RenderError::new(
                "scene.layer.source_color",
                "canonical strokes require solid channel paint",
            ));
        }
        let primitives = match output.geometry() {
            GeometryOutput::CircularMarks(marks) => marks.len(),
            GeometryOutput::CanonicalMarks(marks) => marks.len(),
            GeometryOutput::CanonicalRegions(regions) => regions.regions().len(),
            GeometryOutput::CanonicalStrokes(_) | GeometryOutput::CanonicalConnections(_) => 0,
        };
        if paints.len() != primitives {
            return Err(RenderError::new(
                "scene.layer.source_color",
                "source-colored paint count must match canonical primitive count",
            ));
        }
        for paint in paints.iter() {
            for value in [paint.red, paint.green, paint.blue, paint.alpha] {
                if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                    return Err(RenderError::new(
                        "scene.layer.source_color",
                        "source-colored paint must be finite values within 0.0..=1.0",
                    ));
                }
            }
            if !matches!(output.geometry(), GeometryOutput::CanonicalRegions(_))
                && paint.alpha != 1.0
            {
                return Err(RenderError::new(
                    "scene.layer.source_color",
                    "sampled per-mark paint alpha must be exactly 1.0",
                ));
            }
        }
    }
    Ok(())
}

/// Validates the same canonical geometry for scene construction and geometry-only measurement.
///
/// # Errors
/// Returns the established invalid-circle, mark, stroke, or region diagnostic.
fn validate_geometry(geometry: &GeometryOutput) -> Result<(), RenderError> {
    if let GeometryOutput::CanonicalConnections(value) = geometry
        && value
            .isolated_points
            .iter()
            .any(|mark| !matches!(mark, CanonicalMark::Circle { .. }))
    {
        return Err(RenderError::new(
            "scene.layer.connections",
            "isolated connected points must be canonical circles",
        ));
    }

    for part in geometry.parts() {
        match part {
            GeometryOutputPart::CircularMarks(marks) => {
                if marks.iter().any(|mark| {
                    !mark.center.is_finite() || !mark.radius.is_finite() || mark.radius < 0.0
                }) {
                    return Err(RenderError::new(
                        "scene.layer.geometry",
                        "canonical circle geometry must be finite and nonnegative",
                    ));
                }
            }
            GeometryOutputPart::CanonicalMarks(marks) => {
                if marks.iter().any(|mark| match mark {
                    CanonicalMark::DeferredPath(mark) => !mark.is_valid(),

                    CanonicalMark::Circle { center, radius, .. } => {
                        !center.is_finite() || !radius.is_finite() || *radius < 0.0
                    }
                    CanonicalMark::ClosedPath(mark) => {
                        !mark.bounds.min.is_finite() || !mark.bounds.max.is_finite()
                    }
                }) {
                    return Err(RenderError::new(
                        "scene.layer.geometry",
                        "canonical mark geometry must be finite",
                    ));
                }
            }
            GeometryOutputPart::CanonicalStrokes(strokes) => {
                if strokes.iter().any(|stroke| {
                    !stroke.nominal_basis.is_finite()
                        || stroke.nominal_basis <= 0.0
                        || stroke.path.bounds().is_err()
                        || stroke.outline.bounds.is_some_and(|bounds| {
                            !bounds.min.is_finite() || !bounds.max.is_finite()
                        })
                        || stroke.profile.iter().any(|sample| {
                            !sample.center.is_finite()
                                || !sample.width.is_finite()
                                || sample.width < 0.0
                                || !sample.normalized_thickness.is_finite()
                                || !(0.0..=2.0).contains(&sample.normalized_thickness)
                        })
                        || stroke.outline.fill_rule != CanonicalFillRule::NonZero
                        || stroke
                            .outline
                            .contours
                            .iter()
                            .any(|contour| contour.segments.is_empty())
                }) {
                    return Err(RenderError::new(
                        "scene.layer.geometry",
                        "canonical stroke geometry must be finite",
                    ));
                }
            }
            GeometryOutputPart::CanonicalRegions(regions) => {
                if regions.regions().iter().any(|region| {
                    region.area <= 0.0
                        || !region.area.is_finite()
                        || !region.bounds.min.is_finite()
                        || !region.bounds.max.is_finite()
                }) {
                    return Err(RenderError::new(
                        "scene.layer.geometry",
                        "canonical regions must be finite positive-area geometry",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Hashes ordered canonical geometry and presentation without deriving any renderer behavior.
///
/// Legacy circular adapters retain their accepted byte contract. Generalized marks include their
/// complete family-site provenance, explicit fill semantics, and construction geometry so scene
/// cache identity cannot conflate distinct authored-shape output. Producer-owned coverage
/// partitions also participate, so ordered paint never reuses a partitioned scene identity.
fn scene_fingerprint(
    canvas: &CanvasSpec,
    family: &str,
    realization: &str,
    model: Option<HalftoneChannelModel>,
    layers: &[RenderLayer],
) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    add_scene_bytes(
        &mut hash,
        b"toniator-stage-5-render-scene-v2".iter().copied(),
    );
    add_scene_bytes(&mut hash, family.bytes());
    add_scene_bytes(&mut hash, realization.bytes());
    if let Some(model) = model {
        add_scene_bytes(
            &mut hash,
            [match model {
                HalftoneChannelModel::Rgb => 1,
                HalftoneChannelModel::Cmyk => 2,
                HalftoneChannelModel::SourceColorAlpha => 3,
            }],
        );
    }
    add_scene_bytes(&mut hash, canvas.width.to_bits().to_le_bytes());
    add_scene_bytes(&mut hash, canvas.height.to_bits().to_le_bytes());
    // The complete scene identity includes ordered presentation. Family and
    // realization identities remain the independent geometry identities.
    for layer in layers {
        add_scene_bytes(&mut hash, layer.channel_id.0.to_le_bytes());
        add_scene_bytes(&mut hash, [u8::from(layer.visible)]);
        add_scene_bytes(&mut hash, layer.color.red.to_bits().to_le_bytes());
        add_scene_bytes(&mut hash, layer.color.green.to_bits().to_le_bytes());
        add_scene_bytes(&mut hash, layer.color.blue.to_bits().to_le_bytes());
        add_scene_bytes(&mut hash, layer.color.alpha.to_bits().to_le_bytes());
        add_scene_bytes(&mut hash, layer.opacity.to_bits().to_le_bytes());
        if layer.outputs.len() > 1 {
            add_scene_bytes(&mut hash, [0x4f]);
            add_scene_bytes(&mut hash, (layer.outputs.len() as u64).to_le_bytes());
        }
        for output in &layer.outputs {
            if output.has_disjoint_cell_partition() {
                add_scene_bytes(&mut hash, b"disjoint-cell-coverage-v1".iter().copied());
            }
            if let GeometryOutput::CanonicalConnections(value) = output.geometry() {
                add_scene_bytes(&mut hash, [0x43, 0x4e]);
                add_scene_bytes(&mut hash, (value.strokes.len() as u64).to_le_bytes());
                add_scene_bytes(
                    &mut hash,
                    (value.isolated_points.len() as u64).to_le_bytes(),
                );
            }
            if layer.outputs.len() > 1 {
                add_scene_bytes(&mut hash, output.output_layer_id.0.to_le_bytes());
            }
            for part in output.geometry().parts() {
                match part {
                    GeometryOutputPart::CircularMarks(marks) => {
                        add_scene_bytes(&mut hash, (marks.len() as u64).to_le_bytes());
                        for mark in marks {
                            add_scene_bytes(
                                &mut hash,
                                mark.source_site_id.first_dimension_id.to_le_bytes(),
                            );
                            add_scene_bytes(
                                &mut hash,
                                mark.source_site_id.first_index.to_le_bytes(),
                            );
                            add_scene_bytes(
                                &mut hash,
                                mark.source_site_id.second_dimension_id.to_le_bytes(),
                            );
                            add_scene_bytes(
                                &mut hash,
                                mark.source_site_id.second_index.to_le_bytes(),
                            );
                            add_scene_bytes(&mut hash, mark.center.x.to_bits().to_le_bytes());
                            add_scene_bytes(&mut hash, mark.center.y.to_bits().to_le_bytes());
                            add_scene_bytes(&mut hash, mark.radius.to_bits().to_le_bytes());
                            add_scene_bytes(
                                &mut hash,
                                [match mark.scope {
                                    toniator_geometry::SiteScope::Canvas => 1,
                                    toniator_geometry::SiteScope::Guard => 2,
                                }],
                            );
                            for contributor in &mark.provenance.contributors {
                                append_scene_guide_instance(&mut hash, *contributor);
                            }
                        }
                    }
                    GeometryOutputPart::CanonicalMarks(marks) => {
                        add_scene_bytes(&mut hash, (marks.len() as u64).to_le_bytes());
                        for mark in marks {
                            match mark {
                                CanonicalMark::DeferredPath(mark) => {
                                    add_scene_bytes(&mut hash, [3]);
                                    append_scene_family_site_id(&mut hash, mark.source_site_id);
                                    append_scene_scope(&mut hash, mark.scope);
                                    append_scene_provenance(&mut hash, &mark.provenance);
                                    append_scene_fill_rule(&mut hash, mark.fill_rule);
                                    add_scene_bytes(&mut hash, [1]);
                                    add_scene_bytes(
                                        &mut hash,
                                        (mark.prototype.path().segments().len() as u64)
                                            .to_le_bytes(),
                                    );
                                    add_scene_bytes(&mut hash, [2]);
                                    for value in [
                                        mark.scale,
                                        mark.orientation_degrees,
                                        mark.destination.x,
                                        mark.destination.y,
                                        mark.prototype.anchor().x,
                                        mark.prototype.anchor().y,
                                    ] {
                                        add_scene_bytes(&mut hash, value.to_bits().to_le_bytes());
                                    }
                                    add_scene_bytes(
                                        &mut hash,
                                        mark.prototype.fingerprint().to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        format!("{:?}", mark.coverage).bytes(),
                                    );
                                }

                                CanonicalMark::Circle {
                                    source_site_id,
                                    center,
                                    radius,
                                    scope,
                                    provenance,
                                    fill_rule,
                                } => {
                                    add_scene_bytes(&mut hash, [1]);
                                    append_scene_family_site_id(&mut hash, *source_site_id);
                                    append_scene_scope(&mut hash, *scope);
                                    append_scene_provenance(&mut hash, provenance);
                                    append_scene_fill_rule(&mut hash, *fill_rule);
                                    add_scene_bytes(&mut hash, [1]);
                                    add_scene_bytes(&mut hash, 1_u64.to_le_bytes());
                                    add_scene_bytes(&mut hash, [0]);
                                    add_scene_bytes(&mut hash, center.x.to_bits().to_le_bytes());
                                    add_scene_bytes(&mut hash, center.y.to_bits().to_le_bytes());
                                    add_scene_bytes(&mut hash, radius.to_bits().to_le_bytes());
                                }
                                CanonicalMark::ClosedPath(mark) => {
                                    add_scene_bytes(&mut hash, [2]);
                                    append_scene_family_site_id(&mut hash, mark.source_site_id);
                                    append_scene_scope(&mut hash, mark.scope);
                                    append_scene_provenance(&mut hash, &mark.provenance);
                                    append_scene_fill_rule(&mut hash, mark.fill_rule);
                                    add_scene_bytes(&mut hash, [2]);
                                    add_scene_bytes(
                                        &mut hash,
                                        u64::try_from(mark.path.segments().len())
                                            .expect("usize fits u64")
                                            .to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        [match mark.path.closure() {
                                            toniator_geometry::PathClosure::Open => 1,
                                            toniator_geometry::PathClosure::Closed => 2,
                                        }],
                                    );
                                    for segment in mark.path.segments() {
                                        match segment {
                                            CurveSegment::Line(line) => {
                                                add_scene_bytes(&mut hash, [1]);
                                                for point in [line.start(), line.end()] {
                                                    add_scene_bytes(
                                                        &mut hash,
                                                        point.x.to_bits().to_le_bytes(),
                                                    );
                                                    add_scene_bytes(
                                                        &mut hash,
                                                        point.y.to_bits().to_le_bytes(),
                                                    );
                                                }
                                            }
                                            CurveSegment::CubicBezier(cubic) => {
                                                add_scene_bytes(&mut hash, [2]);
                                                for point in [
                                                    cubic.start(),
                                                    cubic.control_1(),
                                                    cubic.control_2(),
                                                    cubic.end(),
                                                ] {
                                                    add_scene_bytes(
                                                        &mut hash,
                                                        point.x.to_bits().to_le_bytes(),
                                                    );
                                                    add_scene_bytes(
                                                        &mut hash,
                                                        point.y.to_bits().to_le_bytes(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    GeometryOutputPart::CanonicalStrokes(strokes) => {
                        add_scene_bytes(&mut hash, [3]);
                        add_scene_bytes(&mut hash, (strokes.len() as u64).to_le_bytes());
                        for stroke in strokes {
                            match &stroke.source_id {
                                toniator_geometry::CanonicalStrokeSourceId::Structural(id) => {
                                    append_scene_structural_path_instance(&mut hash, *id);
                                }
                                toniator_geometry::CanonicalStrokeSourceId::Connection(id) => {
                                    add_scene_bytes(&mut hash, [0x43]);
                                    add_scene_bytes(&mut hash, id.output_layer_id.0.to_le_bytes());
                                    add_scene_bytes(
                                        &mut hash,
                                        id.component_minimum.mechanism_id.0.to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        (id.component_minimum.ordinal as u64).to_le_bytes(),
                                    );
                                    add_scene_bytes(&mut hash, id.component_ordinal.to_le_bytes());
                                    add_scene_bytes(
                                        &mut hash,
                                        id.first_endpoint.mechanism_id.0.to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        (id.first_endpoint.ordinal as u64).to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        id.last_endpoint.mechanism_id.0.to_le_bytes(),
                                    );
                                    add_scene_bytes(
                                        &mut hash,
                                        (id.last_endpoint.ordinal as u64).to_le_bytes(),
                                    );
                                    add_scene_bytes(&mut hash, id.ordinal.to_le_bytes());
                                }
                                toniator_geometry::CanonicalStrokeSourceId::Maze(id) => {
                                    add_scene_bytes(&mut hash, [0x4d]);
                                    add_scene_bytes(&mut hash, id.output_layer_id.0.to_le_bytes());
                                    add_scene_bytes(&mut hash, id.wall.first.0.to_le_bytes());
                                    add_scene_bytes(&mut hash, id.wall.second.0.to_le_bytes());
                                }
                            }
                            add_scene_bytes(
                                &mut hash,
                                stroke
                                    .source_structure_id
                                    .map_or(0, |id| id.0)
                                    .to_le_bytes(),
                            );
                            add_scene_bytes(
                                &mut hash,
                                stroke.nominal_basis.to_bits().to_le_bytes(),
                            );
                            add_scene_bytes(
                                &mut hash,
                                [
                                    match stroke.style.join {
                                        toniator_domain::StrokeJoin::Round => 1,
                                    },
                                    match stroke.style.cap {
                                        toniator_domain::StrokeCap::Round => 1,
                                    },
                                ],
                            );
                            add_scene_bytes(
                                &mut hash,
                                [match stroke.path.closure() {
                                    toniator_geometry::PathClosure::Open => 1,
                                    toniator_geometry::PathClosure::Closed => 2,
                                }],
                            );
                            add_scene_bytes(
                                &mut hash,
                                (stroke.path.segments().len() as u64).to_le_bytes(),
                            );
                            for segment in stroke.path.segments() {
                                match segment {
                                    CurveSegment::Line(line) => {
                                        add_scene_bytes(&mut hash, [1]);
                                        for point in [line.start(), line.end()] {
                                            add_scene_bytes(
                                                &mut hash,
                                                point.x.to_bits().to_le_bytes(),
                                            );
                                            add_scene_bytes(
                                                &mut hash,
                                                point.y.to_bits().to_le_bytes(),
                                            );
                                        }
                                    }
                                    CurveSegment::CubicBezier(cubic) => {
                                        add_scene_bytes(&mut hash, [2]);
                                        for point in [
                                            cubic.start(),
                                            cubic.control_1(),
                                            cubic.control_2(),
                                            cubic.end(),
                                        ] {
                                            add_scene_bytes(
                                                &mut hash,
                                                point.x.to_bits().to_le_bytes(),
                                            );
                                            add_scene_bytes(
                                                &mut hash,
                                                point.y.to_bits().to_le_bytes(),
                                            );
                                        }
                                    }
                                }
                            }
                            for sample in &stroke.profile {
                                add_scene_bytes(&mut hash, sample.center.x.to_bits().to_le_bytes());
                                add_scene_bytes(&mut hash, sample.center.y.to_bits().to_le_bytes());
                                add_scene_bytes(
                                    &mut hash,
                                    sample.location.segment_index().to_le_bytes(),
                                );
                                add_scene_bytes(
                                    &mut hash,
                                    sample.location.parameter().to_bits().to_le_bytes(),
                                );
                                add_scene_bytes(
                                    &mut hash,
                                    sample.normalized_thickness.to_bits().to_le_bytes(),
                                );
                                add_scene_bytes(&mut hash, sample.width.to_bits().to_le_bytes());
                            }
                            append_scene_fill_rule(&mut hash, stroke.outline.fill_rule);
                            if !matches!(
                                stroke.outline.coverage,
                                toniator_geometry::MaterializationCoverage::Complete
                            ) {
                                add_scene_bytes(
                                    &mut hash,
                                    format!("{:?}", stroke.outline.coverage).bytes(),
                                );
                            }
                            add_scene_bytes(
                                &mut hash,
                                (stroke.outline.contours.len() as u64).to_le_bytes(),
                            );
                            for contour in &stroke.outline.contours {
                                add_scene_bytes(
                                    &mut hash,
                                    (contour.segments.len() as u64).to_le_bytes(),
                                );
                                for segment in &contour.segments {
                                    append_scene_outline_segment(&mut hash, segment);
                                }
                            }
                        }
                    }
                    GeometryOutputPart::CanonicalRegions(regions) => {
                        add_scene_bytes(&mut hash, [4]);
                        add_scene_bytes(&mut hash, regions.fingerprint().bytes());
                    }
                }
            }
            if model.is_some() {
                if let Some(paints) = &output.primitive_paints {
                    add_scene_bytes(&mut hash, [1]);
                    for paint in paints.iter() {
                        add_scene_bytes(&mut hash, paint.red.to_bits().to_le_bytes());
                        add_scene_bytes(&mut hash, paint.green.to_bits().to_le_bytes());
                        add_scene_bytes(&mut hash, paint.blue.to_bits().to_le_bytes());
                        add_scene_bytes(&mut hash, paint.alpha.to_bits().to_le_bytes());
                    }
                } else {
                    add_scene_bytes(&mut hash, [0]);
                }
            }
        }
    }
    format!("fnv1a64:{hash:016x}")
}

/// Applies one FNV-1a byte sequence at the scene identity boundary.
fn add_scene_bytes(hash: &mut u64, bytes: impl IntoIterator<Item = u8>) {
    for byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// Appends a generalized canonical mark's evaluator-emission ID in a fixed binary form.
fn append_scene_family_site_id(hash: &mut u64, site_id: toniator_geometry::FamilySiteId) {
    add_scene_bytes(hash, site_id.mechanism_id.0.to_le_bytes());
    add_scene_bytes(
        hash,
        u64::try_from(site_id.ordinal)
            .expect("usize fits u64")
            .to_le_bytes(),
    );
}

/// Appends the final canvas-scope discriminator retained by generalized canonical geometry.
fn append_scene_scope(hash: &mut u64, scope: toniator_geometry::SiteScope) {
    add_scene_bytes(
        hash,
        [match scope {
            toniator_geometry::SiteScope::Canvas => 1,
            toniator_geometry::SiteScope::Guard => 2,
        }],
    );
}

/// Appends the complete discriminant and ordered payload of truthful family-site provenance.
fn append_scene_provenance(hash: &mut u64, provenance: &toniator_geometry::FamilySiteProvenance) {
    match provenance {
        toniator_geometry::FamilySiteProvenance::GuideIntersection { contributors } => {
            add_scene_bytes(hash, [1]);
            append_scene_guide_instances(hash, contributors);
        }
        toniator_geometry::FamilySiteProvenance::AlongGuide {
            guide_id,
            guide_order,
            sequence,
            absolute_arc_position_bits,
            local_arc_position_bits,
        } => {
            add_scene_bytes(hash, [2]);
            append_scene_guide_instance(hash, *guide_id);
            add_scene_bytes(
                hash,
                u64::try_from(*guide_order)
                    .expect("usize fits u64")
                    .to_le_bytes(),
            );
            add_scene_bytes(hash, sequence.to_le_bytes());
            add_scene_bytes(hash, absolute_arc_position_bits.to_le_bytes());
            add_scene_bytes(hash, local_arc_position_bits.to_le_bytes());
        }
        toniator_geometry::FamilySiteProvenance::Random {
            candidate_ordinal,
            accepted_ordinal,
            exclusion_neighbor_ordinal,
        } => {
            add_scene_bytes(hash, [3]);
            for value in [candidate_ordinal, accepted_ordinal] {
                add_scene_bytes(
                    hash,
                    u64::try_from(*value).expect("usize fits u64").to_le_bytes(),
                );
            }
            match exclusion_neighbor_ordinal {
                Some(value) => {
                    add_scene_bytes(hash, [1]);
                    add_scene_bytes(
                        hash,
                        u64::try_from(*value).expect("usize fits u64").to_le_bytes(),
                    );
                }
                None => add_scene_bytes(hash, [0]),
            }
        }
        toniator_geometry::FamilySiteProvenance::CurveGuideIntersection { contributors } => {
            add_scene_bytes(hash, [4]);
            add_scene_bytes(
                hash,
                u64::try_from(contributors.len())
                    .expect("usize fits u64")
                    .to_le_bytes(),
            );
            for contributor in contributors {
                append_scene_curve_location(hash, contributor);
            }
        }
        toniator_geometry::FamilySiteProvenance::CurveAlongGuide {
            location,
            guide_order,
            sequence,
            absolute_arc_position_bits,
            local_arc_position_bits,
        } => {
            add_scene_bytes(hash, [5]);
            append_scene_curve_location(hash, location);
            add_scene_bytes(
                hash,
                u64::try_from(*guide_order)
                    .expect("usize fits u64")
                    .to_le_bytes(),
            );
            add_scene_bytes(hash, sequence.to_le_bytes());
            add_scene_bytes(hash, absolute_arc_position_bits.to_le_bytes());
            add_scene_bytes(hash, local_arc_position_bits.to_le_bytes());
        }
        toniator_geometry::FamilySiteProvenance::AlongParametricCurve {
            location,
            path_order,
            sequence,
            absolute_arc_position_bits,
            local_arc_position_bits,
        } => {
            add_scene_bytes(hash, [6]);
            append_scene_curve_location(hash, location);
            add_scene_bytes(
                hash,
                u64::try_from(*path_order)
                    .expect("usize fits u64")
                    .to_le_bytes(),
            );
            add_scene_bytes(hash, sequence.to_le_bytes());
            add_scene_bytes(hash, absolute_arc_position_bits.to_le_bytes());
            add_scene_bytes(hash, local_arc_position_bits.to_le_bytes());
        }
    }
}

/// Appends one ordered straight-guide contributor list with an explicit count delimiter.
fn append_scene_guide_instances(
    hash: &mut u64,
    contributors: &[toniator_geometry::GuideInstanceId],
) {
    add_scene_bytes(
        hash,
        u64::try_from(contributors.len())
            .expect("usize fits u64")
            .to_le_bytes(),
    );
    for contributor in contributors {
        append_scene_guide_instance(hash, *contributor);
    }
}

/// Appends one complete dimension/index/component guide identity.
fn append_scene_guide_instance(hash: &mut u64, guide: toniator_geometry::GuideInstanceId) {
    add_scene_bytes(hash, guide.dimension_id.to_le_bytes());
    add_scene_bytes(hash, guide.index.to_le_bytes());
    add_scene_bytes(hash, guide.component_ordinal.to_le_bytes());
}

/// Appends one exact curve contributor location.
fn append_scene_curve_location(hash: &mut u64, location: &StructuralPathLocationProvenance) {
    append_scene_structural_path_instance(hash, location.path);
    add_scene_bytes(
        hash,
        u64::try_from(location.segment_index)
            .expect("usize fits u64")
            .to_le_bytes(),
    );
    add_scene_bytes(hash, location.parameter_bits.to_le_bytes());
}

/// Appends the typed source and ordered component identity used by path-derived scene geometry.
fn append_scene_structural_path_instance(hash: &mut u64, path: StructuralPathInstanceId) {
    match path.source {
        StructuralPathSourceId::GuideDimension(id) => {
            add_scene_bytes(hash, [1]);
            add_scene_bytes(hash, id.0.to_le_bytes());
        }
        StructuralPathSourceId::ParametricCurve(id) => {
            add_scene_bytes(hash, [2]);
            add_scene_bytes(hash, id.0.to_le_bytes());
        }
    }
    add_scene_bytes(hash, path.repetition_index.to_le_bytes());
    add_scene_bytes(hash, path.component_ordinal.to_le_bytes());
}

/// Appends canonical fill semantics explicitly instead of relying on renderer defaults.
fn append_scene_fill_rule(hash: &mut u64, fill_rule: CanonicalFillRule) {
    add_scene_bytes(
        hash,
        [match fill_rule {
            CanonicalFillRule::EvenOdd => 1,
            CanonicalFillRule::NonZero => 2,
        }],
    );
}

/// Appends one derived outline segment in a stable scene-identity representation.
fn append_scene_outline_segment(hash: &mut u64, segment: &CurveSegment) {
    match segment {
        CurveSegment::Line(line) => {
            add_scene_bytes(hash, [1]);
            for point in [line.start(), line.end()] {
                add_scene_bytes(hash, point.x.to_bits().to_le_bytes());
                add_scene_bytes(hash, point.y.to_bits().to_le_bytes());
            }
        }
        CurveSegment::CubicBezier(cubic) => {
            add_scene_bytes(hash, [2]);
            for point in [
                cubic.start(),
                cubic.control_1(),
                cubic.control_2(),
                cubic.end(),
            ] {
                add_scene_bytes(hash, point.x.to_bits().to_le_bytes());
                add_scene_bytes(hash, point.y.to_bits().to_le_bytes());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RasterBackground {
    OpaqueBlack,
    OpaqueWhite,
    Transparent,
}

impl RasterBackground {
    /// Selects the final-consumer PNG backing used when the caller supplies no override.
    ///
    /// This policy reads only the authoritative channel model and never enters document,
    /// canonical-scene, renderer-geometry, or cache identity. Unmodeled legacy scenes retain
    /// their historical transparent default.
    pub const fn default_for_model(model: Option<HalftoneChannelModel>) -> Self {
        match model {
            Some(HalftoneChannelModel::Rgb) => Self::OpaqueBlack,
            Some(HalftoneChannelModel::Cmyk) => Self::OpaqueWhite,
            Some(HalftoneChannelModel::SourceColorAlpha) | None => Self::Transparent,
        }
    }
}

/// Final-consumer raster edge policy. This is deliberately absent from the
/// canonical scene: it affects only PNG consumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RasterAntialiasing {
    On,
    Off,
}

/// Resolves source-colored ink sampling without changing source-driven canonical geometry.
/// Source-colored print artwork uses one hard center sample per raster pixel so neighboring
/// opaque marks select an authored paint instead of mixing antialiased coverage fields.
/// RGB, CMYK and unmodeled outputs retain the caller's antialiasing choice.
fn output_antialiasing(
    model: Option<HalftoneChannelModel>,
    requested: RasterAntialiasing,
) -> RasterAntialiasing {
    if model == Some(HalftoneChannelModel::SourceColorAlpha) {
        RasterAntialiasing::Off
    } else {
        requested
    }
}

/// Request-local edge/AA-Boolean work state shared across layers and marks.
/// Sample queries preserve these allowances; their bounded target/edge loops poll cancellation.
struct RasterWork<'a> {
    remaining_edges: usize,
    /// Consumer-selected absolute curve sagitta in the final coordinate frame.
    area_curve_tolerance: f64,
    remaining_boolean_operations: usize,
    /// Bounds retained optional split-support metadata across the complete preparation run.
    remaining_spatial_certificate_bytes: usize,
    /// Enables one final-overlay precision attempt only after existing typed fallbacks fail.
    refine_final_overlay: bool,
    antialiasing: RasterAntialiasing,
    is_cancelled: &'a (dyn Fn() -> bool + Sync),
    completed_units: usize,
    /// Already issued logical units consumed without re-reporting during an exact layer retry.
    suppressed_retry_units: usize,
    total_units: usize,
    report_progress: &'a (dyn Fn(usize, usize) + Sync),
    preview_clip: Option<PreviewTransform>,
}

/// Discards optional raster progress for compatibility entry points.
fn ignore_raster_progress(_completed: usize, _total: usize) {}

impl<'a> RasterWork<'a> {
    /// Initializes a test raster budget without observing production primitive progress.
    #[cfg(test)]
    fn new(
        limits: RasterizationLimits,
        antialiasing: RasterAntialiasing,
        is_cancelled: &'a (dyn Fn() -> bool + Sync),
    ) -> Self {
        Self::with_progress(
            limits,
            antialiasing,
            is_cancelled,
            0,
            &ignore_raster_progress,
        )
    }

    /// Initializes request-wide edge/progress accounting and the finite retained spatial-proof allowance.
    fn with_progress(
        limits: RasterizationLimits,
        antialiasing: RasterAntialiasing,
        is_cancelled: &'a (dyn Fn() -> bool + Sync),
        total_units: usize,
        report_progress: &'a (dyn Fn(usize, usize) + Sync),
    ) -> Self {
        Self {
            remaining_edges: limits.max_flattened_edges(),
            area_curve_tolerance: 1.0 / 64.0,
            remaining_boolean_operations: limits.max_boolean_operations(),
            remaining_spatial_certificate_bytes: 8 * 1024 * 1024,
            refine_final_overlay: false,
            antialiasing,
            is_cancelled,
            completed_units: 0,
            suppressed_retry_units: 0,
            total_units,
            report_progress,
            preview_clip: None,
        }
    }

    /// Tests the final preview canvas rectangle without clipping canonical geometry.
    fn contains_sample(&self, x: f64, y: f64) -> bool {
        self.preview_clip.is_none_or(|clip| {
            x >= clip.offset_x && x < clip.right && y >= clip.offset_y && y < clip.bottom
        })
    }

    /// Rejects cancellation before a bounded raster boundary can mutate a local surface.
    fn check(&self) -> Result<(), RenderError> {
        (!(self.is_cancelled)())
            .then_some(())
            .ok_or(RenderError::new(
                "evaluation.cancelled",
                "rasterization was cancelled",
            ))
    }

    /// Consumes one concrete flattened edge from the entire request budget.
    fn edge(&mut self) -> Result<(), RenderError> {
        self.check()?;
        self.remaining_edges = self.remaining_edges.checked_sub(1).ok_or(RenderError::new(
            "raster.limits.flattened_edges",
            "flattened raster edge limit exceeded",
        ))?;
        Ok(())
    }

    /// Reports one logical primitive after private composition, suppressing units already issued
    /// by a discarded area attempt so a single exact retry cannot duplicate progress.
    fn primitive(&mut self) {
        if self.suppressed_retry_units != 0 {
            self.suppressed_retry_units -= 1;
            return;
        }
        self.completed_units = self.completed_units.saturating_add(1);
        (self.report_progress)(self.completed_units.min(self.total_units), self.total_units);
    }

    /// Reports completion of one parallel composition, background, or quantization phase.
    fn parallel_phase(&mut self) {
        self.primitive();
    }
}

/// Checked pixel extent for a final PNG consumer. It maps canonical document
/// coordinates to output pixels and never changes the scene canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutputRasterTarget {
    width: u32,
    height: u32,
}

impl OutputRasterTarget {
    /// Returns the maximum pixel count admitted by the final-output renderer.
    ///
    /// This is a renderer resource bound, not a PNG format dimension limit.
    pub const fn maximum_pixels() -> u64 {
        MAX_OUTPUT_PIXELS
    }

    /// Checks final PNG dimensions against the shared positive-size and pixel-budget authority.
    ///
    /// # Errors
    /// Returns `output.target` for zero dimensions or an over-budget surface.
    pub fn new(width: u32, height: u32) -> Result<Self, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::new(
                "output.target",
                "dimensions must be positive",
            ));
        }
        if u64::from(width) * u64::from(height) > MAX_OUTPUT_PIXELS {
            return Err(RenderError::new(
                "output.target",
                "pixel count exceeds output safety limit",
            ));
        }
        Ok(Self { width, height })
    }

    /// Resolves the normal document output size without evaluating or changing its canvas.
    ///
    /// # Errors
    /// Returns the native integral-canvas or shared output-budget diagnostic.
    pub fn for_canvas(canvas: &CanvasSpec) -> Result<Self, RenderError> {
        Self::new(
            integral_dimension(canvas.width)?,
            integral_dimension(canvas.height)?,
        )
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }
}

/// Checked, renderer-owned pixel extent and presentation backing for a derived preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreviewRasterTarget {
    width: u32,
    height: u32,
    viewport: Option<PreviewViewport>,
    background: RasterBackground,
}

/// Retains exact finite transform bits so crop placement participates in raster identity only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PreviewViewport {
    origin_x: u64,
    origin_y: u64,
    scale: u64,
}

impl PreviewRasterTarget {
    /// Checks a fitted preview extent against the renderer's bounded pixel allocation authority.
    ///
    /// # Errors
    /// Returns `preview.target` for zero dimensions or an over-budget surface.
    pub fn new(width: u32, height: u32) -> Result<Self, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::new(
                "preview.target",
                "dimensions must be positive",
            ));
        }
        if u64::from(width) * u64::from(height) > MAX_PREVIEW_PIXELS {
            return Err(RenderError::new(
                "preview.target",
                "pixel count exceeds preview safety limit",
            ));
        }
        Ok(Self {
            width,
            height,
            viewport: None,
            background: RasterBackground::Transparent,
        })
    }

    /// Checks a viewport-sized raster with a canonical-document origin and physical pixel scale.
    ///
    /// Negative origins retain letterbox space in the target's requested presentation backing.
    /// The uniform scale maps one document unit to physical pixels; neither the canvas nor
    /// canonical geometry is changed.
    ///
    /// # Errors
    /// Returns `preview.target` for invalid extents or non-finite/non-positive transforms.
    pub fn for_viewport(
        width: u32,
        height: u32,
        origin_x: f64,
        origin_y: f64,
        scale: f64,
    ) -> Result<Self, RenderError> {
        let mut target = Self::new(width, height)?;
        if !origin_x.is_finite()
            || !origin_y.is_finite()
            || !scale.is_finite()
            || scale <= 0.0
            || !(origin_x * scale).is_finite()
            || !(origin_y * scale).is_finite()
        {
            return Err(RenderError::new(
                "preview.target",
                "viewport transform must be finite with positive scale",
            ));
        }
        target.viewport = Some(PreviewViewport {
            origin_x: (if origin_x == 0.0 { 0.0 } else { origin_x }).to_bits(),
            origin_y: (if origin_y == 0.0 { 0.0 } else { origin_y }).to_bits(),
            scale: scale.to_bits(),
        });
        Ok(target)
    }

    /// Returns the exact canonical crop origin and physical pixel scale, or the fitted policy.
    pub fn viewport(self) -> Option<(f64, f64, f64)> {
        self.viewport.map(|value| {
            (
                f64::from_bits(value.origin_x),
                f64::from_bits(value.origin_y),
                f64::from_bits(value.scale),
            )
        })
    }

    /// Selects a preview-only backing before final RGBA8 conversion.
    pub const fn with_background(mut self, background: RasterBackground) -> Self {
        self.background = background;
        self
    }

    /// Returns the preview-only backing without changing scene or export authority.
    pub const fn background(self) -> RasterBackground {
        self.background
    }

    /// Describes only the derived raster target, including exact crop-transform bits.
    pub fn raster_identity(self) -> String {
        let background = match self.background {
            RasterBackground::Transparent => "transparent",
            RasterBackground::OpaqueBlack => "black",
            RasterBackground::OpaqueWhite => "white",
        };
        match self.viewport {
            Some(value) => format!(
                "{}x{}:viewport:{:016x}:{:016x}:{:016x}:{background}",
                self.width, self.height, value.origin_x, value.origin_y, value.scale
            ),
            None => format!("{}x{}:fit:{background}", self.width, self.height),
        }
    }
    pub const fn width(self) -> u32 {
        self.width
    }
    pub const fn height(self) -> u32 {
        self.height
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterSurface {
    width: u32,
    height: u32,
    /// Straight, 8-bit sRGBA in row-major pixel order.
    pixels: Vec<u8>,
}

/// One opaque geometric union mask at an explicit output target.
///
/// Bytes are exactly zero or one. Paint, layer opacity, channel model, background, and
/// antialiasing are absent; each one marks a production-renderer center sample inside at least
/// one canonical primitive. This is a measurement result, not a scene or geometry authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OccupancyMask {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    covered_pixels: usize,
}

/// Per-pixel count of distinct canonical mark footprints at center-sampled resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkMultiplicityMask {
    width: u32,
    height: u32,
    counts: Vec<u32>,
}

impl MarkMultiplicityMask {
    /// Returns the measured width without modifying the canonical output.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the measured height without modifying the canonical output.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Borrows row-major overlap counts, including zero-count canvas pixels.
    pub fn counts(&self) -> &[u32] {
        &self.counts
    }
}

/// One finite, positive document-space crop for geometric occupancy measurement.
///
/// The raster consumer validates containment in the document canvas; this type contains no
/// geometry and does not crop or reconstruct canonical primitives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OccupancyWindow {
    origin_x: f64,
    origin_y: f64,
    width: f64,
    height: f64,
}

impl OccupancyWindow {
    /// Constructs a finite positive document-space window, without assuming a canvas.
    ///
    /// # Errors
    /// Returns `raster.window` for nonfinite coordinates or nonpositive extents.
    pub fn new(origin_x: f64, origin_y: f64, width: f64, height: f64) -> Result<Self, RenderError> {
        if ![origin_x, origin_y, width, height]
            .into_iter()
            .all(f64::is_finite)
            || width <= 0.0
            || height <= 0.0
        {
            return Err(RenderError::new(
                "raster.window",
                "occupancy window must have finite coordinates and positive extents",
            ));
        }
        Ok(Self {
            origin_x,
            origin_y,
            width,
            height,
        })
    }

    /// Returns the document-space crop origin and extents.
    pub const fn components(self) -> (f64, f64, f64, f64) {
        (self.origin_x, self.origin_y, self.width, self.height)
    }
}

impl OccupancyMask {
    /// Returns the explicit output width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the explicit output height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Borrows row-major binary occupancy bytes without changing the union.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Returns the number of output sample centers inside at least one primitive.
    pub const fn covered_pixels(&self) -> usize {
        self.covered_pixels
    }

    /// Returns the occupied fraction of a checked positive-size explicit target.
    pub fn fraction(&self) -> f64 {
        self.covered_pixels as f64 / self.pixels.len() as f64
    }
}

impl RasterSurface {
    /// Builds one validated straight-sRGBA raster surface from an already allocated byte buffer.
    ///
    /// # Errors
    ///
    /// Returns `raster.surface` when dimensions are invalid or their checked
    /// byte count does not match the supplied buffer. This constructor never
    /// reallocates or changes caller-owned pixel bytes.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::new(
                "raster.surface",
                "dimensions must be positive",
            ));
        }
        let expected_byte_count = raster_byte_count(width, height)?;
        if pixels.len() != expected_byte_count {
            return Err(RenderError::new(
                "raster.surface",
                "straight sRGBA buffer length does not match dimensions",
            ));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

#[derive(Clone, Copy, Debug)]
struct PremultipliedLinearPixel {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

/// Receives one existing canonical coverage result without changing how geometry is traversed.
///
/// The RGBA implementation retains its two historical compositing formulas. The occupancy
/// implementation marks a binary union independently of appearance or painter order.
trait RasterPixelSink {
    const IS_OCCUPANCY: bool;

    /// Applies one accepted ellipse coverage to the destination representation.
    fn paint_ellipse(&mut self, index: usize, coverage: f64, color: &ColorValue, opacity: f64);

    /// Applies one accepted closed-shape coverage to the destination representation.
    fn paint_shape(&mut self, index: usize, coverage: f64, color: &ColorValue, opacity: f64);
}

impl RasterPixelSink for Vec<PremultipliedLinearPixel> {
    const IS_OCCUPANCY: bool = false;

    /// Applies the existing ellipse premultiplied source-over arithmetic exactly once.
    ///
    /// # Panics
    /// Panics only if a shared geometry walker supplies an index outside its checked target.
    fn paint_ellipse(&mut self, index: usize, coverage: f64, color: &ColorValue, opacity: f64) {
        let source_alpha = (color.alpha * opacity * coverage).clamp(0.0, 1.0);
        let destination = &mut self[index];
        let remaining = 1.0 - source_alpha;
        destination.red = color.red * source_alpha + destination.red * remaining;
        destination.green = color.green * source_alpha + destination.green * remaining;
        destination.blue = color.blue * source_alpha + destination.blue * remaining;
        destination.alpha = source_alpha + destination.alpha * remaining;
    }

    /// Applies the existing closed-shape, stroke, and region source-over arithmetic once.
    ///
    /// # Panics
    /// Panics only if a shared geometry walker supplies an index outside its checked target.
    fn paint_shape(&mut self, index: usize, coverage: f64, color: &ColorValue, opacity: f64) {
        source_over(
            &mut self[index],
            shape_source_pixel(coverage, color, opacity),
        );
    }
}

/// Forms the shared closed-shape source with the historical multiplication order, before source-over.
fn shape_source_pixel(coverage: f64, color: &ColorValue, opacity: f64) -> PremultipliedLinearPixel {
    PremultipliedLinearPixel {
        red: color.red * color.alpha * opacity * coverage,
        green: color.green * color.alpha * opacity * coverage,
        blue: color.blue * color.alpha * opacity * coverage,
        alpha: color.alpha * opacity * coverage,
    }
}

/// Reconstructs exactly one opaque-union emission into its original untouched transparent pixel.
/// Eligibility guarantees a single final coverage emission per pixel; opacity is applied afterwards.
fn opaque_coverage_pixel(coverage: f64, color: &ColorValue) -> PremultipliedLinearPixel {
    let mut pixel = background_pixel(RasterBackground::Transparent);
    source_over(&mut pixel, shape_source_pixel(coverage, color, 1.0));
    pixel
}

impl RasterPixelSink for OccupancyMask {
    const IS_OCCUPANCY: bool = true;

    /// Records one ellipse hit without allocating color storage or applying layer appearance.
    ///
    /// # Panics
    /// Panics only if a shared geometry walker supplies an index outside its checked target.
    fn paint_ellipse(&mut self, index: usize, _coverage: f64, _color: &ColorValue, _opacity: f64) {
        if self.pixels[index] == 0 {
            self.pixels[index] = 1;
            self.covered_pixels += 1;
        }
    }

    /// Records one filled-path hit idempotently, including overlap across primitives.
    ///
    /// # Panics
    /// Panics only if a shared geometry walker supplies an index outside its checked target.
    fn paint_shape(&mut self, index: usize, _coverage: f64, _color: &ColorValue, _opacity: f64) {
        self.paint_ellipse(index, 1.0, _color, _opacity);
    }
}

impl RasterPixelSink for MarkMultiplicityMask {
    const IS_OCCUPANCY: bool = true;

    /// Counts one canonical circular-mark hit at one center sample.
    ///
    /// # Panics
    /// The checked raster target and preflighted mark count guarantee a valid index and u32 sum.
    fn paint_ellipse(&mut self, index: usize, _coverage: f64, _color: &ColorValue, _opacity: f64) {
        self.counts[index] += 1;
    }

    /// Counts one even-odd closed-mark hit, never individual path segments.
    ///
    /// # Panics
    /// The checked raster target and preflighted mark count guarantee a valid index and u32 sum.
    fn paint_shape(&mut self, index: usize, coverage: f64, color: &ColorValue, opacity: f64) {
        self.paint_ellipse(index, coverage, color, opacity);
    }
}

/// Rasterizes one canonical scene at native integral canvas dimensions with transparent-aware AA.
///
/// # Errors
///
/// Returns stable target, cancellation, flattening, edge-limit, or surface diagnostics.
pub fn rasterize(
    scene: &RenderScene,
    background: RasterBackground,
) -> Result<RasterSurface, RenderError> {
    rasterize_cancellable(scene, background, RasterizationLimits::default(), &|| false)
}

/// Rasterizes canonical geometry with one caller-owned edge budget and cancellation probe.
///
/// # Errors
///
/// Returns cancellation or any stable target, flattening, edge-limit, or surface diagnostic.
pub fn rasterize_cancellable(
    scene: &RenderScene,
    background: RasterBackground,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RasterSurface, RenderError> {
    rasterize_cancellable_with_progress(
        scene,
        background,
        limits,
        is_cancelled,
        &ignore_raster_progress,
    )
}

/// Rasterizes canonical geometry while reporting completed primitive units.
///
/// Progress is consumer-only and excluded from pixels, scene identity, cache
/// identity, edge policy, and cancellation. A primitive is reported only after
/// all of its pixels have been composited into private layer storage.
/// Source-colored native PNG output follows the shared hard-sampled print consumer;
/// fitted and cropped workspace previews apply the same solid-ink sample policy.
///
/// # Errors
///
/// Returns the same cancellation, target, flattening, edge-limit, or surface
/// diagnostics as [`rasterize_cancellable`] without publishing partial pixels.
pub fn rasterize_cancellable_with_progress(
    scene: &RenderScene,
    background: RasterBackground,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<RasterSurface, RenderError> {
    if scene.model == Some(HalftoneChannelModel::SourceColorAlpha) {
        return rasterize_output_cancellable_with_progress(
            scene,
            background,
            Some(native_output_target(scene)?),
            RasterAntialiasing::Off,
            limits,
            is_cancelled,
            report_progress,
        );
    }
    let prepared_scene = materialization::prepare_scene(scene, is_cancelled)?;
    let scene = prepared_scene.as_ref();

    let total_primitives = raster_progress_unit_count(scene);
    let mut work = RasterWork::with_progress(
        limits,
        RasterAntialiasing::On,
        is_cancelled,
        total_primitives,
        report_progress,
    );
    // All native document-canvas rasterization crosses the same checked final
    // consumer boundary as an explicit output target before allocation.
    let native_target = native_output_target(scene)?;
    if scene.model.is_none() {
        return rasterize_stage5(scene, background, &mut work);
    }

    let width = native_target.width;
    let height = native_target.height;
    let model = scene.model.expect("modeled scene");
    let mut linear_pixels = begin_model_composition(model, width, height)?;
    for layer in &scene.layers {
        let layer_pixels = rasterize_layer(layer, width, height, &mut work)?;
        compose_model_layer(model, &mut linear_pixels, &layer_pixels, is_cancelled)?;
    }
    finish_model_composition(model, &mut linear_pixels, is_cancelled)?;
    work.parallel_phase();
    apply_background(&mut linear_pixels, background, is_cancelled)?;
    work.parallel_phase();
    let surface = pixels_from_linear(width, height, linear_pixels, is_cancelled)?;
    work.parallel_phase();
    Ok(surface)
}

/// Rerasterizes immutable canonical geometry for a PNG consumer.
/// Source-colored output uses hard center samples for solid ink and transparent holes;
/// RGB and CMYK retain the caller's antialiasing choice. Workspace preview is separate.
///
/// # Errors
///
/// Returns stable target, flattening, edge-limit, or surface diagnostics.
pub fn rasterize_output(
    scene: &RenderScene,
    background: RasterBackground,
    target: Option<OutputRasterTarget>,
    antialiasing: RasterAntialiasing,
) -> Result<RasterSurface, RenderError> {
    rasterize_output_cancellable(
        scene,
        background,
        target,
        antialiasing,
        RasterizationLimits::default(),
        &|| false,
    )
}

/// Rerasterizes explicit output with a caller-owned shared edge budget and cancellation probe.
///
/// # Errors
///
/// Returns cancellation or stable target, flattening, edge-limit, or surface diagnostics.
pub fn rasterize_output_cancellable(
    scene: &RenderScene,
    background: RasterBackground,
    target: Option<OutputRasterTarget>,
    antialiasing: RasterAntialiasing,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RasterSurface, RenderError> {
    rasterize_output_cancellable_with_progress(
        scene,
        background,
        target,
        antialiasing,
        limits,
        is_cancelled,
        &|_, _| {},
    )
}

/// Rasterizes a final output target with actual primitive progress and cooperative cancellation.
///
/// Consumer background, dimensions and antialiasing never mutate canonical geometry. Explicit
/// transforms are validated before materialization or pixel allocation. Source-colored final
/// output uses the shared hard print sampling policy; other models retain their original path.
///
/// # Errors
/// Returns cancellation or checked target, flattening, edge-limit, and surface diagnostics.
pub fn rasterize_output_cancellable_with_progress(
    scene: &RenderScene,
    background: RasterBackground,
    target: Option<OutputRasterTarget>,
    antialiasing: RasterAntialiasing,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<RasterSurface, RenderError> {
    let antialiasing = output_antialiasing(scene.model, antialiasing);
    if target.is_none() && matches!(antialiasing, RasterAntialiasing::On) {
        return rasterize_cancellable_with_progress(
            scene,
            background,
            limits,
            is_cancelled,
            report_progress,
        );
    }
    let target = match target {
        Some(target) => target,
        None => native_output_target(scene)?,
    };
    let transform = OutputTransform::for_scene(scene, target);
    CanonicalRasterTransform::output(transform).validate()?;
    let prepared_scene = materialization::prepare_scene(scene, is_cancelled)?;
    let scene = prepared_scene.as_ref();
    let mut work = RasterWork::with_progress(
        limits,
        antialiasing,
        is_cancelled,
        raster_progress_unit_count(scene),
        report_progress,
    );
    let model = scene.model;
    let mut pixels = match model {
        Some(model) => begin_model_composition(model, target.width, target.height)?,
        None => begin_source_over_composition(target.width, target.height)?,
    };
    for layer in &scene.layers {
        let layer_pixels =
            rasterize_layer_for_output(layer, target, transform, antialiasing, &mut work)?;
        match model {
            Some(model) => compose_model_layer(model, &mut pixels, &layer_pixels, is_cancelled)?,
            None => compose_source_over_layer(&mut pixels, &layer_pixels, is_cancelled)?,
        }
    }
    if let Some(model) = model {
        finish_model_composition(model, &mut pixels, is_cancelled)?;
    }
    work.parallel_phase();
    apply_background(&mut pixels, background, is_cancelled)?;
    work.parallel_phase();
    let surface = pixels_from_linear(target.width, target.height, pixels, is_cancelled)?;
    work.parallel_phase();
    Ok(surface)
}

/// Measures the center-sampled opaque union of one canonical output at an explicit target.
///
/// This consumer shares the normal renderer's ellipse, canonical closed-mark fill rule,
/// nonzero region, and nonzero stroke-outline traversal. Its fixed antialiasing-off mask excludes paint,
/// opacity, channel model, backing, and source sampling. The same geometry validation used by
/// scene construction runs here; callers keep family and placement frozen across scalar probes.
///
/// # Errors
/// Returns canvas, cancellation, allocation, flattening, or request-wide edge-limit diagnostics
/// without publishing a partial mask. `OutputRasterTarget` has already checked the pixel ceiling.
pub fn rasterize_geometry_occupancy(
    geometry: &GeometryOutput,
    canvas: &CanvasSpec,
    target: OutputRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OccupancyMask, RenderError> {
    rasterize_geometry_occupancy_in_window(geometry, canvas, None, target, limits, is_cancelled)
}

/// Measures distinct overlapping canonical marks with the production AA-off footprint walker.
///
/// Paint and compositing never enter this source-independent calibration observation. Each
/// circle or closed path with its canonical fill rule contributes at most one count to a pixel;
/// the caller may form an expected random-thinning coverage curve from the returned multiplicities.
///
/// # Errors
/// Rejects invalid output transforms, non-mark geometry, excessive mark counts, raster limits,
/// cancellation, or allocation.
pub fn rasterize_mark_multiplicity(
    geometry: &GeometryOutput,
    canvas: &CanvasSpec,
    target: OutputRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<MarkMultiplicityMask, RenderError> {
    validate_canvas(canvas)?;
    let transform = OutputTransform {
        scale_x: f64::from(target.width) / canvas.width,
        scale_y: f64::from(target.height) / canvas.height,
        offset_x: 0.0,
        offset_y: 0.0,
    };
    CanonicalRasterTransform::output(transform).validate()?;
    let prepared_geometry = prepare_geometry_for_canvas(
        geometry,
        canvas,
        toniator_geometry::CANVAS_MATERIALIZATION_CONTRACT,
        is_cancelled,
    )?;
    let geometry = prepared_geometry.as_ref();

    validate_geometry(geometry)?;
    let mark_count = match geometry {
        GeometryOutput::CanonicalMarks(marks) => marks.len(),
        GeometryOutput::CircularMarks(marks) => marks.len(),
        _ => {
            return Err(RenderError::new(
                "density.uniform.geometry",
                "multiplicity measurement requires marks",
            ));
        }
    };
    if mark_count > u32::MAX as usize {
        return Err(RenderError::new(
            "density.uniform.mark_limit",
            "mark count exceeds the overlap counter",
        ));
    }
    let count = raster_pixel_count(target.width, target.height)?;
    let mut counts = Vec::new();
    counts.try_reserve_exact(count).map_err(|_| {
        RenderError::new("raster.allocation", "multiplicity mask allocation failed")
    })?;
    counts.resize(count, 0);
    let mut mask = MarkMultiplicityMask {
        width: target.width,
        height: target.height,
        counts,
    };
    let mut work = RasterWork::with_progress(
        limits,
        RasterAntialiasing::Off,
        is_cancelled,
        0,
        &ignore_raster_progress,
    );
    work.check()?;
    let opaque_white = ColorValue {
        red: 1.0,
        green: 1.0,
        blue: 1.0,
        alpha: 1.0,
    };
    rasterize_output_geometry(
        &mut mask,
        geometry,
        target,
        transform,
        RasterAntialiasing::Off,
        &opaque_white,
        1.0,
        None,
        None,
        &mut work,
    )?;
    work.check()?;
    Ok(mask)
}

/// Measures one document-space window of intact canonical geometry at an explicit target.
///
/// All primitives retain their original coordinates, including those originating outside the
/// window. Only the final consumer clips pixels. A target whose sample pitch matches the full
/// canvas raster in pitch and phase is an exact crop of the full-canvas AA-Off mask.
///
/// # Errors
/// Returns window, canvas, geometry, cancellation, allocation, flattening, or edge diagnostics.
pub fn rasterize_geometry_occupancy_window(
    geometry: &GeometryOutput,
    canvas: &CanvasSpec,
    window: OccupancyWindow,
    target: OutputRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OccupancyMask, RenderError> {
    rasterize_geometry_occupancy_in_window(
        geometry,
        canvas,
        Some(window),
        target,
        limits,
        is_cancelled,
    )
}

/// Applies one validated occupancy crop while retaining the shared canonical raster traversal.
/// The finite positive target frame is validated before materialization or mask allocation.
///
/// # Errors
/// Returns the same stable diagnostics as the public full-canvas and window consumers.
fn rasterize_geometry_occupancy_in_window(
    geometry: &GeometryOutput,
    canvas: &CanvasSpec,
    window: Option<OccupancyWindow>,
    target: OutputRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<OccupancyMask, RenderError> {
    validate_canvas(canvas)?;
    if let Some(window) = window
        && (window.origin_x < 0.0
            || window.origin_y < 0.0
            || window.width > canvas.width - window.origin_x
            || window.height > canvas.height - window.origin_y)
    {
        return Err(RenderError::new(
            "raster.window",
            "occupancy window must lie within the document canvas",
        ));
    }
    let (origin_x, origin_y, extent_x, extent_y) = window.map_or(
        (0.0, 0.0, canvas.width, canvas.height),
        OccupancyWindow::components,
    );
    let transform = OutputTransform {
        scale_x: f64::from(target.width) / extent_x,
        scale_y: f64::from(target.height) / extent_y,
        offset_x: -origin_x * (f64::from(target.width) / extent_x),
        offset_y: -origin_y * (f64::from(target.height) / extent_y),
    };
    CanonicalRasterTransform::output(transform).validate()?;
    let prepared_geometry = prepare_geometry_for_canvas(
        geometry,
        canvas,
        toniator_geometry::CANVAS_MATERIALIZATION_CONTRACT,
        is_cancelled,
    )?;
    let geometry = prepared_geometry.as_ref();

    validate_geometry(geometry)?;
    let mut work = RasterWork::with_progress(
        limits,
        RasterAntialiasing::Off,
        is_cancelled,
        0,
        &ignore_raster_progress,
    );
    work.check()?;
    let count = raster_pixel_count(target.width, target.height)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(count)
        .map_err(|_| RenderError::new("raster.allocation", "occupancy mask allocation failed"))?;
    pixels.resize(count, 0);
    let mut mask = OccupancyMask {
        width: target.width,
        height: target.height,
        pixels,
        covered_pixels: 0,
    };
    let opaque_white = ColorValue {
        red: 1.0,
        green: 1.0,
        blue: 1.0,
        alpha: 1.0,
    };
    rasterize_output_geometry(
        &mut mask,
        geometry,
        target,
        transform,
        RasterAntialiasing::Off,
        &opaque_white,
        1.0,
        None,
        window,
        &mut work,
    )?;
    work.check()?;
    Ok(mask)
}

/// Stable consumer-only identity suitable for a PNG cache. It intentionally
/// includes no source, document, family, realization, or scene mutation: the
/// scene fingerprint is the complete immutable canonical input. Ordinary area and sampled
/// consumers version whole-channel opacity independently of unchanged solid source-ink sampling.
pub fn raster_output_identity(
    scene: &RenderScene,
    background: RasterBackground,
    target: Option<OutputRasterTarget>,
    antialiasing: RasterAntialiasing,
) -> String {
    let antialiasing = output_antialiasing(scene.model, antialiasing);
    let background = match background {
        RasterBackground::OpaqueBlack => "black",
        RasterBackground::OpaqueWhite => "white",
        RasterBackground::Transparent => "transparent",
    };
    let target = target.map_or_else(
        || "native".to_owned(),
        |target| format!("{}x{}", target.width, target.height),
    );
    let consumer = if scene.model == Some(HalftoneChannelModel::SourceColorAlpha) {
        "toniator-raster-output-source-ink-v1"
    } else if antialiasing == RasterAntialiasing::On {
        "toniator-raster-output-channel-plate-area-v3"
    } else {
        "toniator-raster-output-channel-plate-sampled-v4"
    };
    let antialiasing = match antialiasing {
        RasterAntialiasing::On => "on",
        RasterAntialiasing::Off => "off",
    };
    format!(
        "{}:{consumer}:{background}:{target}:{antialiasing}",
        scene.identity.scene_fingerprint
    )
}

/// Rerasterizes canonical scene geometry into a fitted target with its requested backing.
/// This is intentionally not a resample of [`RasterSurface`].
///
/// # Errors
///
/// Returns stable preview-target, flattening, edge-limit, or surface diagnostics.
pub fn rasterize_preview(
    scene: &RenderScene,
    target: PreviewRasterTarget,
) -> Result<RasterSurface, RenderError> {
    rasterize_preview_cancellable(scene, target, RasterizationLimits::default(), &|| false)
}

/// Rasterizes a fitted preview with one caller-owned edge budget and cancellation probe.
///
/// # Errors
///
/// Returns cancellation or stable preview-target, flattening, edge-limit, or surface diagnostics.
pub fn rasterize_preview_cancellable(
    scene: &RenderScene,
    target: PreviewRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RasterSurface, RenderError> {
    rasterize_preview_cancellable_with_progress(
        scene,
        target,
        limits,
        is_cancelled,
        &ignore_raster_progress,
    )
}

/// Rasterizes a fitted or cropped preview while reporting completed canonical primitives.
///
/// Progress is non-authoritative and may be emitted from worker-owned raster
/// work; it never changes the checked target transform, pixels, scene identity, or caching.
/// Source-colored previews use the same solid-ink centers as PNG output at this target.
///
/// # Errors
///
/// Returns the same cancellation, target, flattening, edge-limit, or surface
/// diagnostics as [`rasterize_preview_cancellable`] without partial output.
pub fn rasterize_preview_cancellable_with_progress(
    scene: &RenderScene,
    target: PreviewRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<RasterSurface, RenderError> {
    preview_plates::rasterize(
        scene,
        target,
        limits,
        is_cancelled,
        report_progress,
        None,
        0,
    )
    .map(|(surface, _)| surface)
}

/// Renders an Accurate preview with optional accepted, bounded pre-opacity channel plates.
/// Returned plates are private candidates: callers must publish them only with accepted pixels.
/// Geometry, paint, target, precision and request-wide resource accounting remain authoritative.
/// # Errors
/// Returns ordinary preview diagnostics or cancellation without changing accepted final pixels.
/// Typed allocation refusal may evict optional accepted planes before one ordinary bounded retry.
pub fn rasterize_preview_cached_cancellable_with_progress(
    scene: &RenderScene,
    target: PreviewRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: &(dyn Fn(usize, usize) + Sync),
    accepted: &PreviewPlateCache,
) -> Result<(RasterSurface, PreviewPlateCache), RenderError> {
    preview_plates::rasterize(
        scene,
        target,
        limits,
        is_cancelled,
        report_progress,
        Some(accepted),
        128 * 1024 * 1024,
    )
}

#[derive(Clone, Copy)]
struct PreviewTransform {
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    right: f64,
    bottom: f64,
}
impl PreviewTransform {
    /// Maps canonical geometry into fitted or cropped physical pixels and retains canvas clipping.
    fn for_scene(scene: &RenderScene, target: PreviewRasterTarget) -> Self {
        if let Some((origin_x, origin_y, scale)) = target.viewport() {
            let offset_x = -origin_x * scale;
            let offset_y = -origin_y * scale;
            return Self {
                scale,
                offset_x,
                offset_y,
                right: offset_x + scene.canvas.width * scale,
                bottom: offset_y + scene.canvas.height * scale,
            };
        }
        let scale = (f64::from(target.width) / scene.canvas.width)
            .min(f64::from(target.height) / scene.canvas.height);
        let offset_x = (f64::from(target.width) - scene.canvas.width * scale) / 2.0;
        let offset_y = (f64::from(target.height) - scene.canvas.height * scale) / 2.0;
        Self {
            scale,
            offset_x,
            offset_y,
            right: offset_x + scene.canvas.width * scale,
            bottom: offset_y + scene.canvas.height * scale,
        }
    }
}

/// Rasterizes an unmodeled scene through the shared AA-on area path and ordinary layer source-over.
///
/// # Errors
///
/// Returns target, cancellation, flattening, edge-limit, or surface diagnostics.
fn rasterize_stage5(
    scene: &RenderScene,
    background: RasterBackground,
    work: &mut RasterWork<'_>,
) -> Result<RasterSurface, RenderError> {
    let target = native_output_target(scene)?;
    let width = target.width;
    let height = target.height;
    let background = background_pixel(background);
    let mut linear_pixels = allocate_linear_pixels(width, height, background)?;
    for layer in &scene.layers {
        let layer_pixels = rasterize_layer(layer, width, height, work)?;
        for (destination, source) in linear_pixels.iter_mut().zip(layer_pixels) {
            source_over(destination, source);
        }
    }
    let surface = pixels_from_linear(width, height, linear_pixels, work.is_cancelled)?;
    work.parallel_phase();
    Ok(surface)
}

/// Counts canonical primitives and final parallel phases for raster progress.
fn raster_progress_unit_count(scene: &RenderScene) -> usize {
    let primitives = scene
        .layers
        .iter()
        .filter(|layer| layer.visible)
        .flat_map(|layer| &layer.outputs)
        .fold(0_usize, |total, output| {
            let count = match output.geometry() {
                GeometryOutput::CircularMarks(marks) => marks.len(),
                GeometryOutput::CanonicalMarks(marks) => marks.len(),
                GeometryOutput::CanonicalStrokes(strokes) => strokes.len(),
                GeometryOutput::CanonicalConnections(value) => value
                    .strokes
                    .len()
                    .saturating_add(value.isolated_points.len()),
                GeometryOutput::CanonicalRegions(regions) => regions.regions().len(),
            };
            total.saturating_add(count)
        });
    primitives.saturating_add(3)
}

/// Resolves integral native output dimensions without changing scene geometry.
///
/// # Errors
///
/// Returns the stable output-target diagnostic when either finite canvas
/// dimension is not representable as a positive integral raster dimension.
fn native_output_target(scene: &RenderScene) -> Result<OutputRasterTarget, RenderError> {
    OutputRasterTarget::for_canvas(&scene.canvas)
}

/// Converts one final-consumer background choice into premultiplied linear storage.
fn background_pixel(background: RasterBackground) -> PremultipliedLinearPixel {
    match background {
        RasterBackground::OpaqueBlack => PremultipliedLinearPixel {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        },
        RasterBackground::OpaqueWhite => PremultipliedLinearPixel {
            red: 1.0,
            green: 1.0,
            blue: 1.0,
            alpha: 1.0,
        },
        RasterBackground::Transparent => PremultipliedLinearPixel {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        },
    }
}

/// Returns the checked count of complete pixels in one raster target.
///
/// # Errors
///
/// Returns `raster.buffer.addressability` when the dimensions cannot be represented by a
/// `usize` count on the current target. It imposes no product-size ceiling.
fn raster_pixel_count(width: u32, height: u32) -> Result<usize, RenderError> {
    usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or(RenderError::new(
            "raster.buffer.addressability",
            "raster pixel count overflows",
        ))
}

/// Returns the checked byte count for one straight-sRGBA raster target.
///
/// # Errors
///
/// Returns `raster.buffer.addressability` when the target pixel count or four-byte
/// conversion overflows; it never allocates storage itself.
fn raster_byte_count(width: u32, height: u32) -> Result<usize, RenderError> {
    raster_pixel_count(width, height)?
        .checked_mul(4)
        .ok_or(RenderError::new(
            "raster.buffer.addressability",
            "raster byte count overflows",
        ))
}

#[cfg(test)]
std::thread_local! { static FAIL_PREVIEW_BUFFER_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Proves exact target byte addressability before classifying a reserve refusal as allocation failure.
/// # Errors
/// Returns raster.buffer.addressability for impossible layout, or raster.buffer.allocation only for reserve refusal.
fn reserve_raster_buffer<T>(count: usize) -> Result<Vec<T>, RenderError> {
    std::alloc::Layout::array::<T>(count).map_err(|_| {
        RenderError::new(
            "raster.buffer.addressability",
            "raster storage exceeds machine addressability",
        )
    })?;
    #[cfg(test)]
    if FAIL_PREVIEW_BUFFER_RESERVATION.with(|flag| flag.replace(false)) {
        return Err(RenderError::new(
            "raster.buffer.allocation",
            "raster buffer allocation failed",
        ));
    }
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(|_| {
        RenderError::new(
            "raster.buffer.allocation",
            "raster buffer allocation failed",
        )
    })?;
    Ok(values)
}

/// Allocates one complete premultiplied linear pixel buffer through fallible reservation.
///
/// # Errors
///
/// Returns `raster.buffer.addressability` for a non-representable target and `raster.buffer.allocation` for reported allocator failure before publishing any partial raster storage.
fn allocate_linear_pixels(
    width: u32,
    height: u32,
    initial: PremultipliedLinearPixel,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    let count = raster_pixel_count(width, height)?;
    let mut pixels = reserve_raster_buffer(count)?;
    pixels.resize(count, initial);
    Ok(pixels)
}

/// Allocates one final straight-sRGBA byte buffer through fallible reservation.
///
/// # Errors
///
/// Returns `raster.buffer.addressability` for a non-representable target and `raster.buffer.allocation` for allocator failure before quantization begins.
fn allocate_raster_bytes(width: u32, height: u32) -> Result<Vec<u8>, RenderError> {
    let count = raster_byte_count(width, height)?;
    let mut pixels = reserve_raster_buffer(count)?;
    pixels.resize(count, 0);
    Ok(pixels)
}

/// Rasterizes one native-coordinate layer into private premultiplied linear storage.
///
/// # Errors
///
/// Returns cancellation, flattening, or request-wide edge-limit diagnostics.
fn rasterize_layer(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    work: &mut RasterWork<'_>,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    area_raster::rasterize_area_layer(
        layer,
        width,
        height,
        CanonicalRasterTransform::native(),
        None,
        work,
    )
}

/// Rasterizes one fitted-preview layer with final target clipping and shared work accounting.
///
/// # Errors
///
/// Returns cancellation, flattening, or request-wide edge-limit diagnostics.
fn rasterize_layer_with_transform(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: PreviewTransform,
    work: &mut RasterWork<'_>,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    if work.antialiasing == RasterAntialiasing::Off {
        let prepared = streaming_png::PreparedSampledLayer::new(
            layer,
            width,
            height,
            CanonicalRasterTransform::preview(transform),
            Some([
                transform.offset_x,
                transform.offset_y,
                transform.right,
                transform.bottom,
            ]),
            work,
        )?;
        let mut pixels = allocate_linear_pixels(
            width,
            height,
            background_pixel(RasterBackground::Transparent),
        )?;
        prepared.paint_region(
            &mut pixels,
            area_raster::PixelRegion::new(0, 0, width, height, width, height)?,
            work,
        )?;
        return Ok(pixels);
    }
    area_raster::rasterize_area_layer(
        layer,
        width,
        height,
        CanonicalRasterTransform::preview(transform),
        Some([
            transform.offset_x,
            transform.offset_y,
            transform.right,
            transform.bottom,
        ]),
        work,
    )
}

#[derive(Clone, Copy)]
struct OutputTransform {
    scale_x: f64,
    scale_y: f64,
    offset_x: f64,
    offset_y: f64,
}

/// Maps immutable canonical coordinates into one concrete raster target before adaptive flattening.
#[derive(Clone, Copy)]
struct CanonicalRasterTransform {
    scale_x: f64,
    scale_y: f64,
    offset_x: f64,
    offset_y: f64,
}

impl CanonicalRasterTransform {
    /// Returns the native canvas-to-pixel transform without reinterpreting legacy circle output.
    const fn native() -> Self {
        Self {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }

    /// Converts one preview fit transform into target-pixel coordinates.
    fn preview(value: PreviewTransform) -> Self {
        Self {
            scale_x: value.scale,
            scale_y: value.scale,
            offset_x: value.offset_x,
            offset_y: value.offset_y,
        }
    }

    /// Converts one explicit anisotropic output transform into target-pixel coordinates.
    const fn output(value: OutputTransform) -> Self {
        Self {
            scale_x: value.scale_x,
            scale_y: value.scale_y,
            offset_x: value.offset_x,
            offset_y: value.offset_y,
        }
    }

    /// Validates a resolved output frame before geometry traversal or target-buffer allocation.
    /// Finite positive independent scales and finite offsets preserve anisotropic pixel phase.
    /// No minimum document size or additional pixel ceiling is imposed.
    /// # Errors
    /// Returns the shared output-transform diagnostic for overflow, nonpositive scale or offset.
    fn validate(self) -> Result<(), RenderError> {
        if !self.scale_x.is_finite()
            || !self.scale_y.is_finite()
            || self.scale_x <= 0.0
            || self.scale_y <= 0.0
            || !self.offset_x.is_finite()
            || !self.offset_y.is_finite()
        {
            return Err(RenderError::new(
                "raster.output_transform",
                "output scales must be finite and positive with finite offsets",
            ));
        }
        Ok(())
    }

    /// Maps one finite canonical point into the final raster coordinate system.
    fn point(self, point: Point2) -> Point2 {
        Point2::new(
            self.offset_x + point.x * self.scale_x,
            self.offset_y + point.y * self.scale_y,
        )
    }
}

impl OutputTransform {
    /// Derives an anisotropic final-output scale without changing canonical geometry.
    fn for_scene(scene: &RenderScene, target: OutputRasterTarget) -> Self {
        Self {
            scale_x: f64::from(target.width) / scene.canvas.width,
            scale_y: f64::from(target.height) / scene.canvas.height,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

/// Rasterizes one explicit-output layer in concrete target coordinates under shared work policy.
///
/// # Errors
///
/// Returns cancellation, flattening, or request-wide edge-limit diagnostics.
fn rasterize_layer_for_output(
    layer: &RenderLayer,
    target: OutputRasterTarget,
    transform: OutputTransform,
    antialiasing: RasterAntialiasing,
    work: &mut RasterWork<'_>,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    if antialiasing == RasterAntialiasing::On {
        return area_raster::rasterize_area_layer(
            layer,
            target.width,
            target.height,
            CanonicalRasterTransform::output(transform),
            None,
            work,
        );
    }
    let mut pixels = allocate_linear_pixels(
        target.width,
        target.height,
        background_pixel(RasterBackground::Transparent),
    )?;
    if !layer.visible {
        return Ok(pixels);
    }
    for output in &layer.outputs {
        rasterize_output_geometry(
            &mut pixels,
            output.geometry(),
            target,
            transform,
            antialiasing,
            &layer.color,
            1.0,
            output.primitive_paints(),
            None,
            work,
        )?;
    }
    apply_plate_opacity(&mut pixels, layer.opacity, work)?;
    Ok(pixels)
}

/// Applies authored channel opacity once after local paint resolves, before cross-channel composition.
/// Premultiplied RGB and alpha scale together; paint alpha, straight color and geometry stay fixed.
/// # Errors
/// Returns cancellation before another bounded pixel interval is changed.
fn apply_plate_opacity(
    pixels: &mut [PremultipliedLinearPixel],
    opacity: f64,
    work: &RasterWork<'_>,
) -> Result<(), RenderError> {
    if opacity == 1.0 {
        return Ok(());
    }
    for (index, pixel) in pixels.iter_mut().enumerate() {
        if index & 1023 == 0 {
            work.check()?;
        }
        pixel.red *= opacity;
        pixel.green *= opacity;
        pixel.blue *= opacity;
        pixel.alpha *= opacity;
    }
    Ok(())
}

/// Conservatively rejects only primitives whose canonical bounds cannot touch a measurement crop.
///
/// Nonfinite derived bounds remain in the shared walker, which owns their existing diagnostics;
/// strict comparisons retain boundary-touching and off-window-origin crossing primitives.
fn bounds_outside_occupancy_window(
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    window: OccupancyWindow,
) -> bool {
    [min_x, min_y, max_x, max_y].into_iter().all(f64::is_finite)
        && (max_x < window.origin_x
            || max_y < window.origin_y
            || min_x > window.origin_x + window.width
            || min_y > window.origin_y + window.height)
}

/// Traverses one canonical output through the existing shape walkers into either color or union storage.
///
/// Per-primitive paint remains aligned by original primitive index for the normal RGBA consumer;
/// occupancy always supplies no paint table. An occupancy window may reject only primitives whose
/// canonical bounds lie wholly outside it, before the same shape walker flattens remaining paths.
/// The caller owns one shared edge/cancellation budget.
///
/// # Errors
/// Propagates cancellation, flattening, numeric, or request-wide edge-limit diagnostics.
#[allow(clippy::too_many_arguments)]
fn rasterize_output_geometry<P: RasterPixelSink>(
    pixels: &mut P,
    geometry: &GeometryOutput,
    target: OutputRasterTarget,
    transform: OutputTransform,
    antialiasing: RasterAntialiasing,
    color: &ColorValue,
    opacity: f64,
    primitive_paints: Option<&[ColorValue]>,
    window: Option<OccupancyWindow>,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    for part in geometry.parts() {
        match part {
            GeometryOutputPart::CircularMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    if window.is_some_and(|window| {
                        bounds_outside_occupancy_window(
                            mark.center.x - mark.radius,
                            mark.center.y - mark.radius,
                            mark.center.x + mark.radius,
                            mark.center.y + mark.radius,
                            window,
                        )
                    }) {
                        continue;
                    }
                    composite_ellipse(
                        pixels,
                        target.width,
                        target.height,
                        mapped_sampled_ellipse(
                            mark.center,
                            mark.radius,
                            CanonicalRasterTransform::output(transform),
                        )?,
                        primitive_paints
                            .and_then(|paints| paints.get(index))
                            .unwrap_or(color),
                        opacity,
                        antialiasing,
                        if P::IS_OCCUPANCY { Some(work) } else { None },
                    )?;
                }
            }
            GeometryOutputPart::CanonicalMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    let outside = window.is_some_and(|window| match mark {
                        CanonicalMark::DeferredPath(_) => true,

                        CanonicalMark::Circle { center, radius, .. } => {
                            bounds_outside_occupancy_window(
                                center.x - radius,
                                center.y - radius,
                                center.x + radius,
                                center.y + radius,
                                window,
                            )
                        }
                        CanonicalMark::ClosedPath(path) => bounds_outside_occupancy_window(
                            path.bounds.min.x,
                            path.bounds.min.y,
                            path.bounds.max.x,
                            path.bounds.max.y,
                            window,
                        ),
                    });
                    if outside {
                        continue;
                    }
                    composite_canonical_mark(
                        pixels,
                        target.width,
                        target.height,
                        mark,
                        primitive_paints
                            .and_then(|paints| paints.get(index))
                            .unwrap_or(color),
                        opacity,
                        CanonicalRasterTransform::output(transform),
                        work,
                    )?;
                }
            }
            GeometryOutputPart::CanonicalStrokes(strokes) => {
                for stroke in strokes {
                    if window.is_some_and(|window| {
                        stroke.outline.bounds.is_some_and(|bounds| {
                            bounds_outside_occupancy_window(
                                bounds.min.x,
                                bounds.min.y,
                                bounds.max.x,
                                bounds.max.y,
                                window,
                            )
                        })
                    }) {
                        continue;
                    }
                    composite_canonical_stroke(
                        pixels,
                        target.width,
                        target.height,
                        stroke,
                        color,
                        opacity,
                        CanonicalRasterTransform::output(transform),
                        work,
                    )?;
                }
            }
            GeometryOutputPart::CanonicalRegions(regions) => {
                for (index, region) in regions.regions().iter().enumerate() {
                    if window.is_some_and(|window| {
                        bounds_outside_occupancy_window(
                            region.bounds.min.x,
                            region.bounds.min.y,
                            region.bounds.max.x,
                            region.bounds.max.y,
                            window,
                        )
                    }) {
                        continue;
                    }
                    composite_canonical_region(
                        pixels,
                        target.width,
                        target.height,
                        region,
                        primitive_paints
                            .and_then(|paints| paints.get(index))
                            .unwrap_or(color),
                        opacity,
                        CanonicalRasterTransform::output(transform),
                        work,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Allocates the single streaming accumulator for one modeled rasterization.
///
/// CMYK uses the same storage while layers stream, but retains transmittance
/// in RGB and uncovered coverage in alpha until finalization. The other models
/// retain their final premultiplied meaning throughout.
///
/// # Errors
///
/// Returns `raster.allocation` before layer rasterization if the accumulator
/// cannot be represented or reserved.
fn begin_model_composition(
    model: HalftoneChannelModel,
    width: u32,
    height: u32,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    let initial = match model {
        HalftoneChannelModel::Cmyk => PremultipliedLinearPixel {
            red: 1.0,
            green: 1.0,
            blue: 1.0,
            alpha: 1.0,
        },
        HalftoneChannelModel::Rgb | HalftoneChannelModel::SourceColorAlpha => {
            background_pixel(RasterBackground::Transparent)
        }
    };
    allocate_linear_pixels(width, height, initial)
}

/// Allocates the single ordinary source-over accumulator for an unmodeled scene.
///
/// # Errors
///
/// Returns `raster.allocation` before layer rasterization if the accumulator
/// cannot be represented or reserved.
fn begin_source_over_composition(
    width: u32,
    height: u32,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    allocate_linear_pixels(
        width,
        height,
        background_pixel(RasterBackground::Transparent),
    )
}

/// Folds one just-rasterized layer into the modeled accumulator in authored order.
///
/// # Errors
///
/// Returns cancellation or an internal raster-shape diagnostic without
/// accepting a partially composited final surface.
fn compose_model_layer(
    model: HalftoneChannelModel,
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[PremultipliedLinearPixel],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    compose_model_plate(model, accumulator, layer, 1.0, is_cancelled)
}

/// Composes immutable local paint after the same pre-composition opacity multiplications.
/// Cached planes remain unchanged; multiplication order matches `apply_plate_opacity`.
/// # Errors
/// Returns cancellation or mismatched buffer dimensions without publishing partial pixels.
fn compose_model_plate(
    model: HalftoneChannelModel,
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[PremultipliedLinearPixel],
    opacity: f64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    compose_model_source(model, accumulator, layer, opacity, is_cancelled, |source| {
        *source
    })
}

/// Composes either full RGBA or exactly reconstructed coverage sources through one model authority.
/// Each source is decoded once before the unchanged channel-opacity multiplications.
/// # Errors
/// Returns cancellation or mismatched dimensions without accepting a partial raster.
fn compose_model_source<T: Sync>(
    model: HalftoneChannelModel,
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[T],
    opacity: f64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    decode: impl Fn(&T) -> PremultipliedLinearPixel + Sync,
) -> Result<(), RenderError> {
    if accumulator.len() != layer.len() {
        return Err(RenderError::new(
            "raster.composition",
            "layer dimensions do not match the composition accumulator",
        ));
    }
    accumulator
        .par_chunks_mut(RASTER_PIXEL_CHUNK)
        .zip(layer.par_chunks(RASTER_PIXEL_CHUNK))
        .try_for_each(|(destinations, sources)| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for (destination, source) in destinations.iter_mut().zip(sources) {
                let source = scaled_plate_pixel(decode(source), opacity);
                match model {
                    HalftoneChannelModel::Rgb => {
                        destination.red = (destination.red + source.red).clamp(0.0, 1.0);
                        destination.green = (destination.green + source.green).clamp(0.0, 1.0);
                        destination.blue = (destination.blue + source.blue).clamp(0.0, 1.0);
                        destination.alpha = (destination.alpha + source.alpha).clamp(0.0, 1.0);
                    }
                    HalftoneChannelModel::Cmyk if source.alpha > 0.0 => {
                        let straight = [
                            source.red / source.alpha,
                            source.green / source.alpha,
                            source.blue / source.alpha,
                        ];
                        destination.red *= 1.0 - source.alpha * (1.0 - straight[0]);
                        destination.green *= 1.0 - source.alpha * (1.0 - straight[1]);
                        destination.blue *= 1.0 - source.alpha * (1.0 - straight[2]);
                        destination.alpha *= 1.0 - source.alpha;
                    }
                    HalftoneChannelModel::Cmyk => {}
                    HalftoneChannelModel::SourceColorAlpha => source_over(destination, source),
                }
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)
}

/// Finalizes a modeled streaming accumulator into premultiplied linear output.
///
/// # Errors
///
/// Returns cancellation before each fixed pixel chunk and after completion.
/// RGB and SourceColorAlpha require no conversion but still poll the
/// canonical cancellation authority.
fn finish_model_composition(
    model: HalftoneChannelModel,
    accumulator: &mut [PremultipliedLinearPixel],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    if model != HalftoneChannelModel::Cmyk {
        return check_parallel_raster_cancellation(is_cancelled);
    }
    accumulator
        .par_chunks_mut(RASTER_PIXEL_CHUNK)
        .try_for_each(|chunk| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for pixel in chunk {
                finish_cmyk_pixel(pixel);
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)
}

/// Completes one CMYK transmittance pixel with the shared historical boundary equations.
fn finish_cmyk_pixel(pixel: &mut PremultipliedLinearPixel) {
    let alpha = (1.0 - pixel.alpha).clamp(0.0, 1.0);
    pixel.red = boundary_clamp(pixel.red - (1.0 - alpha));
    pixel.green = boundary_clamp(pixel.green - (1.0 - alpha));
    pixel.blue = boundary_clamp(pixel.blue - (1.0 - alpha));
    pixel.alpha = alpha;
}

/// Folds one just-rasterized layer into an ordinary source-over accumulator.
///
/// # Errors
///
/// Returns cancellation or an internal raster-shape diagnostic without
/// accepting a partially composited final surface.
fn compose_source_over_layer(
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[PremultipliedLinearPixel],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    compose_source_over_plate(accumulator, layer, 1.0, is_cancelled)
}

/// Scales a private source value exactly as the existing post-raster opacity pass.
fn scaled_plate_pixel(
    mut source: PremultipliedLinearPixel,
    opacity: f64,
) -> PremultipliedLinearPixel {
    if opacity != 1.0 {
        source.red *= opacity;
        source.green *= opacity;
        source.blue *= opacity;
        source.alpha *= opacity;
    }
    source
}

/// Folds read-only pre-opacity paint into ordinary source-over using the shared opacity order.
/// # Errors
/// Returns cancellation or a buffer dimension diagnostic without mutating retained planes.
fn compose_source_over_plate(
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[PremultipliedLinearPixel],
    opacity: f64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    compose_source_over_source(accumulator, layer, opacity, is_cancelled, |source| *source)
}

/// Composes full or reconstructed immutable paint through the existing source-over equations.
/// # Errors
/// Returns cancellation or mismatched dimensions before accepting final pixels.
fn compose_source_over_source<T: Sync>(
    accumulator: &mut [PremultipliedLinearPixel],
    layer: &[T],
    opacity: f64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    decode: impl Fn(&T) -> PremultipliedLinearPixel + Sync,
) -> Result<(), RenderError> {
    if accumulator.len() != layer.len() {
        return Err(RenderError::new(
            "raster.composition",
            "layer dimensions do not match the composition accumulator",
        ));
    }
    accumulator
        .par_chunks_mut(RASTER_PIXEL_CHUNK)
        .zip(layer.par_chunks(RASTER_PIXEL_CHUNK))
        .try_for_each(|(destinations, sources)| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for (destination, source) in destinations.iter_mut().zip(sources) {
                source_over(destination, scaled_plate_pixel(decode(source), opacity));
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)
}

/// Composes supplied test layers through the same streaming model accumulator.
///
/// # Errors
///
/// Returns the same cancellation and composition diagnostics as production
/// streaming rasterization without retaining a second composed buffer.
#[cfg(test)]
fn compose_model(
    model: HalftoneChannelModel,
    layers: &[Vec<PremultipliedLinearPixel>],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    let count = layers.first().map_or(0, Vec::len);
    let width = u32::try_from(count).map_err(|_| {
        RenderError::new(
            "raster.allocation",
            "test composition width is not representable",
        )
    })?;
    let mut accumulator = begin_model_composition(model, width, 1)?;
    for layer in layers {
        compose_model_layer(model, &mut accumulator, layer, is_cancelled)?;
    }
    finish_model_composition(model, &mut accumulator, is_cancelled)?;
    Ok(accumulator)
}

fn boundary_clamp(value: f64) -> f64 {
    const EPSILON: f64 = 1e-12;
    if (-EPSILON..0.0).contains(&value) {
        0.0
    } else if (1.0..=1.0 + EPSILON).contains(&value) {
        1.0
    } else {
        value
    }
}

fn source_over(destination: &mut PremultipliedLinearPixel, source: PremultipliedLinearPixel) {
    let remaining = 1.0 - source.alpha;
    destination.red = source.red + destination.red * remaining;
    destination.green = source.green + destination.green * remaining;
    destination.blue = source.blue + destination.blue * remaining;
    destination.alpha = source.alpha + destination.alpha * remaining;
}

/// Applies one final background independently to each premultiplied pixel.
///
/// # Errors
///
/// Returns canonical cancellation before each fixed pixel chunk and at completion.
fn apply_background(
    pixels: &mut [PremultipliedLinearPixel],
    background: RasterBackground,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    if matches!(background, RasterBackground::Transparent) {
        return check_parallel_raster_cancellation(is_cancelled);
    }
    let background = background_pixel(background);
    pixels
        .par_chunks_mut(RASTER_PIXEL_CHUNK)
        .try_for_each(|chunk| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for pixel in chunk {
                let remaining = 1.0 - pixel.alpha;
                pixel.red += background.red * remaining;
                pixel.green += background.green * remaining;
                pixel.blue += background.blue * remaining;
                pixel.alpha = 1.0;
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)
}

/// Quantizes a complete premultiplied linear buffer into straight row-major sRGBA bytes.
///
/// # Errors
///
/// Returns allocation, cancellation, or final surface validation failures without publication.
fn pixels_from_linear(
    width: u32,
    height: u32,
    linear_pixels: Vec<PremultipliedLinearPixel>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RasterSurface, RenderError> {
    let expected_linear_count = raster_pixel_count(width, height)?;
    if linear_pixels.len() != expected_linear_count {
        return Err(RenderError::new(
            "raster.composition",
            "linear pixel count does not match raster dimensions",
        ));
    }
    let mut pixels = allocate_raster_bytes(width, height)?;
    pixels
        .par_chunks_mut(RASTER_PIXEL_CHUNK * 4)
        .zip(linear_pixels.par_chunks(RASTER_PIXEL_CHUNK))
        .try_for_each(|(outputs, chunk)| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for (output, pixel) in outputs.chunks_exact_mut(4).zip(chunk) {
                output.copy_from_slice(&quantized_plate_pixel(*pixel));
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)?;
    RasterSurface::new(width, height, pixels)
}

/// Converts one premultiplied pixel with the unchanged straight-alpha and sRGB equations.
/// Exact zero alpha and equal components share only provably identical quantization results.
fn quantized_plate_pixel(pixel: PremultipliedLinearPixel) -> [u8; 4] {
    let alpha = pixel.alpha.clamp(0.0, 1.0);
    if alpha == 0.0 {
        return [0; 4];
    }
    let red = pixel.red / alpha;
    let green = pixel.green / alpha;
    let blue = pixel.blue / alpha;
    let r = quantize_srgb(red);
    let g = if green == red {
        r
    } else {
        quantize_srgb(green)
    };
    let b = if blue == red {
        r
    } else if blue == green {
        g
    } else {
        quantize_srgb(blue)
    };
    [r, g, b, quantize_linear(alpha)]
}

/// Fuses only the final preview pixel passes, preserving their original f64 arithmetic order.
/// CMYK completion precedes backing, then straight-alpha quantization, independently per pixel.
/// The ordinary three-pass consumer remains available for exact parity characterization.
/// # Errors
/// Returns allocation, dimension, cancellation or final surface validation diagnostics.
fn finish_preview_pixels(
    width: u32,
    height: u32,
    model: Option<HalftoneChannelModel>,
    background: RasterBackground,
    linear_pixels: Vec<PremultipliedLinearPixel>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RasterSurface, RenderError> {
    if linear_pixels.len() != raster_pixel_count(width, height)? {
        return Err(RenderError::new(
            "raster.composition",
            "linear pixel count does not match raster dimensions",
        ));
    }
    let mut pixels = allocate_raster_bytes(width, height)?;
    let backing = background_pixel(background);
    pixels
        .par_chunks_mut(RASTER_PIXEL_CHUNK * 4)
        .zip(linear_pixels.par_chunks(RASTER_PIXEL_CHUNK))
        .try_for_each(|(outputs, chunk)| {
            check_parallel_raster_cancellation(is_cancelled)?;
            for (output, original) in outputs.chunks_exact_mut(4).zip(chunk) {
                let mut pixel = *original;
                if model == Some(HalftoneChannelModel::Cmyk) {
                    finish_cmyk_pixel(&mut pixel);
                }
                if background != RasterBackground::Transparent {
                    let remaining = 1.0 - pixel.alpha;
                    pixel.red += backing.red * remaining;
                    pixel.green += backing.green * remaining;
                    pixel.blue += backing.blue * remaining;
                    pixel.alpha = 1.0;
                }
                output.copy_from_slice(&quantized_plate_pixel(pixel));
            }
            Ok(())
        })?;
    check_parallel_raster_cancellation(is_cancelled)?;
    RasterSurface::new(width, height, pixels)
}

/// Polls cancellation from an indexed raster worker using the canonical diagnostic.
///
/// # Errors
///
/// Returns `evaluation.cancelled` when the caller has superseded this raster request.
fn check_parallel_raster_cancellation(
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(), RenderError> {
    (!is_cancelled()).then_some(()).ok_or(RenderError::new(
        "evaluation.cancelled",
        "rasterization was cancelled",
    ))
}

/// Checks native document units before converting them to integral raster dimensions.
///
/// # Errors
/// Returns `raster.canvas` when a dimension is non-integral, non-positive, or unrepresentable.
fn integral_dimension(value: f64) -> Result<u32, RenderError> {
    if !value.is_finite() || value <= 0.0 || value.fract() != 0.0 || value > f64::from(u32::MAX) {
        return Err(RenderError::new(
            "raster.canvas",
            "canvas dimensions must be positive finite integral document units",
        ));
    }
    Ok(value as u32)
}

/// Composites one retained native circle while polling the request cancellation authority.
///
/// # Errors
///
/// Returns cancellation before further local pixel mutation.
#[allow(dead_code)] // Retained legacy 8x8 circle AA for bounded reference checks.
fn composite_circle(
    pixels: &mut [PremultipliedLinearPixel],
    width: u32,
    height: u32,
    mark: &CanonicalCircleMark,
    color: &ColorValue,
    opacity: f64,
    work: &RasterWork<'_>,
) -> Result<(), RenderError> {
    let min_x = (mark.center.x - mark.radius - 1.0).floor().max(0.0) as u32;
    let min_y = (mark.center.y - mark.radius - 1.0).floor().max(0.0) as u32;
    let max_x = (mark.center.x + mark.radius + 1.0)
        .ceil()
        .min(f64::from(width)) as u32;
    let max_y = (mark.center.y + mark.radius + 1.0)
        .ceil()
        .min(f64::from(height)) as u32;
    for y in min_y..max_y {
        work.check()?;
        for x in min_x..max_x {
            let coverage = circle_coverage(mark, x, y, work)?;
            if coverage == 0.0 {
                continue;
            }
            let source_alpha = (color.alpha * opacity * coverage).clamp(0.0, 1.0);
            let destination = &mut pixels[y as usize * width as usize + x as usize];
            let remaining = 1.0 - source_alpha;
            destination.red = color.red * source_alpha + destination.red * remaining;
            destination.green = color.green * source_alpha + destination.green * remaining;
            destination.blue = color.blue * source_alpha + destination.blue * remaining;
            destination.alpha = source_alpha + destination.alpha * remaining;
        }
    }
    Ok(())
}

/// Retains one actually evaluated sampled scalar only when its arithmetic stays finite.
/// # Errors
/// Returns a stable sampled-numeric diagnostic instead of accepting an ambiguous comparison/cast.
fn sampled_finite(value: f64) -> Result<f64, RenderError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(RenderError::new(
            "raster.sample.numeric",
            "sampled raster arithmetic is not finite",
        ))
    }
}

/// Validates an actually mapped sampled point without clipping or changing canonical coordinates.
/// # Errors
/// Returns the sampled-numeric diagnostic for either nonfinite mapped component.
fn sampled_point(point: Point2) -> Result<Point2, RenderError> {
    sampled_finite(point.x)?;
    sampled_finite(point.y)?;
    Ok(point)
}

/// Computes original sampled pixel bounds after validating support and margin arithmetic.
/// Finite off-canvas coordinates retain their existing floor/clamp/cast behavior.
/// # Errors
/// Returns the sampled-numeric diagnostic before NaN or infinity can be masked by a clamp/cast.
fn sampled_raster_bounds(
    min: Point2,
    max: Point2,
    margin: f64,
    width: u32,
    height: u32,
) -> Result<[u32; 4], RenderError> {
    sampled_point(min)?;
    sampled_point(max)?;
    Ok([
        sampled_finite(min.x - margin)?.floor().max(0.0) as u32,
        sampled_finite(min.y - margin)?.floor().max(0.0) as u32,
        sampled_finite(max.x + margin)?.ceil().min(f64::from(width)) as u32,
        sampled_finite(max.y + margin)?
            .ceil()
            .min(f64::from(height)) as u32,
    ])
}

/// Validates mapped ellipse support before the existing sampled bounds or normalized point test.
/// Callers omit zero-radius ellipses first; tiny positive radii retain their original arithmetic.
/// # Errors
/// Returns the sampled-numeric diagnostic for nonfinite center, radii or computed support.
fn sampled_ellipse_bounds(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    width: u32,
    height: u32,
) -> Result<[u32; 4], RenderError> {
    for value in [cx, cy, rx, ry] {
        sampled_finite(value)?;
    }
    sampled_raster_bounds(
        Point2::new(cx - rx, cy - ry),
        Point2::new(cx + rx, cy + ry),
        1.0,
        width,
        height,
    )
}

/// Evaluates the original crossing offset only for an edge that actually crosses the sample row.
/// Original subtraction, multiplication and division associations remain unchanged.
/// # Errors
/// Returns the sampled-numeric diagnostic before an invalid crossing enters a comparison or sort.
fn sampled_crossing_offset(start: Point2, end: Point2, y: f64) -> Result<f64, RenderError> {
    let dx = sampled_finite(end.x - start.x)?;
    let py = sampled_finite(y - start.y)?;
    let dy = sampled_finite(end.y - start.y)?;
    sampled_finite(sampled_finite(dx * py)? / dy)
}

/// Certifies the mapped-edge winding sign only for an edge crossing the sample row.
/// Original coordinates reach the mature fallback; no Boolean/edge allowance is consumed.
/// # Errors
/// Returns cancellation or uncertainty when no exact safe predicate frame exists.
fn sampled_winding_cross(
    start: Point2,
    end: Point2,
    point: Point2,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    Ok(f64::from(sampled_predicates::orientation(
        start, end, point, work,
    )?))
}

/// Computes the sampled control-polygon extent with the original hypot and maximum associations.
/// This stays separate from the AA-on area's existing geometry helpers.
/// # Errors
/// Returns the sampled-numeric diagnostic for nonfinite coordinate differences or distances.
fn sampled_control_polygon_extent(points: [Point2; 4]) -> Result<f64, RenderError> {
    let mut extent = 0.0_f64;
    for (index, first) in points.iter().enumerate() {
        for second in &points[index + 1..] {
            let dx = sampled_finite(first.x - second.x)?;
            let dy = sampled_finite(first.y - second.y)?;
            extent = extent.max(sampled_finite(dx.hypot(dy))?);
        }
    }
    Ok(extent)
}

/// Evaluates the original sampled chord-distance arithmetic without hiding overflowing divisors.
/// The caller retains the control-polygon tolerance fast path before computing this expression.
/// # Errors
/// Returns the sampled-numeric diagnostic for nonfinite lengths, numerator intermediates or distance.
fn sampled_point_line_distance(
    point: Point2,
    start: Point2,
    end: Point2,
) -> Result<f64, RenderError> {
    let dx = sampled_finite(end.x - start.x)?;
    let dy = sampled_finite(end.y - start.y)?;
    let length = sampled_finite(
        sampled_finite(sampled_finite(dx * dx)? + sampled_finite(dy * dy)?)?.sqrt(),
    )?;
    if length == 0.0 {
        let px = sampled_finite(point.x - start.x)?;
        let py = sampled_finite(point.y - start.y)?;
        return sampled_finite(
            sampled_finite(sampled_finite(px.powi(2))? + sampled_finite(py.powi(2))?)?.sqrt(),
        );
    }
    let first = sampled_finite(sampled_finite(dy * point.x)? - sampled_finite(dx * point.y)?)?;
    let second = sampled_finite(first + sampled_finite(end.x * start.y)?)?;
    let numerator = sampled_finite(second - sampled_finite(end.y * start.x)?)?;
    sampled_finite(numerator.abs() / length)
}

/// Evaluates the original sampled midpoint, checking its sum before division can hide overflow.
/// # Errors
/// Returns the sampled-numeric diagnostic for either nonfinite sum or output component.
fn sampled_midpoint(a: Point2, b: Point2) -> Result<Point2, RenderError> {
    sampled_point(Point2::new(
        sampled_finite(a.x + b.x)? / 2.0,
        sampled_finite(a.y + b.y)? / 2.0,
    ))
}

/// Rasterizes one generalized canonical mark with the active consumer's coverage policy.
///
/// Closed paths are deterministically flattened to at most one sixty-fourth of
/// an output pixel before sampling with the mark's canonical fill rule. AA-off raster,
/// occupancy and multiplicity share center sampling; retained reference AA uses fixed 8x8 samples.
/// Clipping remains the pixel bounds supplied by the final renderer consumer.
///
/// # Errors
///
/// Returns cancellation, numeric flattening, or request-wide edge-limit diagnostics.
#[allow(clippy::too_many_arguments)]
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn composite_canonical_mark<P: RasterPixelSink>(
    pixels: &mut P,
    width: u32,
    height: u32,
    mark: &CanonicalMark,
    color: &ColorValue,
    opacity: f64,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    match mark {
        CanonicalMark::DeferredPath(_) => Ok(()),
        CanonicalMark::Circle { center, radius, .. } => {
            composite_ellipse(
                pixels,
                width,
                height,
                mapped_sampled_ellipse(*center, *radius, transform)?,
                color,
                opacity,
                work.antialiasing,
                Some(work),
            )?;
            Ok(())
        }
        CanonicalMark::ClosedPath(mark) => {
            let edges = flattened_path_edges(&mark.path, transform, work)?;
            if edges.is_empty() {
                return Ok(());
            }
            let bounds_min = transform.point(mark.bounds.min);
            let bounds_max = transform.point(mark.bounds.max);
            let tolerance = 1.0 / 64.0;
            let [min_x, min_y, max_x, max_y] =
                sampled_raster_bounds(bounds_min, bounds_max, tolerance, width, height)?;
            for y in min_y..max_y {
                work.check()?;
                for x in min_x..max_x {
                    let coverage = match mark.fill_rule {
                        CanonicalFillRule::EvenOdd => {
                            polygon_coverage_even_odd(&edges, x, y, work)?
                        }
                        CanonicalFillRule::NonZero => polygon_coverage_nonzero(&edges, x, y, work)?,
                    };
                    if coverage == 0.0 {
                        continue;
                    }
                    pixels.paint_shape(
                        y as usize * width as usize + x as usize,
                        coverage,
                        color,
                        opacity,
                    );
                }
            }
            Ok(())
        }
    }
}

/// Rasterizes one geometry-owned region with fixed nonzero fill and final pixel clipping only.
///
/// # Errors
///
/// Returns cancellation, flattening, or request-wide edge-limit diagnostics without changing the
/// already-closed region ring or constructing renderer topology.
#[allow(clippy::too_many_arguments)]
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn composite_canonical_region<P: RasterPixelSink>(
    pixels: &mut P,
    width: u32,
    height: u32,
    region: &toniator_geometry::CanonicalRegion,
    color: &ColorValue,
    opacity: f64,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    let edges = flattened_path_edges(&region.ring, transform, work)?;
    if edges.is_empty() {
        return Ok(());
    }
    let min = transform.point(region.bounds.min);
    let max = transform.point(region.bounds.max);
    let [min_x, min_y, max_x, max_y] = sampled_raster_bounds(min, max, 1.0, width, height)?;
    for y in min_y..max_y {
        work.check()?;
        for x in min_x..max_x {
            let coverage = polygon_coverage_nonzero(&edges, x, y, work)?;
            if coverage == 0.0 {
                continue;
            }
            pixels.paint_shape(
                y as usize * width as usize + x as usize,
                coverage,
                color,
                opacity,
            );
        }
    }
    Ok(())
}

/// Composites one canonical stroke once per pixel from its nonzero filled outline.
///
/// # Errors
///
/// Returns cancellation or finite raster bounds errors without changing the
/// canonical centerline or splitting it at the canvas boundary.
#[allow(clippy::too_many_arguments)]
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn composite_canonical_stroke<P: RasterPixelSink>(
    pixels: &mut P,
    width: u32,
    height: u32,
    stroke: &CanonicalStroke,
    color: &ColorValue,
    opacity: f64,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    let Some(bounds) = stroke.outline.bounds else {
        return Ok(());
    };
    let min = transform.point(bounds.min);
    let max = transform.point(bounds.max);
    let [min_x, min_y, max_x, max_y] = sampled_raster_bounds(min, max, 1.0, width, height)?;
    let edges = flattened_outline_edges(&stroke.outline, transform, work)?;
    if edges.is_empty() {
        return Ok(());
    }
    let row_starts = outline_row_edge_starts(&edges, min_y, max_y, work)?;
    if row_starts.is_empty() {
        return Ok(());
    }
    let mut covered = Vec::new();
    let mut crossings = Vec::new();
    let mut uncertain = Vec::new();
    crossings
        .try_reserve_exact(edges.len().min(256))
        .map_err(|_| {
            RenderError::new(
                "raster.allocation",
                "stroke scanline crossing allocation failed",
            )
        })?;
    let mut row_edges = Vec::new();
    row_edges
        .try_reserve_exact(row_starts.len())
        .map_err(|_| RenderError::new("raster.allocation", "stroke row-edge allocation failed"))?;
    let mut row_edge_end_rows = Vec::new();
    row_edge_end_rows
        .try_reserve_exact(row_starts.len())
        .map_err(|_| RenderError::new("raster.allocation", "stroke row-end allocation failed"))?;
    let samples = if matches!(work.antialiasing, RasterAntialiasing::On) {
        SUBPIXEL_GRID
    } else {
        1
    };
    let mut next_row_start = 0_usize;
    for y in min_y..max_y {
        work.check()?;
        advance_outline_edges_for_pixel_row(
            &row_starts,
            &mut next_row_start,
            y,
            &mut row_edges,
            &mut row_edge_end_rows,
        );
        if row_edges.is_empty() {
            continue;
        }
        let _scanline_work = accumulate_nonzero_scanline_coverage(
            &row_edges,
            y,
            min_x,
            max_x,
            samples,
            &mut covered,
            &mut crossings,
            &mut uncertain,
            work,
        )?;
        for (x, covered) in covered.iter().copied() {
            let coverage = f64::from(covered) / f64::from(samples * samples);
            if coverage > 0.0 {
                pixels.paint_shape(
                    y as usize * width as usize + x as usize,
                    coverage,
                    color,
                    opacity,
                );
            }
        }
    }
    Ok(())
}

/// One flattened outline edge scheduled for the bounded pixel-row interval it can sample.
///
/// The interval is half-open and derives only from finite flattened geometry. It is request-local
/// traversal state, never canonical geometry, clipping authority, or cache identity.
#[derive(Clone, Copy, Debug)]
struct OutlineRowEdgeStart {
    start_row: u32,
    end_row: u32,
    ordinal: usize,
    edge: (Point2, Point2),
}

/// Carries test-only traversal counts while resolving active nonzero scanline spans.
///
/// In test builds the counter describes raster traversal; production builds retain no counter
/// field or increment cost. It never changes canonical outline coverage or forms part of scene,
/// raster, or cache identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScanlineCoverageWork {
    #[cfg(test)]
    visited_subpixel_samples: usize,
    #[cfg(test)]
    visited_active_edges: usize,
    #[cfg(test)]
    uncertain_samples: usize,
}

/// Bins each flattened outline edge at the first pixel row that can contain one of its samples.
///
/// The returned half-open row interval exactly satisfies the existing sample predicate
/// `edge_min_y < row + 1 && edge_max_y > row`. This turns per-row traversal into edge-row overlap
/// work while preserving deterministic activation order (source order for equal start rows) and
/// strict half-open crossing behavior.
///
/// # Errors
///
/// Returns cancellation or `raster.allocation` without mutating canonical geometry or a raster.
fn outline_row_edge_starts(
    edges: &[(Point2, Point2)],
    min_row: u32,
    max_row: u32,
    work: &RasterWork<'_>,
) -> Result<Vec<OutlineRowEdgeStart>, RenderError> {
    let mut starts = Vec::new();
    starts
        .try_reserve_exact(edges.len())
        .map_err(|_| RenderError::new("raster.allocation", "stroke row-edge allocation failed"))?;
    for (index, edge) in edges.iter().copied().enumerate() {
        if index % 128 == 0 {
            work.check()?;
        }
        let edge_min_y = edge.0.y.min(edge.1.y);
        let edge_max_y = edge.0.y.max(edge.1.y);
        let start_row = edge_min_y
            .floor()
            .max(f64::from(min_row))
            .min(f64::from(max_row)) as u32;
        let end_row = edge_max_y
            .ceil()
            .max(f64::from(min_row))
            .min(f64::from(max_row)) as u32;
        if start_row < end_row {
            starts.push(OutlineRowEdgeStart {
                start_row,
                end_row,
                ordinal: index,
                edge,
            });
        }
    }
    starts.sort_unstable_by_key(|entry| (entry.start_row, entry.ordinal));
    Ok(starts)
}

/// Advances one reusable row-active edge set without scanning inactive flattened edges.
///
/// `row_starts` stays sorted by row and both mutable vectors retain one entry per currently active
/// edge in identical order. The caller reserves their maximum possible capacity before calling, so
/// this hot path performs no allocation and does not alter nonzero-winding authority.
fn advance_outline_edges_for_pixel_row(
    row_starts: &[OutlineRowEdgeStart],
    next_row_start: &mut usize,
    row: u32,
    row_edges: &mut Vec<(Point2, Point2)>,
    row_edge_end_rows: &mut Vec<u32>,
) {
    while *next_row_start < row_starts.len() && row_starts[*next_row_start].start_row <= row {
        let entry = row_starts[*next_row_start];
        row_edges.push(entry.edge);
        row_edge_end_rows.push(entry.end_row);
        *next_row_start += 1;
    }
    let mut retained = 0_usize;
    for index in 0..row_edges.len() {
        if row_edge_end_rows[index] > row {
            if retained != index {
                row_edges[retained] = row_edges[index];
                row_edge_end_rows[retained] = row_edge_end_rows[index];
            }
            retained += 1;
        }
    }
    row_edges.truncate(retained);
    row_edge_end_rows.truncate(retained);
}

/// Accumulates exact nonzero 8x8 sample coverage for one pixel row from sorted crossings.
///
/// This preserves strict half-open winding tests at every sample center while visiting only the
/// certified spans between nonzero crossings. Closed uncertain sample ranges are merged, skipped
/// by nominal spans and classified once through robust nonzero membership; scratch is O(edges).
/// Target/sample/edge bounds and cancellation govern query work without consuming AA Boolean fees.
/// Caller-owned coverage and uncertainty buffers retain capacity across rows. Coverage contains
/// only pixels that receive samples; no geometry, clipping, or antialiasing
/// authority changes.
///
/// # Errors
///
/// Returns cancellation or fallible sparse-buffer allocation errors without publishing a partial
/// surface.
#[allow(clippy::too_many_arguments)]
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn accumulate_nonzero_scanline_coverage(
    edges: &[(Point2, Point2)],
    row: u32,
    min_x: u32,
    max_x: u32,
    samples: u32,
    covered: &mut Vec<(u32, u16)>,
    crossings: &mut Vec<(f64, i32)>,
    uncertain: &mut Vec<(u64, u64)>,
    work: &RasterWork<'_>,
) -> Result<ScanlineCoverageWork, RenderError> {
    if samples == 0 || samples > SUBPIXEL_GRID {
        return Err(sampled_predicates::uncertainty());
    }
    covered.clear();
    let mut coverage_work = ScanlineCoverageWork::default();
    for sub_y in 0..samples {
        work.check()?;
        crossings.clear();
        uncertain.clear();
        let sample_y = f64::from(row) + (f64::from(sub_y) + 0.5) / f64::from(samples);
        if work
            .preview_clip
            .is_some_and(|clip| sample_y < clip.offset_y || sample_y >= clip.bottom)
        {
            continue;
        }
        #[cfg(test)]
        {
            coverage_work.visited_active_edges = coverage_work
                .visited_active_edges
                .saturating_add(edges.len());
        }
        for (start, end) in edges {
            work.check()?;
            let contribution = if start.y <= sample_y && end.y > sample_y {
                1
            } else if start.y > sample_y && end.y <= sample_y {
                -1
            } else {
                continue;
            };
            let intersection_x =
                sampled_finite(start.x + sampled_crossing_offset(*start, *end, sample_y)?)?;
            let bound = sampled_predicates::crossing(*start, *end, sample_y)?;
            if intersection_x < bound.low || intersection_x > bound.high {
                return Err(sampled_predicates::uncertainty());
            }
            if let Some(range) = uncertain_sample_range(bound, min_x, max_x, samples) {
                if uncertain.len() == uncertain.capacity() {
                    uncertain.try_reserve(1).map_err(|_| {
                        RenderError::new(
                            "raster.allocation",
                            "stroke uncertainty range allocation failed",
                        )
                    })?;
                }
                uncertain.push(range);
            }
            if crossings.len() == crossings.capacity() {
                crossings
                    .try_reserve(edges.len().saturating_sub(crossings.len()).clamp(1, 256))
                    .map_err(|_| {
                        RenderError::new(
                            "raster.allocation",
                            "stroke scanline crossing allocation failed",
                        )
                    })?;
            }
            crossings.push((intersection_x, contribution));
        }
        if crossings.is_empty() {
            continue;
        }
        work.check()?;
        uncertain.sort_unstable();
        work.check()?;
        let mut retained = 0;
        for read in 0..uncertain.len() {
            work.check()?;
            let range = uncertain[read];
            if retained > 0 && range.0 <= uncertain[retained - 1].1 {
                uncertain[retained - 1].1 = uncertain[retained - 1].1.max(range.1);
            } else {
                uncertain[retained] = range;
                retained += 1;
            }
        }
        uncertain.truncate(retained);
        crossings.sort_unstable_by(|first, second| first.0.total_cmp(&second.0));
        work.check()?;
        let mut winding = crossings
            .iter()
            .map(|(_, contribution)| *contribution)
            .sum::<i32>();
        let mut span_start = (winding != 0).then_some(f64::from(min_x));
        let mut crossing_index = 0;
        while crossing_index < crossings.len() {
            work.check()?;
            let crossing_x = crossings[crossing_index].0;
            let prior_winding = winding;
            while crossing_index < crossings.len() && crossings[crossing_index].0 == crossing_x {
                winding -= crossings[crossing_index].1;
                crossing_index += 1;
            }
            match (prior_winding == 0, winding == 0) {
                (true, false) => span_start = Some(crossing_x),
                (false, true) => {
                    accumulate_nonzero_span_coverage(
                        span_start.unwrap_or(f64::from(min_x)),
                        crossing_x,
                        min_x,
                        max_x,
                        samples,
                        covered,
                        &mut coverage_work,
                        uncertain,
                        work,
                    )?;
                    span_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = span_start {
            accumulate_nonzero_span_coverage(
                start,
                f64::from(max_x),
                min_x,
                max_x,
                samples,
                covered,
                &mut coverage_work,
                uncertain,
                work,
            )?;
        }
        // Merged ranges own these samples exclusively; nominal spans never added them.
        for &(start, end) in uncertain.iter() {
            for index in start..end {
                work.check()?;
                let x = scanline_sample_x(index, samples);
                if !work.contains_sample(x, sample_y) {
                    continue;
                }
                #[cfg(test)]
                {
                    coverage_work.uncertain_samples += 1;
                }
                if point_in_nonzero_outline(edges, Point2::new(x, sample_y), work)? {
                    record_sparse_coverage(covered, (index / u64::from(samples)) as u32)?;
                }
            }
        }
    }
    Ok(coverage_work)
}

/// Reconstructs the exact existing dyadic sample coordinate from its global horizontal index.
/// # Panics
/// The private callers supply the fixed nonzero1/8 sample grid, so division/remainder are defined.
fn scanline_sample_x(index: u64, samples: u32) -> f64 {
    (index / u64::from(samples)) as f64
        + ((index % u64::from(samples)) as f64 + 0.5) / f64::from(samples)
}

/// Projects a CLOSED crossing enclosure to exactly the affected global sample-index interval.
/// Binary searches compare original dyadic sample coordinates, avoiding rounded index projections.
fn uncertain_sample_range(
    bound: sampled_predicates::Interval,
    min_x: u32,
    max_x: u32,
    samples: u32,
) -> Option<(u64, u64)> {
    let first = u64::from(min_x) * u64::from(samples);
    let last = u64::from(max_x) * u64::from(samples);
    let lower_bound = |value: f64, strict: bool| {
        let mut low = first;
        let mut high = last;
        while low < high {
            let mid = low + (high - low) / 2;
            let x = scanline_sample_x(mid, samples);
            if x < value || (strict && x == value) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    };
    let start = lower_bound(bound.low, false);
    let end = lower_bound(bound.high, true);
    (start < end).then_some((start, end))
}

/// Adds the exact subpixel samples in one active nonzero span to sparse row coverage.
///
/// The span remains half-open (`start <= sample < end`) so its ownership matches the historical
/// crossing rule. Iteration respects final raster row bounds and the optional preview canvas
/// rectangle at every sample; merged uncertain samples belong exclusively to the robust fallback.
/// Canonical outline geometry is not clipped or rewritten.
///
/// # Errors
///
/// Returns cancellation during bounded active-span traversal or `raster.allocation` when a newly
/// active pixel cannot be appended to the reusable sparse coverage collection.
#[allow(clippy::too_many_arguments)]
fn accumulate_nonzero_span_coverage(
    start: f64,
    end: f64,
    min_x: u32,
    max_x: u32,
    samples: u32,
    covered: &mut Vec<(u32, u16)>,
    coverage_work: &mut ScanlineCoverageWork,
    uncertain: &[(u64, u64)],
    work: &RasterWork<'_>,
) -> Result<(), RenderError> {
    #[cfg(not(test))]
    let _ = coverage_work;
    let clipped_start = start.max(f64::from(min_x)).max(
        work.preview_clip
            .map_or(f64::NEG_INFINITY, |clip| clip.offset_x),
    );
    let clipped_end = end
        .min(f64::from(max_x))
        .min(work.preview_clip.map_or(f64::INFINITY, |clip| clip.right));
    if clipped_end <= clipped_start {
        return Ok(());
    }
    let first_pixel = clipped_start.floor().max(f64::from(min_x)) as u32;
    let end_pixel = clipped_end.ceil().min(f64::from(max_x)) as u32;
    for (offset, x) in (first_pixel..end_pixel).enumerate() {
        if offset % 64 == 0 {
            work.check()?;
        }
        for sub_x in 0..samples {
            #[cfg(test)]
            {
                coverage_work.visited_subpixel_samples =
                    coverage_work.visited_subpixel_samples.saturating_add(1);
            }
            let sample_x = f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(samples);
            let index = u64::from(x) * u64::from(samples) + u64::from(sub_x);
            let range = uncertain.partition_point(|range| range.1 <= index);
            let is_uncertain = uncertain.get(range).is_some_and(|range| range.0 <= index);
            if !is_uncertain && sample_x >= clipped_start && sample_x < clipped_end {
                record_sparse_coverage(covered, x)?;
            }
        }
    }
    Ok(())
}

/// Increments one active output pixel in a sparse, X-sorted row-coverage collection.
///
/// The collection stores only sampled pixels and preserves stable X order for deterministic
/// source-over compositing. Per-pixel coverage is bounded by the fixed antialiasing grid.
///
/// # Errors
///
/// Returns `raster.allocation` if adding a newly covered pixel cannot grow the reusable vector.
fn record_sparse_coverage(covered: &mut Vec<(u32, u16)>, x: u32) -> Result<(), RenderError> {
    match covered.binary_search_by_key(&x, |(covered_x, _)| *covered_x) {
        Ok(index) => covered[index].1 += 1,
        Err(index) => {
            if covered.len() == covered.capacity() {
                covered.try_reserve(1).map_err(|_| {
                    RenderError::new(
                        "raster.allocation",
                        "stroke sparse scanline coverage allocation failed",
                    )
                })?;
            }
            covered.insert(index, (x, 1));
        }
    }
    Ok(())
}

/// Flattens stored line and cubic geometry in authored order under the caller's checked edge bound.
///
/// # Errors
///
/// Returns cancellation, numeric subdivision, request-wide edge limits, or allocation diagnostics.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn flattened_path_edges(
    path: &toniator_geometry::CurvePath,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<Vec<(Point2, Point2)>, RenderError> {
    let mut points = Vec::new();
    for segment in path.segments() {
        match segment {
            CurveSegment::Line(line) => {
                if points.is_empty() {
                    points.try_reserve(1).map_err(|_| {
                        RenderError::new("raster.allocation", "path origin allocation failed")
                    })?;
                    points.push(sampled_point(transform.point(line.start()))?);
                }
                push_flattened_point(&mut points, transform.point(line.end()), work)?;
            }
            CurveSegment::CubicBezier(cubic) => {
                if points.is_empty() {
                    points.try_reserve(1).map_err(|_| {
                        RenderError::new("raster.allocation", "path origin allocation failed")
                    })?;
                    points.push(sampled_point(transform.point(cubic.start()))?);
                }
                flatten_cubic(
                    transform.point(cubic.start()),
                    transform.point(cubic.control_1()),
                    transform.point(cubic.control_2()),
                    transform.point(cubic.end()),
                    0,
                    &mut points,
                    work,
                )?;
            }
        }
    }
    let mut edges = Vec::new();
    edges
        .try_reserve_exact(points.len().saturating_sub(1))
        .map_err(|_| RenderError::new("raster.allocation", "path edge allocation failed"))?;
    edges.extend(points.windows(2).map(|pair| (pair[0], pair[1])));
    Ok(edges)
}

/// Flattens every independent canonical outline contour under the shared raster edge budget.
///
/// # Errors
///
/// Returns cancellation, numeric subdivision, edge-limit, or allocation diagnostics without changing
/// canonical outline topology or applying consumer clipping before raster sampling.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn flattened_outline_edges(
    outline: &toniator_geometry::CanonicalFilledOutline,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<Vec<(Point2, Point2)>, RenderError> {
    let mut edges = Vec::new();
    for contour in &outline.contours {
        work.check()?;
        let mut points = Vec::new();
        for segment in &contour.segments {
            match segment {
                CurveSegment::Line(line) => {
                    if points.is_empty() {
                        points.try_reserve(1).map_err(|_| {
                            RenderError::new(
                                "raster.allocation",
                                "outline origin allocation failed",
                            )
                        })?;
                        points.push(sampled_point(transform.point(line.start()))?);
                    }
                    push_flattened_point(&mut points, transform.point(line.end()), work)?;
                }
                CurveSegment::CubicBezier(cubic) => {
                    if points.is_empty() {
                        points.try_reserve(1).map_err(|_| {
                            RenderError::new(
                                "raster.allocation",
                                "outline origin allocation failed",
                            )
                        })?;
                        points.push(sampled_point(transform.point(cubic.start()))?);
                    }
                    flatten_cubic(
                        transform.point(cubic.start()),
                        transform.point(cubic.control_1()),
                        transform.point(cubic.control_2()),
                        transform.point(cubic.end()),
                        0,
                        &mut points,
                        work,
                    )?;
                }
            }
        }
        edges
            .try_reserve(points.len().saturating_sub(1))
            .map_err(|_| RenderError::new("raster.allocation", "outline edge allocation failed"))?;
        edges.extend(points.windows(2).map(|pair| (pair[0], pair[1])));
    }
    Ok(edges)
}

/// Tests nonzero winding coverage across every ordered outline contour.
/// # Errors
/// Returns cancellation or sampled uncertainty rather than comparing an ambiguous determinant.
fn point_in_nonzero_outline(
    edges: &[(Point2, Point2)],
    point: Point2,
    work: &RasterWork<'_>,
) -> Result<bool, RenderError> {
    let mut winding = 0_i32;
    for (start, end) in edges {
        work.check()?;
        if start.y <= point.y && end.y > point.y {
            let cross = sampled_winding_cross(*start, *end, point, work)?;
            if cross > 0.0 {
                winding += 1;
            }
        } else if start.y > point.y && end.y <= point.y {
            let cross = sampled_winding_cross(*start, *end, point, work)?;
            if cross < 0.0 {
                winding -= 1;
            }
        }
    }
    Ok(winding != 0)
}

/// Recursively appends a deterministic cubic polyline whose control polygon is within 1/64 pixel flatness.
///
/// # Errors
///
/// Returns cancellation, numeric-stagnation/depth, or request-wide edge-limit diagnostics.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn flatten_cubic(
    a: Point2,
    b: Point2,
    c: Point2,
    d: Point2,
    depth: u8,
    points: &mut Vec<Point2>,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    const PIXEL_TOLERANCE: f64 = 1.0 / 64.0;
    for point in [a, b, c, d] {
        sampled_point(point)?;
    }
    if sampled_control_polygon_extent([a, b, c, d])? <= PIXEL_TOLERANCE {
        work.check()?;
        return push_flattened_point(points, d, work);
    }
    let flatness = sampled_point_line_distance(b, a, d)?.max(sampled_point_line_distance(c, a, d)?);
    work.check()?;
    if flatness <= PIXEL_TOLERANCE {
        return push_flattened_point(points, d, work);
    }
    let ab = sampled_midpoint(a, b)?;
    let bc = sampled_midpoint(b, c)?;
    let cd = sampled_midpoint(c, d)?;
    let abc = sampled_midpoint(ab, bc)?;
    let bcd = sampled_midpoint(bc, cd)?;
    let mid = sampled_midpoint(abc, bcd)?;
    if depth >= 60 || mid == a || mid == d {
        if sampled_control_polygon_extent([a, b, c, d])? <= PIXEL_TOLERANCE {
            return push_flattened_point(points, d, work);
        }
        return Err(RenderError::new(
            "raster.flatten.numeric",
            "cubic subdivision cannot meet output-pixel tolerance",
        ));
    }
    flatten_cubic(a, ab, abc, mid, depth + 1, points, work)?;
    flatten_cubic(mid, bcd, cd, d, depth + 1, points, work)
}

/// Returns the finite transformed control-polygon diameter before chord-based flattening.
fn control_polygon_extent(points: [Point2; 4]) -> f64 {
    points
        .iter()
        .enumerate()
        .flat_map(|(index, first)| {
            points[index + 1..]
                .iter()
                .map(move |second| (first.x - second.x).hypot(first.y - second.y))
        })
        .fold(0.0_f64, f64::max)
}

/// Appends one flattened endpoint only while the exact request edge budget remains available.
///
/// # Errors
///
/// Returns cancellation or the exact request-wide flattened-edge limit diagnostic.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn push_flattened_point(
    points: &mut Vec<Point2>,
    point: Point2,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    work.edge()?;
    points.push(sampled_point(point)?);
    Ok(())
}

/// Measures one point's Euclidean distance from an infinite finite chord line.
fn point_line_distance(point: Point2, start: Point2, end: Point2) -> f64 {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length = (dx * dx + dy * dy).sqrt();
    if length == 0.0 {
        return ((point.x - start.x).powi(2) + (point.y - start.y).powi(2)).sqrt();
    }
    ((dy * point.x - dx * point.y + end.x * start.y - end.y * start.x).abs()) / length
}

/// Returns the midpoint of two finite points without changing path topology.
fn midpoint(a: Point2, b: Point2) -> Point2 {
    Point2::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
}

/// Computes fixed-grid even-odd coverage with certified signs and the original half-open right ray.
///
/// # Errors
///
/// Returns cancellation while sampling subpixels or traversing flattened edges.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn polygon_coverage_even_odd(
    edges: &[(Point2, Point2)],
    x: u32,
    y: u32,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    let mut inside = 0_u32;
    let samples = match work.antialiasing {
        RasterAntialiasing::On => SUBPIXEL_GRID,
        RasterAntialiasing::Off => 1,
    };
    for sub_y in 0..samples {
        for sub_x in 0..samples {
            work.check()?;
            let point = Point2::new(
                f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(samples),
                f64::from(y) + (f64::from(sub_y) + 0.5) / f64::from(samples),
            );
            if !work.contains_sample(point.x, point.y) {
                continue;
            }
            let mut crossings = 0usize;
            for (a, b) in edges {
                work.check()?;
                if (a.y > point.y) != (b.y > point.y) {
                    let sign = sampled_predicates::orientation(*a, *b, point, work)?;
                    if (b.y > a.y && sign > 0) || (b.y < a.y && sign < 0) {
                        crossings += 1;
                    }
                }
            }
            if crossings % 2 == 1 {
                inside += 1;
            }
        }
    }
    Ok(f64::from(inside) / f64::from(samples * samples))
}

/// Samples one closed canonical region through fixed nonzero winding coverage.
///
/// # Errors
///
/// Returns cancellation while visiting finite subpixel and edge work.
/// Returns `raster.sample.numeric` when actually evaluated sampled arithmetic is nonfinite.
fn polygon_coverage_nonzero(
    edges: &[(Point2, Point2)],
    x: u32,
    y: u32,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    let samples = if matches!(work.antialiasing, RasterAntialiasing::On) {
        SUBPIXEL_GRID
    } else {
        1
    };
    let mut inside = 0_u32;
    for sub_y in 0..samples {
        for sub_x in 0..samples {
            work.check()?;
            let point = Point2::new(
                f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(samples),
                f64::from(y) + (f64::from(sub_y) + 0.5) / f64::from(samples),
            );
            if work.contains_sample(point.x, point.y)
                && point_in_nonzero_outline(edges, point, work)?
            {
                inside += 1;
            }
        }
    }
    Ok(f64::from(inside) / f64::from(samples * samples))
}

/// Carries nominal ellipse arithmetic and conservative original canonical-axis support.
/// Unavailable exclusion proofs use[-Inf,+Inf] sentinels ONLY as comparison bounds; these are
/// never mapped geometry, normalized-distance operands or accepted finite-coordinate authority.
#[derive(Clone, Copy, Debug)]
struct MappedSampledEllipse {
    center: Point2,
    radius_x: f64,
    radius_y: f64,
    support: [f64; 4],
}

/// Maps a positive authored circle without interpreting underflow as authored emptiness.
/// Canonical support is enclosed BEFORE mapping, preserving exact left/right cancellation.
/// An uncertain support axis supplies no exclusion proof; it never changes the nominal conic test.
/// # Errors
/// Returns sampled numeric errors for nonfinite mapping or positive-derived-zero radii.
fn mapped_sampled_ellipse(
    center: Point2,
    radius: f64,
    transform: CanonicalRasterTransform,
) -> Result<Option<MappedSampledEllipse>, RenderError> {
    if radius == 0.0 {
        return Ok(None);
    }
    sampled_finite(radius)?;
    let mapped = sampled_point(transform.point(center))?;
    let rx = sampled_finite(radius * transform.scale_x)?;
    let ry = sampled_finite(radius * transform.scale_y)?;
    if radius < 0.0 || rx <= 0.0 || ry <= 0.0 {
        return Err(sampled_predicates::uncertainty());
    }
    let axis = |position: f64, scale: f64, offset: f64| {
        use sampled_predicates::Interval;
        let c = Interval::point(position)?;
        let r = Interval::point(radius)?;
        let s = Interval::point(scale)?;
        let o = Interval::point(offset)?;
        let low = c.sub(r)?.mul(s)?.add(o)?;
        let high = c.add(r)?.mul(s)?.add(o)?;
        Some(Interval {
            low: low.low,
            high: high.high,
        })
    };
    let unknown = sampled_predicates::Interval {
        low: f64::NEG_INFINITY,
        high: f64::INFINITY,
    };
    let x = axis(center.x, transform.scale_x, transform.offset_x).unwrap_or(unknown);
    let y = axis(center.y, transform.scale_y, transform.offset_y).unwrap_or(unknown);
    Ok(Some(MappedSampledEllipse {
        center: mapped,
        radius_x: rx,
        radius_y: ry,
        support: [x.low, y.low, x.high, y.high],
    }))
}

/// Composites one mapped ellipse with bounded rows, optional cancellation and unchanged normalized math.
/// Authored exact-zero circles remain empty; no partial surface escapes an error.
/// # Errors
/// Returns cancellation or numeric/allocation diagnostics before accepting the local surface.
#[allow(clippy::too_many_arguments)]
fn composite_ellipse<P: RasterPixelSink>(
    pixels: &mut P,
    width: u32,
    height: u32,
    ellipse: Option<MappedSampledEllipse>,
    color: &ColorValue,
    opacity: f64,
    antialiasing: RasterAntialiasing,
    work: Option<&RasterWork<'_>>,
) -> Result<(), RenderError> {
    if let Some(work) = work {
        work.check()?;
    }
    let Some(ellipse) = ellipse else {
        return Ok(());
    };
    let [min_x, min_y, max_x, max_y] = sampled_ellipse_bounds(
        ellipse.center.x,
        ellipse.center.y,
        ellipse.radius_x,
        ellipse.radius_y,
        width,
        height,
    )?;
    for y in min_y..max_y {
        if let Some(work) = work {
            work.check()?;
        }
        for x in min_x..max_x {
            let coverage = ellipse_coverage(ellipse, x, y, antialiasing, work)?;
            if coverage != 0.0 {
                pixels.paint_ellipse(
                    y as usize * width as usize + x as usize,
                    coverage,
                    color,
                    opacity,
                );
            }
        }
    }
    Ok(())
}

/// Samples the original ellipse norm only after excluding provably outside canonical support.
/// Positive-infinite squared distance remains safely outside; uncertain conic boundary conditioning
/// is deliberately not claimed solved by this axis-support proof.
/// # Errors
/// Returns cancellation while traversing the fixed1/8 sample grid.
fn ellipse_coverage(
    ellipse: MappedSampledEllipse,
    x: u32,
    y: u32,
    antialiasing: RasterAntialiasing,
    work: Option<&RasterWork<'_>>,
) -> Result<f64, RenderError> {
    let samples = if antialiasing == RasterAntialiasing::On {
        SUBPIXEL_GRID
    } else {
        1
    };
    let mut inside = 0;
    for sample_y in 0..samples {
        for sample_x in 0..samples {
            if let Some(work) = work {
                work.check()?;
            }
            let px = f64::from(x) + (f64::from(sample_x) + 0.5) / f64::from(samples);
            let py = f64::from(y) + (f64::from(sample_y) + 0.5) / f64::from(samples);
            if work.is_some_and(|w| !w.contains_sample(px, py)) {
                continue;
            }
            if px < ellipse.support[0]
                || py < ellipse.support[1]
                || px > ellipse.support[2]
                || py > ellipse.support[3]
            {
                continue;
            }
            let dx = (px - ellipse.center.x) / ellipse.radius_x;
            let dy = (py - ellipse.center.y) / ellipse.radius_y;
            if dx.mul_add(dx, dy * dy) <= 1.0 {
                inside += 1;
            }
        }
    }
    Ok(f64::from(inside) / f64::from(samples * samples))
}

/// Measures one retained native circle through the accepted 8x8 coverage contract.
///
/// # Errors
///
/// Returns cancellation while traversing subpixel samples.
#[allow(dead_code)] // Retained legacy 8x8 circle AA for bounded reference checks.
fn circle_coverage(
    mark: &CanonicalCircleMark,
    x: u32,
    y: u32,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    circle_coverage_at(mark.center.x, mark.center.y, mark.radius, x, y, work)
}

/// Composites one retained preview circle inside fitted canvas bounds with cancellation polling.
///
/// # Errors
///
/// Returns cancellation while traversing bounded pixels or subpixel samples.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // Retained legacy 8x8 circle AA for bounded reference checks.
fn composite_circle_transformed(
    pixels: &mut [PremultipliedLinearPixel],
    width: u32,
    height: u32,
    mark: &CanonicalCircleMark,
    color: &ColorValue,
    opacity: f64,
    transform: PreviewTransform,
    work: &RasterWork<'_>,
) -> Result<(), RenderError> {
    let center_x = transform.offset_x + mark.center.x * transform.scale;
    let center_y = transform.offset_y + mark.center.y * transform.scale;
    let radius = mark.radius * transform.scale;
    let min_x = (center_x - radius - 1.0)
        .floor()
        .max(transform.offset_x.floor())
        .max(0.0) as u32;
    let min_y = (center_y - radius - 1.0)
        .floor()
        .max(transform.offset_y.floor())
        .max(0.0) as u32;
    let max_x = (center_x + radius + 1.0)
        .ceil()
        .min(transform.right.ceil())
        .min(f64::from(width)) as u32;
    let max_y = (center_y + radius + 1.0)
        .ceil()
        .min(transform.bottom.ceil())
        .min(f64::from(height)) as u32;
    for y in min_y..max_y {
        work.check()?;
        for x in min_x..max_x {
            let coverage =
                circle_coverage_clipped(center_x, center_y, radius, x, y, transform, work)?;
            if coverage == 0.0 {
                continue;
            }
            let source_alpha = (color.alpha * opacity * coverage).clamp(0.0, 1.0);
            let destination = &mut pixels[y as usize * width as usize + x as usize];
            let remaining = 1.0 - source_alpha;
            destination.red = color.red * source_alpha + destination.red * remaining;
            destination.green = color.green * source_alpha + destination.green * remaining;
            destination.blue = color.blue * source_alpha + destination.blue * remaining;
            destination.alpha = source_alpha + destination.alpha * remaining;
        }
    }
    Ok(())
}

/// Measures accepted 8x8 circle coverage at one native/output pixel.
///
/// # Errors
///
/// Returns cancellation while traversing subpixel samples.
#[allow(dead_code)] // Retained legacy 8x8 circle AA for bounded reference checks.
fn circle_coverage_at(
    center_x: f64,
    center_y: f64,
    radius: f64,
    x: u32,
    y: u32,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    let mut inside = 0_u32;
    for sample_y in 0..SUBPIXEL_GRID {
        for sample_x in 0..SUBPIXEL_GRID {
            work.check()?;
            let point_x = f64::from(x) + (f64::from(sample_x) + 0.5) / f64::from(SUBPIXEL_GRID);
            let point_y = f64::from(y) + (f64::from(sample_y) + 0.5) / f64::from(SUBPIXEL_GRID);
            let dx = point_x - center_x;
            let dy = point_y - center_y;
            if dx.mul_add(dx, dy * dy) <= radius * radius {
                inside += 1;
            }
        }
    }
    Ok(f64::from(inside) / f64::from(SUBPIXEL_GRID * SUBPIXEL_GRID))
}

/// Measures accepted 8x8 preview-circle coverage clipped to the fitted canvas rectangle.
///
/// # Errors
///
/// Returns cancellation while traversing subpixel samples.
#[allow(dead_code)] // Retained legacy 8x8 circle AA for bounded reference checks.
fn circle_coverage_clipped(
    center_x: f64,
    center_y: f64,
    radius: f64,
    x: u32,
    y: u32,
    transform: PreviewTransform,
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    let mut inside = 0_u32;
    for sample_y in 0..SUBPIXEL_GRID {
        for sample_x in 0..SUBPIXEL_GRID {
            work.check()?;
            let point_x = f64::from(x) + (f64::from(sample_x) + 0.5) / f64::from(SUBPIXEL_GRID);
            let point_y = f64::from(y) + (f64::from(sample_y) + 0.5) / f64::from(SUBPIXEL_GRID);
            let dx = point_x - center_x;
            let dy = point_y - center_y;
            if point_x >= transform.offset_x
                && point_x < transform.right
                && point_y >= transform.offset_y
                && point_y < transform.bottom
                && dx.mul_add(dx, dy * dy) <= radius * radius
            {
                inside += 1;
            }
        }
    }
    Ok(f64::from(inside) / f64::from(SUBPIXEL_GRID * SUBPIXEL_GRID))
}

pub fn encode_png(surface: &RasterSurface) -> Result<Vec<u8>, RenderError> {
    let mut output = Vec::new();
    PngEncoder::new(&mut output)
        .write_image(
            surface.pixels(),
            surface.width(),
            surface.height(),
            ColorType::Rgba8.into(),
        )
        .map_err(|_| RenderError::new("png.encode", "could not encode RasterSurface"))?;
    Ok(output)
}

/// Encodes straight RGBA with an explicit PNG pixels-per-metre density for print sizing.
///
/// Pixel dimensions remain those of the surface; the pHYs chunk records one
/// rounded integer density on both axes and does not resample artwork.
///
/// # Errors
/// Returns an encoder diagnostic without publishing partial PNG bytes.
pub fn encode_png_with_density(
    surface: &RasterSurface,
    pixels_per_metre: u32,
) -> Result<Vec<u8>, RenderError> {
    if pixels_per_metre == 0 {
        return Err(RenderError::new(
            "png.density",
            "pixels per metre must be positive",
        ));
    }
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, surface.width(), surface.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_pixel_dims(Some(png::PixelDimensions {
            xppu: pixels_per_metre,
            yppu: pixels_per_metre,
            unit: png::Unit::Meter,
        }));
        let mut writer = encoder
            .write_header()
            .map_err(|_| RenderError::new("png.encode", "could not write PNG header"))?;
        writer
            .write_image_data(surface.pixels())
            .map_err(|_| RenderError::new("png.encode", "could not encode RasterSurface"))?;
    }
    Ok(output)
}

#[cfg(test)]
mod print_density_tests {
    use super::*;

    /// Verifies that pHYs records rounded metric density without changing exact RGBA samples.
    #[test]
    fn png_density_round_trip_keeps_native_pixels() {
        let surface = RasterSurface::new(2, 1, vec![10, 20, 30, 0, 40, 50, 60, 255]).unwrap();
        let encoded = encode_png_with_density(&surface, 11_811).unwrap();
        let mut decoder = png::Decoder::new(std::io::Cursor::new(encoded));
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder.read_info().unwrap();
        let density = reader.info().pixel_dims.unwrap();
        assert_eq!(
            (density.xppu, density.yppu, density.unit),
            (11_811, 11_811, png::Unit::Meter)
        );
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(&pixels[..info.buffer_size()], surface.pixels());
    }
}

/// Converts canonical linear RGB to sRGB at a presentation/output boundary.
/// Clips the component to 0–1 before applying the shared double-precision transfer.
pub fn linear_to_srgb(value: f64) -> f64 {
    creatiator::color::linear_to_srgb(value.clamp(0.0, 1.0))
}

/// Converts sRGB to canonical linear RGB at a presentation/input boundary.
/// Clips the component to 0–1 before applying the shared double-precision transfer.
pub fn srgb_to_linear(value: f64) -> f64 {
    creatiator::color::srgb_to_linear(value.clamp(0.0, 1.0))
}

/// Quantizes exact endpoints without a transfer call; other values use the shared f64 transfer.
fn quantize_srgb(value: f64) -> u8 {
    if value <= 0.0 {
        0
    } else if value >= 1.0 {
        255
    } else {
        (linear_to_srgb(value) * 255.0).round() as u8
    }
}
fn quantize_linear(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Serializes only the final SVG consumer of an immutable canonical scene.
///
/// The normal policy has no arbitrary creative-work ceiling. Geometry errors
/// and allocation failure are reported before callers publish any bytes.
///
/// # Errors
/// Returns serialization, geometry, or allocation diagnostics.
pub fn write_svg(scene: &RenderScene) -> Result<String, RenderError> {
    write_svg_cancellable_with_limits(scene, SvgSerializationLimits::default(), &|| false)
}

/// Limits the number of canonical or flattened edges admitted to one SVG join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgSerializationLimits {
    max_edges: usize,
}

impl SvgSerializationLimits {
    /// Builds a nonzero explicit SVG work ceiling for a bounded caller.
    ///
    /// # Errors
    /// Rejects a zero edge ceiling.
    pub fn new(max_edges: usize) -> Result<Self, RenderError> {
        if max_edges == 0 {
            return Err(RenderError::new(
                "svg.limits.edges",
                "SVG edge limit must be positive",
            ));
        }
        Ok(Self { max_edges })
    }
}

impl Default for SvgSerializationLimits {
    /// Leaves normal creative work uncapped while preserving checked arithmetic and allocation errors.
    fn default() -> Self {
        Self {
            max_edges: usize::MAX,
        }
    }
}

/// Builds SVG privately and checks cancellation before returning complete bytes.
///
/// Joining is a final SVG consumer operation; it never changes the scene, PNG,
/// preview, or animation raster request.
///
/// # Errors
/// Returns cancellation, work-limit, geometry, precision, or allocation diagnostics.
pub fn write_svg_cancellable_with_limits(
    scene: &RenderScene,
    limits: SvgSerializationLimits,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<String, RenderError> {
    let prepared_scene = materialization::prepare_scene_with_contract(
        scene,
        "toniator-svg-complete-normalization-v1",
        cancelled,
    )?;
    let scene = prepared_scene.as_ref();

    let mut join = svg_join::SvgJoin::new(scene.canvas(), limits.max_edges, cancelled)?;
    let document = match scene.model {
        None => write_stage5_svg(scene, &mut join),
        Some(model) => write_modeled_svg(scene, model, &mut join),
    }?;
    join.check()?;
    Ok(document)
}

/// Serializes one unmodeled canonical scene with one final canvas clip and editable mark geometry.
///
/// # Errors
/// Returns shared SVG cancellation, precision, allocation, or explicit work-limit diagnostics.
fn write_stage5_svg(
    scene: &RenderScene,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<String, RenderError> {
    let width = compact_number(scene.canvas.width);
    let height = compact_number(scene.canvas.height);
    let mut document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n<metadata>family={};realization={};scene={}</metadata>\n<defs><clipPath id=\"canvas-clip\"><rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\"/></clipPath></defs>\n",
        xml_escape(&scene.identity.family_fingerprint),
        xml_escape(&scene.identity.realization_fingerprint),
        xml_escape(&scene.identity.scene_fingerprint),
    );
    for layer in &scene.layers {
        if !layer.visible {
            continue;
        }
        let color = color_hex(&layer.color);
        let opacity = compact_number(layer.color.alpha);
        let channel_opacity = compact_number(layer.opacity);
        document.push_str(&format!("<g id=\"channel-{}\" clip-path=\"url(#canvas-clip)\" fill=\"{color}\" fill-opacity=\"{opacity}\" opacity=\"{channel_opacity}\">\n", layer.channel_id.0));
        write_svg_outputs(
            &mut document,
            layer,
            false,
            &mut svg_source_alpha::Transfer::default(),
            &scene.canvas,
            join,
        )?;
        document.push_str("</g>\n");
    }
    document.push_str("</svg>\n");
    Ok(document)
}

/// Serializes one modeled scene as deterministic editable SVG with its fixed model compositor.
///
/// RGB adds premultiplied linear channel colors and alpha with saturation; CMYK applies its
/// fixed-transmittance equations. Both reference live unfiltered channels in the original frame.
/// SourceColorAlpha retains original opaque source fills and painter order inside one authored
/// channel-opacity group; a crispEdges hint requests hard display sampling without baking geometry.
///
/// # Errors
/// Returns shared SVG cancellation, precision, allocation, or explicit work-limit diagnostics.
fn write_modeled_svg(
    scene: &RenderScene,
    model: HalftoneChannelModel,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<String, RenderError> {
    let width = compact_number(scene.canvas.width);
    let height = compact_number(scene.canvas.height);
    let title = match model {
        HalftoneChannelModel::Rgb => "Toniator RGB halftone",
        HalftoneChannelModel::Cmyk => "Toniator CMYK halftone",
        HalftoneChannelModel::SourceColorAlpha => "Toniator source-colored halftone",
    };
    let transfer_enabled = model == HalftoneChannelModel::SourceColorAlpha
        && svg_source_alpha::needs_transfer(scene, join)?;
    let mut source_transfer = svg_source_alpha::Transfer::new(scene, transfer_enabled, join)?;
    let filtered = model != HalftoneChannelModel::SourceColorAlpha;
    let reference_namespace = " xmlns:xlink=\"http://www.w3.org/1999/xlink\"";
    let ink_hint = if model == HalftoneChannelModel::SourceColorAlpha {
        " shape-rendering=\"crispEdges\""
    } else {
        ""
    };
    let mut document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"{reference_namespace}{ink_hint} width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n<title>{title}</title>\n<metadata>family={};realization={};scene={}</metadata>\n<defs><clipPath id=\"canvas-clip\"><rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\"/></clipPath>\n",
        xml_escape(&scene.identity.family_fingerprint),
        xml_escape(&scene.identity.realization_fingerprint),
        xml_escape(&scene.identity.scene_fingerprint),
    );
    match model {
        HalftoneChannelModel::Rgb => write_rgb_svg_filter_definitions(&mut document, scene),
        HalftoneChannelModel::Cmyk => write_cmyk_svg_filter_definitions(&mut document, scene),
        HalftoneChannelModel::SourceColorAlpha if source_transfer.enabled() => {
            svg_source_alpha::write_filters(&mut document, scene, &source_transfer, join)?;
        }
        HalftoneChannelModel::SourceColorAlpha => {}
    }
    document.push_str("</defs>\n");
    document.push_str(
        "<g id=\"canvas\" clip-path=\"url(#canvas-clip)\" style=\"isolation:isolate\">\n",
    );
    if filtered {
        let (id, filter) = match model {
            HalftoneChannelModel::Rgb => ("rgb-composition", "rgb-fixed-addition"),
            HalftoneChannelModel::Cmyk => ("cmyk-composition", "cmyk-fixed-transmittance"),
            HalftoneChannelModel::SourceColorAlpha => {
                unreachable!("source alpha has no channel-input filter")
            }
        };
        document.push_str(&format!("<g id=\"{id}\" filter=\"url(#{filter})\">\n"));
    }
    if source_transfer.enabled() {
        document
            .push_str("<g id=\"source-alpha-composition\" filter=\"url(#source-alpha-encode)\">\n");
    }
    for layer in &scene.layers {
        write_svg_channel_group(
            &mut document,
            layer,
            &mut source_transfer,
            &scene.canvas,
            join,
        )?;
    }
    if filtered || source_transfer.enabled() {
        document.push_str("</g>\n");
    }
    document.push_str("</g>\n");
    document.push_str("</svg>\n");
    Ok(document)
}

/// References every live unfiltered channel in the original canvas frame exactly once.
/// RGB/CMYK ordinary scenes have three/four channels; all admitted ordered layer counts remain
/// supported. The parent filter never consumes SourceGraphic or moves canonical geometry.
fn write_svg_channel_inputs(document: &mut String, scene: &RenderScene) {
    let width = compact_number(scene.canvas.width);
    let height = compact_number(scene.canvas.height);
    for layer in &scene.layers {
        let id = layer.channel_id.0;
        document.push_str(&format!("<feImage x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" href=\"#channel-{id}\" xlink:href=\"#channel-{id}\" result=\"channel-{id}-layer\"/>\n"));
    }
}

/// Adds the captured RGB layers with linear premultiplied arithmetic, including saturated alpha.
/// Every layer first resolves its local source-over paint before capture. Filter arithmetic adds
/// the layer P and A components; it never screens colors or unions alpha with source-over.
/// # Panics
/// Requires the validated scene's nonempty ordered layer list.
fn write_rgb_svg_filter_definitions(document: &mut String, scene: &RenderScene) {
    let width = compact_number(scene.canvas.width);
    let height = compact_number(scene.canvas.height);
    document.push_str(&format!("<filter id=\"rgb-fixed-addition\" filterUnits=\"userSpaceOnUse\" primitiveUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" color-interpolation-filters=\"linearRGB\">\n"));
    write_svg_channel_inputs(document, scene);
    let mut sum = format!("channel-{}-layer", scene.layers[0].channel_id.0);
    for (index, layer) in scene.layers.iter().enumerate().skip(1) {
        let next = format!("rgb-addition-{index}");
        document.push_str(&format!("<feComposite in=\"{sum}\" in2=\"channel-{}-layer\" operator=\"arithmetic\" k2=\"1\" k3=\"1\" result=\"{next}\"/>\n", layer.channel_id.0));
        sum = next;
    }
    document.push_str("</filter>\n");
}

/// Applies fixed linear transmittance and coverage union to live same-document channel inputs.
/// Every input keeps its original canvas position, local source-over paints and editable IDs;
/// no atlas extent multiplication, offset capture or SourceGraphic composition participates.
/// # Panics
/// Requires the validated scene's nonempty ordered layer list.
fn write_cmyk_svg_filter_definitions(document: &mut String, scene: &RenderScene) {
    let width = compact_number(scene.canvas.width);
    let height = compact_number(scene.canvas.height);
    document.push_str(&format!("<filter id=\"cmyk-fixed-transmittance\" filterUnits=\"userSpaceOnUse\" primitiveUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" color-interpolation-filters=\"linearRGB\">\n"));
    write_svg_channel_inputs(document, scene);
    document.push_str(&format!("<feFlood x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" flood-color=\"#ffffff\" result=\"canvas-white\"/>\n"));
    for layer in &scene.layers {
        let channel_id = layer.channel_id.0;
        document.push_str(&format!("<feComposite in=\"channel-{channel_id}-layer\" in2=\"canvas-white\" operator=\"over\" result=\"channel-{channel_id}-factor\"/>\n<feComposite in=\"canvas-white\" in2=\"channel-{channel_id}-layer\" operator=\"in\" result=\"channel-{channel_id}-coverage\"/>\n"));
    }

    let first_channel = scene.layers[0].channel_id.0;
    let mut transmittance = format!("channel-{first_channel}-factor");
    let mut coverage = format!("channel-{first_channel}-coverage");
    for (index, layer) in scene.layers.iter().enumerate().skip(1) {
        let channel_id = layer.channel_id.0;
        let next_transmittance = format!("cmyk-transmittance-{index}");
        let next_coverage = format!("cmyk-coverage-{index}");
        document.push_str(&format!(
            "<feBlend in=\"{transmittance}\" in2=\"channel-{channel_id}-factor\" mode=\"multiply\" result=\"{next_transmittance}\"/>\n<feComposite in=\"channel-{channel_id}-coverage\" in2=\"{coverage}\" operator=\"over\" result=\"{next_coverage}\"/>\n"
        ));
        transmittance = next_transmittance;
        coverage = next_coverage;
    }
    document.push_str(&format!(
        "<feComposite in=\"{transmittance}\" in2=\"{coverage}\" operator=\"arithmetic\" k2=\"1\" k3=\"1\" k4=\"-1\"/>\n</filter>\n"
    ));
}

/// Serializes one live unfiltered modeled channel with unchanged local paint and visibility.
/// Original-frame pointwise RGB/CMYK inputs are bounded by their explicit filter regions and the
/// final outer canvas clip; no redundant per-channel clip resamples coverage. Each model
/// retains authored local paint; channel opacity applies once on its completed parent group.
/// # Errors
/// Returns shared SVG cancellation, precision, allocation, or explicit work-limit diagnostics.
fn write_svg_channel_group(
    document: &mut String,
    layer: &RenderLayer,
    source_transfer: &mut svg_source_alpha::Transfer,
    canvas: &CanvasSpec,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<(), RenderError> {
    let mut styles = Vec::new();
    if !layer.visible {
        styles.push("display:none".to_owned());
    }
    let style = (!styles.is_empty()).then(|| format!(" style=\"{}\"", styles.join(";")));
    document.push_str(&format!(
        "<g id=\"channel-{}\"{} opacity=\"{}\">\n",
        layer.channel_id.0,
        style.unwrap_or_default(),
        compact_number(layer.opacity),
    ));
    write_svg_outputs(document, layer, true, source_transfer, canvas, join)?;
    document.push_str("</g>\n");
    Ok(())
}

/// Appends maximal eligible opaque output runs as one editable filled path.
///
/// Paint-bearing or translucent outputs flush the current run before their
/// original ordered serializer is called. Every output retains its ordered ordinal in primitive
/// IDs, including empty outputs; paint and primitive enumeration remain local to that output.
/// Source-colored paint stays on original opaque primitives; the enclosing channel applies opacity
/// once after their stable painter order resolves the local plate.
/// Opaque same-ink runs emit one editable compound at any channel opacity; fractional paint
/// retains analytic coverage depth. The enclosing channel group scales the completed result.
///
/// # Errors
/// Returns cancellation, work-limit, precision, or geometry diagnostics.
fn write_svg_outputs(
    document: &mut String,
    layer: &RenderLayer,
    modeled: bool,
    source_transfer: &mut svg_source_alpha::Transfer,
    canvas: &CanvasSpec,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<(), RenderError> {
    let mut run = Vec::new();
    let mut run_ordinal = 0_usize;
    for (output_ordinal, output) in layer.outputs.iter().enumerate() {
        join.check()?;
        let eligible = !source_transfer.enabled() && output.primitive_paints.is_none();
        if eligible {
            run.push(output);
            continue;
        }
        if !run.is_empty() {
            write_svg_uniform_run(document, layer, run_ordinal, &run, join)?;
            run_ordinal += 1;
            run.clear();
        }
        write_svg_geometry(
            document,
            output.geometry(),
            layer.channel_id.0,
            output_ordinal,
            modeled.then_some(layer),
            modeled.then_some(output),
            source_transfer,
            canvas,
            join,
        )?;
    }
    if !run.is_empty() {
        write_svg_uniform_run(document, layer, run_ordinal, &run, join)?;
    }
    Ok(())
}

/// Selects opaque union or analytic translucent coverage for one ordered uniform ink run.
/// # Errors
/// Returns the unchanged SVG work, precision, cancellation, formatting or allocation diagnostic.
fn write_svg_uniform_run(
    document: &mut String,
    layer: &RenderLayer,
    ordinal: usize,
    outputs: &[&RenderOutputLayer],
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<(), RenderError> {
    if layer.color.alpha == 0.0 {
        document.push_str("<g fill-opacity=\"0\">\n");
        let geometries: Vec<_> = outputs.iter().map(|output| output.geometry()).collect();
        join.write_run(
            document,
            layer.channel_id.0,
            ordinal,
            &layer.color,
            &geometries,
        )?;
        document.push_str("</g>\n");
        Ok(())
    } else if layer.color.alpha < 1.0 {
        join.write_uniform_run(
            document,
            layer.channel_id.0,
            ordinal,
            &layer.color,
            1.0,
            outputs,
        )
    } else {
        let geometries: Vec<_> = outputs.iter().map(|output| output.geometry()).collect();
        join.write_run(
            document,
            layer.channel_id.0,
            ordinal,
            &layer.color,
            &geometries,
        )
    }
}

/// Serializes validated canonical geometry without resolving document resources.
///
/// This final consumer intersects closed fills with the canvas, omits empty/zero-radius
/// geometry, and preserves output-ordinal/primitive-index IDs, paint indices, fill rules, and order.
/// Curve coordinates retain roundtrip precision and canonical cubic controls;
/// partial circles retain their original radius in local relative arcs. Source-colored positive
/// fills remain opaque on each original primitive; whole-channel opacity lives on its parent.
///
/// # Errors
/// Returns cancellation, work-limit, allocation, closure, or precision diagnostics before publication.
#[expect(
    clippy::too_many_arguments,
    reason = "ordered SVG serialization keeps output identity, paint, canvas and work authority explicit"
)]
fn write_svg_geometry(
    document: &mut String,
    geometry: &GeometryOutput,
    channel_id: u64,
    output_ordinal: usize,
    layer: Option<&RenderLayer>,
    output: Option<&RenderOutputLayer>,
    source_transfer: &mut svg_source_alpha::Transfer,
    canvas: &CanvasSpec,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<(), RenderError> {
    for part in geometry.parts() {
        match part {
            GeometryOutputPart::CircularMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    join.check()?;
                    if mark.radius == 0.0
                        || !join.circle_intersects_canvas(mark.center, mark.radius)
                    {
                        continue;
                    }
                    let paint = layer.map_or_else(String::new, |layer| {
                        format!(
                            " fill=\"{}\"",
                            color_hex(output_primitive_paint(layer, output, index))
                        )
                    });
                    let opacity = layer.map_or_else(
                        || "".to_owned(),
                        |layer| {
                            format!(
                                " fill-opacity=\"{}\"",
                                compact_number(output_primitive_paint(layer, output, index).alpha)
                            )
                        },
                    );
                    let id = layer.map_or_else(String::new, |_| {
                        format!(" id=\"channel-{channel_id}-output-{output_ordinal}-mark-{index}\"")
                    });
                    let transfer = source_transfer.attribute();
                    write_svg_circle_geometry(
                        document,
                        mark.center,
                        mark.radius,
                        &format!("{id}{paint}{opacity}{transfer}"),
                        join,
                    )?;
                }
            }
            GeometryOutputPart::CanonicalMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    join.check()?;
                    if matches!(mark, CanonicalMark::Circle { center, radius, .. } if *radius == 0.0 || !join.circle_intersects_canvas(*center, *radius))
                    {
                        continue;
                    }
                    let paint = layer.map_or_else(String::new, |layer| {
                        format!(
                            " fill=\"{}\"",
                            color_hex(output_primitive_paint(layer, output, index))
                        )
                    });
                    let opacity = layer.map_or_else(
                        || "".to_owned(),
                        |layer| {
                            format!(
                                " fill-opacity=\"{}\"",
                                compact_number(output_primitive_paint(layer, output, index).alpha)
                            )
                        },
                    );
                    match mark {
                        CanonicalMark::DeferredPath(_) => {}
                        CanonicalMark::Circle { center, radius, .. } => {
                            let transfer = source_transfer.attribute();
                            let id = layer.map_or_else(String::new, |_| {
                                format!(" id=\"channel-{channel_id}-output-{output_ordinal}-mark-{index}\"")
                            });
                            write_svg_circle_geometry(
                                document,
                                *center,
                                *radius,
                                &format!("{id}{paint}{transfer} fill-rule=\"evenodd\"{opacity}"),
                                join,
                            )?;
                        }
                        CanonicalMark::ClosedPath(mark) => {
                            if !join.contour_intersects_canvas(mark.path.segments()) {
                                continue;
                            }
                            let mut data = String::new();
                            join.curve_data(&mut data, mark.path.segments(), false)?;
                            if data.is_empty() {
                                continue;
                            }
                            let transfer = source_transfer.attribute();
                            let id = layer.map_or_else(String::new, |_| {
                                format!(" id=\"channel-{channel_id}-output-{output_ordinal}-mark-{index}\"")
                            });
                            document.push_str(&format!(
                                "<path{id} d=\"{data}\"{paint}{transfer} fill-rule=\"{}\"{opacity}/>\n",
                                match mark.fill_rule {
                                    CanonicalFillRule::EvenOdd => "evenodd",
                                    CanonicalFillRule::NonZero => "nonzero",
                                }
                            ));
                        }
                    }
                }
            }
            GeometryOutputPart::CanonicalStrokes(strokes) => {
                for (index, stroke) in strokes.iter().enumerate() {
                    join.check()?;
                    let id = format!("channel-{channel_id}-output-{output_ordinal}-stroke-{index}");
                    if stroke.outline.contours.is_empty() {
                        continue;
                    }
                    if !outline_intersects_canvas(&stroke.outline, canvas) {
                        continue;
                    }
                    let data = svg_outline_path_data(&stroke.outline, join)?;
                    if data.is_empty() {
                        continue;
                    }
                    let paint = layer.map_or_else(String::new, |value| {
                        format!(
                            " fill=\"{}\" fill-opacity=\"{}\"",
                            color_hex(&value.color),
                            compact_number(value.color.alpha)
                        )
                    });
                    let transfer = source_transfer.attribute();
                    document.push_str(&format!(
                        "<path id=\"{id}\" d=\"{data}\" fill-rule=\"nonzero\"{paint}{transfer}/>\n"
                    ));
                }
            }
            GeometryOutputPart::CanonicalRegions(regions) => {
                for (index, region) in regions.regions().iter().enumerate() {
                    join.check()?;
                    if layer.is_some_and(|value| {
                        output_primitive_paint(value, output, index).alpha == 0.0
                    }) {
                        continue;
                    }
                    if region.bounds.max.x < 0.0
                        || region.bounds.max.y < 0.0
                        || region.bounds.min.x > canvas.width
                        || region.bounds.min.y > canvas.height
                    {
                        continue;
                    }
                    let data = svg_curve_path_data(&region.ring, join)?;
                    if data.is_empty() {
                        continue;
                    }
                    let paint = layer.map_or_else(String::new, |value| {
                        let paint = output_primitive_paint(value, output, index);
                        format!(
                            " fill=\"{}\" fill-opacity=\"{}\"",
                            color_hex(paint),
                            compact_number(paint.alpha)
                        )
                    });
                    let transfer = source_transfer.attribute();
                    document.push_str(&format!("<path id=\"channel-{channel_id}-output-{output_ordinal}-region-{index}\" d=\"{data}\" fill-rule=\"nonzero\"{paint}{transfer}/>\n"));
                }
            }
        }
    }
    Ok(())
}

/// Emits an ordered painted circle or its exact-radius canvas intersection with unchanged attributes.
///
/// Whole circles retain their existing element encoding; empty tangent fills emit nothing.
/// # Errors
/// Returns cancellation, work-limit, allocation, or clipping precision diagnostics.
fn write_svg_circle_geometry(
    document: &mut String,
    center: Point2,
    radius: f64,
    attributes: &str,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<(), RenderError> {
    if join.circle_needs_clipping(center, radius) {
        let mut data = String::new();
        join.clipped_circle_data(&mut data, center, radius)?;
        if !data.is_empty() {
            document.push_str(&format!("<path{attributes} d=\"{data}\"/>\n"));
        }
    } else {
        join.edges(4)?;
        document.push_str(&format!(
            "<circle{attributes} cx=\"{}\" cy=\"{}\" r=\"{}\"/>\n",
            compact_number(center.x),
            compact_number(center.y),
            compact_circle_radius(radius)
        ));
    }
    Ok(())
}

/// Resolves one output-local sampled paint while preserving channel-owned solid-paint fallback.
///
/// Region and mark consumers share this lookup only after validation has established exact
/// primitive cardinality; it never synthesizes, associates, or repairs paint data.
fn output_primitive_paint<'a>(
    layer: &'a RenderLayer,
    output: Option<&'a RenderOutputLayer>,
    index: usize,
) -> &'a ColorValue {
    output
        .and_then(|output| output.primitive_paints.as_ref())
        .and_then(|paints| paints.get(index))
        .unwrap_or(&layer.color)
}

/// Serializes one closed canonical path's final canvas intersection without changing its source.
///
/// # Errors
/// Returns cancellation, work-limit, allocation, closure, or clipping precision diagnostics.
fn svg_curve_path_data(
    path: &toniator_geometry::CurvePath,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<String, RenderError> {
    let mut data = String::new();
    join.curve_data(&mut data, path.segments(), false)?;
    Ok(data)
}

/// Reports whether derived outline bounds reach the final SVG canvas without clipping geometry.
fn outline_intersects_canvas(
    outline: &toniator_geometry::CanonicalFilledOutline,
    canvas: &CanvasSpec,
) -> bool {
    outline.bounds.is_some_and(|bounds| {
        bounds.max.x >= 0.0
            && bounds.max.y >= 0.0
            && bounds.min.x <= canvas.width
            && bounds.min.y <= canvas.height
    })
}

/// Serializes independent outline intersections as one directed path, preserving outer/hole winding.
///
/// # Errors
/// Returns cancellation, work-limit, allocation, closure, or clipping precision diagnostics.
fn svg_outline_path_data(
    outline: &toniator_geometry::CanonicalFilledOutline,
    join: &mut svg_join::SvgJoin<'_>,
) -> Result<String, RenderError> {
    let mut data = String::new();
    for contour in &outline.contours {
        join.curve_data(&mut data, &contour.segments, false)?;
    }
    Ok(data)
}
fn color_hex(color: &ColorValue) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        quantize_srgb(color.red),
        quantize_srgb(color.green),
        quantize_srgb(color.blue)
    )
}

fn compact_number(value: f64) -> String {
    let mut text = format!("{value:.6}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Keeps positive circle radii nonzero in SVG without changing other compact numeric attributes.
fn compact_circle_radius(radius: f64) -> String {
    let compact = compact_number(radius);
    if radius > 0.0 && compact == "0" {
        radius.to_string()
    } else {
        compact
    }
}

#[cfg(test)]
mod ton013_svg_circle_serialization_tests {
    use super::*;
    use toniator_domain::PatternMechanismId;
    use toniator_geometry::{
        FamilySiteId, FamilySiteProvenance, GuideInstanceId, GuideIntersectionProvenance, SiteId,
        SiteScope,
    };

    /// Builds a source-colored legacy circle while preserving its fixture enumeration identity.
    ///
    /// # Panics
    ///
    /// Panics when the small fixture ordinal cannot convert to a guide index or invalid circle
    /// fixture data is supplied.
    fn source_color_circle(radius: f64, ordinal: u64, paint: ColorValue) -> SourceColorCircle {
        SourceColorCircle {
            mark: CanonicalCircleMark::new(
                SiteId {
                    first_dimension_id: 1,
                    first_index: i64::try_from(ordinal).expect("fixture ordinal is small"),
                    second_dimension_id: 2,
                    second_index: i64::try_from(ordinal).expect("fixture ordinal is small"),
                },
                Point2::new(10.0 + ordinal as f64, 12.0),
                radius,
                SiteScope::Canvas,
                GuideIntersectionProvenance {
                    contributors: vec![
                        GuideInstanceId::new(toniator_domain::GuideDimensionId(1), 0),
                        GuideInstanceId::new(toniator_domain::GuideDimensionId(2), 0),
                    ],
                },
            )
            .expect("finite nonnegative source circle validates"),
            paint,
        }
    }

    /// Builds one canonical circle with a stable ordinal and caller-specified radius.
    fn canonical_circle(radius: f64, ordinal: usize) -> CanonicalMark {
        CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(77),
                ordinal,
            },
            center: Point2::new(10.0 + ordinal as f64, 12.0),
            radius,
            scope: SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: ordinal,
                accepted_ordinal: ordinal,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::EvenOdd,
        }
    }

    /// Builds the distinct paint sequence used to detect paint-index shifts after zero omission.
    fn indexed_paints() -> Vec<ColorValue> {
        [
            (1.0, 0.0, 0.0),
            (0.0, 1.0, 0.0),
            (0.0, 0.0, 1.0),
            (1.0, 1.0, 0.0),
            (0.0, 1.0, 1.0),
        ]
        .into_iter()
        .map(|(red, green, blue)| ColorValue {
            red,
            green,
            blue,
            alpha: 1.0,
        })
        .collect()
    }

    /// Writes one layer's first geometry using the same IDs and sampled paints as SVG export.
    ///
    /// # Panics
    ///
    /// Panics when a test fixture layer does not contain its required first output.
    fn svg_for_layer(layer: &RenderLayer) -> String {
        let mut svg = String::new();
        let output = &layer.outputs()[0];
        let canvas = CanvasSpec {
            width: 100.0,
            height: 100.0,
        };
        let mut join =
            svg_join::SvgJoin::new(&canvas, usize::MAX, &|| false).expect("fixture SVG limits");
        write_svg_geometry(
            &mut svg,
            output.geometry(),
            layer.channel_id.0,
            0,
            Some(layer),
            Some(output),
            &mut svg_source_alpha::Transfer::default(),
            &canvas,
            &mut join,
        )
        .expect("fixture SVG serialization");
        svg
    }

    /// Proves source-colored SVG omits only signed zero and retains every positive radius and index.
    ///
    /// # Panics
    ///
    /// Panics when zero circles serialize, tiny positives round to zero, or omission shifts paint or
    /// mark IDs away from their original enumerated positions.
    #[test]
    fn source_color_svg_omits_signed_zero_and_preserves_tiny_positive_circles() {
        let radii = [0.0, 1.25, -0.0, 1.0e-7, 4.0e-7];
        let paints = indexed_paints();
        let layer = RenderLayer::new_source_color(
            ChannelId(9),
            true,
            1.0,
            radii
                .into_iter()
                .enumerate()
                .map(|(index, radius)| {
                    source_color_circle(radius, index as u64, paints[index].clone())
                })
                .collect(),
        )
        .expect("source-colored circle layer validates");

        let circles = svg_for_layer(&layer)
            .lines()
            .filter(|line| line.starts_with("<circle"))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(circles.len(), 3);
        assert!(circles[0].contains("id=\"channel-9-output-0-mark-1\""));
        assert!(circles[0].contains("r=\"1.25\""));
        assert!(circles[0].contains("fill=\"#00ff00\""));
        assert!(circles[1].contains("id=\"channel-9-output-0-mark-3\""));
        assert!(circles[1].contains("r=\"0.0000001\""));
        assert!(circles[1].contains("fill=\"#ffff00\""));
        assert!(circles[2].contains("id=\"channel-9-output-0-mark-4\""));
        assert!(circles[2].contains("r=\"0.0000004\""));
        assert!(circles[2].contains("fill=\"#00ffff\""));
    }

    /// Proves canonical SVG omits only signed zero and retains every positive radius and index.
    ///
    /// # Panics
    ///
    /// Panics when zero circles serialize, tiny positives round to zero, or omission shifts paint or
    /// mark IDs away from their original enumerated positions.
    #[test]
    fn canonical_svg_omits_signed_zero_and_preserves_tiny_positive_circles() {
        let radii = [0.0, 1.25, -0.0, 1.0e-7, 4.0e-7];
        let layer = RenderLayer::new_source_color_geometry(
            ChannelId(9),
            true,
            1.0,
            radii
                .into_iter()
                .enumerate()
                .map(|(index, radius)| canonical_circle(radius, index))
                .collect(),
            indexed_paints(),
        )
        .expect("canonical circle layer validates");

        let circles = svg_for_layer(&layer)
            .lines()
            .filter(|line| line.starts_with("<circle"))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(circles.len(), 3);
        assert!(circles[0].contains("id=\"channel-9-output-0-mark-1\""));
        assert!(circles[0].contains("r=\"1.25\""));
        assert!(circles[0].contains("fill=\"#00ff00\""));
        assert!(circles[1].contains("id=\"channel-9-output-0-mark-3\""));
        assert!(circles[1].contains("r=\"0.0000001\""));
        assert!(circles[1].contains("fill=\"#ffff00\""));
        assert!(circles[2].contains("id=\"channel-9-output-0-mark-4\""));
        assert!(circles[2].contains("r=\"0.0000004\""));
        assert!(circles[2].contains("fill=\"#00ffff\""));
    }
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod stage20e2_limit_tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;
    use toniator_domain::PatternMechanismId;
    use toniator_geometry::{
        CanonicalPathMark, CubicBezierSegment, CurvePath, CurveSegment, FamilySiteId,
        FamilySiteProvenance, PathClosure,
    };

    /// Proves omitted PNG backing follows only modeled output authority and preserves legacy transparency.
    #[test]
    fn omitted_png_background_follows_channel_model() {
        assert_eq!(
            RasterBackground::default_for_model(Some(HalftoneChannelModel::Rgb)),
            RasterBackground::OpaqueBlack
        );
        assert_eq!(
            RasterBackground::default_for_model(Some(HalftoneChannelModel::Cmyk)),
            RasterBackground::OpaqueWhite
        );
        assert_eq!(
            RasterBackground::default_for_model(Some(HalftoneChannelModel::SourceColorAlpha)),
            RasterBackground::Transparent
        );
        assert_eq!(
            RasterBackground::default_for_model(None),
            RasterBackground::Transparent
        );
    }

    /// Builds one truthful even-odd canonical path mark from exact closed construction geometry.
    fn path_mark(ordinal: usize, path: CurvePath) -> CanonicalMark {
        CanonicalMark::ClosedPath(
            CanonicalPathMark::new(
                FamilySiteId {
                    mechanism_id: PatternMechanismId(41),
                    ordinal,
                },
                path,
                toniator_geometry::SiteScope::Canvas,
                FamilySiteProvenance::Random {
                    candidate_ordinal: ordinal,
                    accepted_ordinal: ordinal,
                    exclusion_neighbor_ordinal: None,
                },
                CanonicalFillRule::EvenOdd,
            )
            .expect("focused canonical path fixture is finite and closed"),
        )
    }

    /// Builds a small unmodeled canonical scene so request-wide raster work is isolated.
    fn canonical_scene(marks: Vec<CanonicalMark>) -> RenderScene {
        RenderScene::new(
            CanvasSpec {
                width: 10.0,
                height: 10.0,
            },
            "stage-20e2-family".into(),
            "stage-20e2-realization".into(),
            vec![
                RenderLayer::new(
                    ChannelId(1),
                    true,
                    ColorValue {
                        red: 0.25,
                        green: 0.5,
                        blue: 0.75,
                        alpha: 1.0,
                    },
                    1.0,
                    GeometryOutput::CanonicalMarks(marks),
                )
                .expect("focused canonical layer validates"),
            ],
        )
        .expect("focused canonical scene validates")
    }

    /// Builds two deterministic premultiplied channel buffers for modeled pixel-stage tests.
    fn modeled_linear_layers() -> Vec<Vec<PremultipliedLinearPixel>> {
        let count = 64 * 64;
        let first = (0..count)
            .map(|index| {
                let alpha = 0.25 + f64::from((index % 5) as u8) * 0.05;
                PremultipliedLinearPixel {
                    red: alpha * 0.8,
                    green: alpha * 0.2,
                    blue: alpha * 0.1,
                    alpha,
                }
            })
            .collect();
        let second = (0..count)
            .map(|index| {
                let alpha = 0.15 + f64::from((index % 7) as u8) * 0.04;
                PremultipliedLinearPixel {
                    red: alpha * 0.1,
                    green: alpha * 0.6,
                    blue: alpha * 0.9,
                    alpha,
                }
            })
            .collect();
        vec![first, second]
    }

    /// Builds a probe that cancels only after execution enters a Rayon worker.
    fn worker_cancellation_probe(observed: &AtomicBool) -> impl Fn() -> bool + Sync + '_ {
        move || {
            let in_worker = rayon::current_thread_index().is_some();
            observed.fetch_or(in_worker, Ordering::Relaxed);
            in_worker
        }
    }

    /// Measures Euclidean distance to a finite flattened edge for the output-pixel witness.
    fn point_segment_distance(point: Point2, start: Point2, end: Point2) -> f64 {
        let dx = end.x - start.x;
        let dy = end.y - start.y;
        let length_squared = dx.mul_add(dx, dy * dy);
        if length_squared == 0.0 {
            return (point.x - start.x).hypot(point.y - start.y);
        }
        let parameter = (((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared)
            .clamp(0.0, 1.0);
        let projected = Point2::new(start.x + parameter * dx, start.y + parameter * dy);
        (point.x - projected.x).hypot(point.y - projected.y)
    }

    /// Fixes the exact nonzero shared flattened-edge default and rejects disabled raster work.
    #[test]
    fn flattened_edge_limit_default_and_zero_rejection_are_exact() {
        assert_eq!(
            RasterizationLimits::default().max_flattened_edges(),
            DEFAULT_MAX_FLATTENED_RASTER_EDGES
        );
        assert_eq!(
            RasterizationLimits::new(0).unwrap_err().path(),
            "raster.limits.flattened_edges"
        );
    }

    /// Proves one flattened-edge budget is shared across marks and accepts the exact boundary.
    #[test]
    fn request_wide_flattened_edge_limit_is_exact_across_marks() {
        let square = |offset: f64| {
            CurvePath::polyline(
                vec![
                    Point2::new(offset + 0.5, 1.0),
                    Point2::new(offset + 2.5, 1.0),
                    Point2::new(offset + 2.5, 3.0),
                    Point2::new(offset + 0.5, 3.0),
                ],
                PathClosure::Closed,
            )
            .expect("square fixture is closed")
        };
        let scene = canonical_scene(vec![path_mark(0, square(0.0)), path_mark(1, square(5.0))]);

        rasterize_cancellable(
            &scene,
            RasterBackground::Transparent,
            RasterizationLimits::new(8).expect("exact eight-edge limit is enabled"),
            &|| false,
        )
        .expect("two four-edge paths fit the exact request-wide limit");
        let error = rasterize_cancellable(
            &scene,
            RasterBackground::Transparent,
            RasterizationLimits::new(7).expect("seven-edge limit is enabled"),
            &|| false,
        )
        .expect_err("the second path must exhaust the shared request budget");
        assert_eq!(error.path(), "raster.limits.flattened_edges");
    }

    /// Proves observed preview rasterization reports primitives and parallel phases without changing pixels.
    #[test]
    fn preview_raster_progress_is_complete_and_pixel_neutral() {
        let square = CurvePath::polyline(
            vec![
                Point2::new(1.0, 1.0),
                Point2::new(4.0, 1.0),
                Point2::new(4.0, 4.0),
                Point2::new(1.0, 4.0),
            ],
            PathClosure::Closed,
        )
        .expect("square fixture is closed");
        let legacy = canonical_scene(vec![path_mark(0, square)]);
        let scene = RenderScene::new_modeled(
            legacy.canvas.clone(),
            "progress-family".into(),
            "progress-realization".into(),
            HalftoneChannelModel::Rgb,
            legacy.layers,
        )
        .expect("modeled progress scene validates");
        let target = PreviewRasterTarget::new(40, 40).expect("preview target is bounded");
        let expected =
            rasterize_preview_cancellable(&scene, target, RasterizationLimits::default(), &|| {
                false
            })
            .expect("ordinary preview rasterizes");
        let progress = std::sync::Mutex::new(Vec::new());
        let observed = rasterize_preview_cancellable_with_progress(
            &scene,
            target,
            RasterizationLimits::default(),
            &|| false,
            &|completed, total| progress.lock().unwrap().push((completed, total)),
        )
        .expect("observed preview rasterizes");
        assert_eq!(observed, expected);
        let progress = progress.into_inner().unwrap();
        assert_eq!(progress.len(), 4);
        assert!(progress.windows(2).all(|pair| pair[0].0 < pair[1].0));
        let &(completed, total) = progress.last().expect("progress completes");
        assert_eq!(completed, total);
    }

    /// Proves anisotropic target flattening stays within 1/64 output pixel and AA-off is binary.
    #[test]
    fn anisotropic_output_flattening_and_antialiasing_use_concrete_pixels() {
        let cubic = CubicBezierSegment::new(
            Point2::new(1.0, 2.0),
            Point2::new(2.0, 9.0),
            Point2::new(8.0, 9.0),
            Point2::new(1.0, 2.0),
        )
        .expect("cubic fixture is finite");
        let path = CurvePath::new(vec![CurveSegment::CubicBezier(cubic)], PathClosure::Closed)
            .expect("loop fixture is closed");
        let scene = canonical_scene(vec![path_mark(0, path.clone())]);
        let target = OutputRasterTarget::new(80, 20).expect("anisotropic output is bounded");
        let transform = CanonicalRasterTransform {
            scale_x: 8.0,
            scale_y: 2.0,
            offset_x: 0.0,
            offset_y: 0.0,
        };
        let mut work = RasterWork::new(
            RasterizationLimits::new(100_000).expect("focused edge budget is bounded"),
            RasterAntialiasing::On,
            &|| false,
        );
        let edges = flattened_path_edges(&path, transform, &mut work)
            .expect("anisotropic cubic flattens in output coordinates");
        for step in 0..=4_096 {
            let parameter = f64::from(step) / 4_096.0;
            let point = CurveSegment::CubicBezier(cubic)
                .point_at(parameter)
                .map(|point| transform.point(point))
                .expect("sampled exact cubic point remains finite");
            let distance = edges
                .iter()
                .map(|(start, end)| point_segment_distance(point, *start, *end))
                .fold(f64::INFINITY, f64::min);
            assert!(
                distance <= 1.0 / 64.0 + 1e-10,
                "flattened output error {distance} exceeded 1/64 pixel"
            );
        }

        let hard_edges = rasterize_output_cancellable(
            &scene,
            RasterBackground::Transparent,
            Some(target),
            RasterAntialiasing::Off,
            RasterizationLimits::new(100_000).expect("focused edge budget is bounded"),
            &|| false,
        )
        .expect("explicit anisotropic output rasterizes");
        assert!(
            hard_edges
                .pixels()
                .chunks_exact(4)
                .all(|pixel| matches!(pixel[3], 0 | 255)),
            "AA-off canonical paths use one center sample"
        );
        assert_eq!(
            rasterize_preview_cancellable(
                &scene,
                PreviewRasterTarget::new(40, 20).expect("preview target is bounded"),
                RasterizationLimits::new(100_000).expect("focused edge budget is bounded"),
                &|| false,
            )
            .expect("preview rerasterizes canonical geometry")
            .pixels()
            .len(),
            40 * 20 * 4
        );
    }

    /// Proves scanline winding coverage matches full-outline membership at every subpixel sample.
    #[test]
    /// # Panics
    /// Panics if finite fixture arithmetic fails or sampled and scanline winding observations differ.
    fn scanline_nonzero_coverage_preserves_exact_subpixel_membership() {
        let edges = vec![
            (Point2::new(1.0, 1.0), Point2::new(7.0, 2.0)),
            (Point2::new(7.0, 2.0), Point2::new(6.0, 7.0)),
            (Point2::new(6.0, 7.0), Point2::new(2.0, 6.0)),
            (Point2::new(2.0, 6.0), Point2::new(1.0, 1.0)),
        ];
        let is_cancelled = || false;
        let work = RasterWork::new(
            RasterizationLimits::new(100).expect("focused edge budget is nonzero"),
            RasterAntialiasing::On,
            &is_cancelled,
        );
        let mut covered = Vec::new();
        let mut crossings = Vec::with_capacity(edges.len());
        let mut uncertain = Vec::new();
        for row in 0..8 {
            accumulate_nonzero_scanline_coverage(
                &edges,
                row,
                0,
                8,
                SUBPIXEL_GRID,
                &mut covered,
                &mut crossings,
                &mut uncertain,
                &work,
            )
            .expect("finite scanline coverage succeeds");
            for x in 0..8 {
                let mut direct = 0_u16;
                for sub_y in 0..SUBPIXEL_GRID {
                    for sub_x in 0..SUBPIXEL_GRID {
                        let point = Point2::new(
                            f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(SUBPIXEL_GRID),
                            f64::from(row) + (f64::from(sub_y) + 0.5) / f64::from(SUBPIXEL_GRID),
                        );
                        direct += u16::from(
                            point_in_nonzero_outline(&edges, point, &work)
                                .expect("finite fixture winding"),
                        );
                    }
                }
                assert_eq!(
                    covered
                        .iter()
                        .find_map(|(covered_x, coverage)| (*covered_x == x).then_some(*coverage))
                        .unwrap_or(0),
                    direct
                );
            }
        }
    }

    /// Builds one explicitly oriented rectangular contour for nonzero-winding scanline fixtures.
    fn rectangle_outline(
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        clockwise: bool,
    ) -> Vec<(Point2, Point2)> {
        let points = if clockwise {
            vec![
                Point2::new(min_x, min_y),
                Point2::new(min_x, max_y),
                Point2::new(max_x, max_y),
                Point2::new(max_x, min_y),
                Point2::new(min_x, min_y),
            ]
        } else {
            vec![
                Point2::new(min_x, min_y),
                Point2::new(max_x, min_y),
                Point2::new(max_x, max_y),
                Point2::new(min_x, max_y),
                Point2::new(min_x, min_y),
            ]
        };
        points
            .windows(2)
            .map(|points| (points[0], points[1]))
            .collect()
    }

    /// Verifies row-active sparse coverage against the retained point-membership winding authority.
    ///
    /// The bounded input range is interpreted as final raster clipping only; direct membership
    /// always receives the complete unmodified outline. The returned test-only work counts expose
    /// edge-row traversal without affecting production pixels or identities.
    #[allow(clippy::too_many_arguments)]
    /// # Panics
    /// Panics if finite fixture arithmetic fails or sampled and scanline winding observations differ.
    fn assert_row_active_coverage_matches_point_membership(
        edges: &[(Point2, Point2)],
        min_row: u32,
        max_row: u32,
        min_x: u32,
        max_x: u32,
        samples: u32,
    ) -> ScanlineCoverageWork {
        let is_cancelled = || false;
        let work = RasterWork::new(
            RasterizationLimits::new(100_000).expect("focused edge budget is bounded"),
            if samples == 1 {
                RasterAntialiasing::Off
            } else {
                RasterAntialiasing::On
            },
            &is_cancelled,
        );
        let row_starts = outline_row_edge_starts(edges, min_row, max_row, &work)
            .expect("finite fixture schedules rows");
        let mut covered = Vec::new();
        let mut crossings = Vec::with_capacity(edges.len());
        let mut uncertain = Vec::new();
        let mut active_edges = Vec::with_capacity(row_starts.len());
        let mut active_edge_end_rows = Vec::with_capacity(row_starts.len());
        let mut next_row_start = 0_usize;
        let mut total_work = ScanlineCoverageWork::default();
        for row in min_row..max_row {
            advance_outline_edges_for_pixel_row(
                &row_starts,
                &mut next_row_start,
                row,
                &mut active_edges,
                &mut active_edge_end_rows,
            );
            let scanline_work = accumulate_nonzero_scanline_coverage(
                &active_edges,
                row,
                min_x,
                max_x,
                samples,
                &mut covered,
                &mut crossings,
                &mut uncertain,
                &work,
            )
            .expect("finite row coverage succeeds");
            total_work.visited_subpixel_samples = total_work
                .visited_subpixel_samples
                .saturating_add(scanline_work.visited_subpixel_samples);
            total_work.visited_active_edges = total_work
                .visited_active_edges
                .saturating_add(scanline_work.visited_active_edges);
            assert!(
                covered
                    .iter()
                    .all(|(covered_x, _)| *covered_x >= min_x && *covered_x < max_x),
                "sparse coverage remains final-raster clipped"
            );
            for x in min_x..max_x {
                let mut direct = 0_u16;
                for sub_y in 0..samples {
                    for sub_x in 0..samples {
                        let point = Point2::new(
                            f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(samples),
                            f64::from(row) + (f64::from(sub_y) + 0.5) / f64::from(samples),
                        );
                        direct += u16::from(
                            point_in_nonzero_outline(edges, point, &work)
                                .expect("finite fixture winding"),
                        );
                    }
                }
                assert_eq!(
                    covered
                        .iter()
                        .find_map(|(covered_x, coverage)| (*covered_x == x).then_some(*coverage))
                        .unwrap_or(0),
                    direct,
                    "row={row}, x={x}, samples={samples}"
                );
            }
        }
        total_work
    }

    /// Proves row-active coverage preserves disjoint, nested, coincident, binary-AA, and clipped
    /// nonzero-winding cases against the existing point-membership authority.
    #[test]
    fn row_active_scanlines_preserve_nonzero_winding_parity_at_boundary_cases() {
        let mut disjoint = rectangle_outline(1.0, 1.0, 3.0, 4.0, false);
        disjoint.extend(rectangle_outline(5.0, 1.0, 7.0, 4.0, false));
        assert_row_active_coverage_matches_point_membership(&disjoint, 0, 6, 0, 8, SUBPIXEL_GRID);

        let mut nested_same = rectangle_outline(1.0, 1.0, 7.0, 7.0, false);
        nested_same.extend(rectangle_outline(3.0, 3.0, 5.0, 5.0, false));
        assert_row_active_coverage_matches_point_membership(
            &nested_same,
            0,
            8,
            0,
            8,
            SUBPIXEL_GRID,
        );

        let mut nested_opposite = rectangle_outline(1.0, 1.0, 7.0, 7.0, false);
        nested_opposite.extend(rectangle_outline(3.0, 3.0, 5.0, 5.0, true));
        assert_row_active_coverage_matches_point_membership(
            &nested_opposite,
            0,
            8,
            0,
            8,
            SUBPIXEL_GRID,
        );

        let mut coincident_opposite = rectangle_outline(1.0, 1.0, 7.0, 7.0, false);
        coincident_opposite.extend(rectangle_outline(1.0, 1.0, 7.0, 7.0, true));
        assert_row_active_coverage_matches_point_membership(&coincident_opposite, 0, 8, 0, 8, 1);

        let mut clipped = rectangle_outline(-3.0, 1.0, 3.0, 5.0, false);
        clipped.extend(rectangle_outline(7.0, 1.0, 12.0, 5.0, false));
        assert_row_active_coverage_matches_point_membership(&clipped, 0, 6, 0, 10, 1);
    }

    /// Proves a rotated thin multi-contour outline performs active edge-row traversal rather than
    /// rescanning every flattened edge for every row while retaining exact sparse coverage.
    #[test]
    fn row_active_sweep_avoids_full_edge_scans_for_rotated_thin_multisegment_outline() {
        let mut edges = Vec::new();
        for band in 0..96_u32 {
            let y = f64::from(band * 4);
            edges.extend_from_slice(&[
                (Point2::new(0.0, y), Point2::new(2.0, y)),
                (Point2::new(2.0, y), Point2::new(62.0, y + 2.0)),
                (Point2::new(62.0, y + 2.0), Point2::new(60.0, y + 2.0)),
                (Point2::new(60.0, y + 2.0), Point2::new(0.0, y)),
            ]);
        }
        let work = assert_row_active_coverage_matches_point_membership(&edges, 0, 384, 0, 64, 1);
        let full_edge_scans = 384_usize * edges.len();
        assert!(
            work.visited_active_edges < full_edge_scans / 32,
            "row-active sweep visited {} of {full_edge_scans} full edge scans",
            work.visited_active_edges
        );
    }

    /// Proves a rotated thin outline visits only crossing-derived spans while retaining exact
    /// nonzero 8x8 coverage across its much wider axis-aligned raster bounding box.
    #[test]
    /// # Panics
    /// Panics if finite fixture arithmetic fails or sampled and scanline winding observations differ.
    fn rotated_thin_stroke_scanline_visits_only_active_crossing_spans() {
        let edges = vec![
            (Point2::new(0.0, 0.0), Point2::new(2.0, 0.0)),
            (Point2::new(2.0, 0.0), Point2::new(202.0, 200.0)),
            (Point2::new(202.0, 200.0), Point2::new(200.0, 200.0)),
            (Point2::new(200.0, 200.0), Point2::new(0.0, 0.0)),
        ];
        let is_cancelled = || false;
        let work = RasterWork::new(
            RasterizationLimits::new(1_000).expect("focused edge budget is nonzero"),
            RasterAntialiasing::On,
            &is_cancelled,
        );
        let mut covered = Vec::new();
        let mut crossings = Vec::with_capacity(edges.len());
        let mut uncertain = Vec::new();
        let scanline_work = accumulate_nonzero_scanline_coverage(
            &edges,
            100,
            0,
            202,
            SUBPIXEL_GRID,
            &mut covered,
            &mut crossings,
            &mut uncertain,
            &work,
        )
        .expect("finite diagonal outline scanline succeeds");

        for x in 0..202 {
            let mut direct = 0_u16;
            for sub_y in 0..SUBPIXEL_GRID {
                for sub_x in 0..SUBPIXEL_GRID {
                    let point = Point2::new(
                        f64::from(x) + (f64::from(sub_x) + 0.5) / f64::from(SUBPIXEL_GRID),
                        100.0 + (f64::from(sub_y) + 0.5) / f64::from(SUBPIXEL_GRID),
                    );
                    direct += u16::from(
                        point_in_nonzero_outline(&edges, point, &work)
                            .expect("finite fixture winding"),
                    );
                }
            }
            assert_eq!(
                covered
                    .iter()
                    .find_map(|(covered_x, coverage)| (*covered_x == x).then_some(*coverage))
                    .unwrap_or(0),
                direct,
                "x={x}"
            );
        }
        let full_aabb_subpixel_tests = 202_usize
            * usize::try_from(SUBPIXEL_GRID).expect("fixed grid fits usize")
            * usize::try_from(SUBPIXEL_GRID).expect("fixed grid fits usize");
        assert!(
            scanline_work.visited_subpixel_samples < full_aabb_subpixel_tests / 10,
            "rotated thin stroke visited {} of {full_aabb_subpixel_tests} full-AABB samples",
            scanline_work.visited_subpixel_samples
        );
    }

    /// Proves complete cubic construction bits affect scene identity while SVG retains one editable
    /// closed path, explicit even-odd fill, and the existing final-canvas clip authority.
    ///
    /// # Panics
    /// Panics if fixture construction, serialization, artifact I/O, or the asserted consumer behavior fails.
    #[test]
    fn canonical_cubic_identity_and_structural_svg_are_complete() {
        let cubic_path = |control_y: f64| {
            CurvePath::new(
                vec![CurveSegment::CubicBezier(
                    CubicBezierSegment::new(
                        Point2::new(1.0, 1.0),
                        Point2::new(2.0, control_y),
                        Point2::new(8.0, 9.0),
                        Point2::new(1.0, 1.0),
                    )
                    .expect("cubic identity fixture is finite"),
                )],
                PathClosure::Closed,
            )
            .expect("cubic identity fixture is explicitly closed")
        };
        let first = canonical_scene(vec![path_mark(0, cubic_path(8.0))]);
        let second = canonical_scene(vec![path_mark(0, cubic_path(8.5))]);
        assert_eq!(
            first.identity().family_fingerprint(),
            second.identity().family_fingerprint()
        );
        assert_eq!(
            first.identity().realization_fingerprint(),
            second.identity().realization_fingerprint()
        );
        assert_ne!(
            first.identity().scene_fingerprint(),
            second.identity().scene_fingerprint(),
            "one cubic control-point bit change must invalidate canonical scene identity"
        );
        let svg = write_svg(&first).expect("SVG serialization");
        assert_eq!(svg.matches("<clipPath ").count(), 1);
        assert_eq!(svg.matches("<path ").count(), 1);
        assert!(svg.contains(" C "));
        assert!(svg.contains("fill-rule=\"evenodd\""));
        assert!(svg.contains("clip-path=\"url(#canvas-clip)\""));
    }

    /// Proves cancellation interrupts subdivision/edge/pixel work and canonical ellipse sampling.
    #[test]
    fn canonical_raster_work_observes_cancellation_without_a_surface() {
        let cubic = CubicBezierSegment::new(
            Point2::new(1.0, 1.0),
            Point2::new(1.0, 9.0),
            Point2::new(9.0, 9.0),
            Point2::new(1.0, 1.0),
        )
        .expect("cubic fixture is finite");
        let path_scene = canonical_scene(vec![path_mark(
            0,
            CurvePath::new(vec![CurveSegment::CubicBezier(cubic)], PathClosure::Closed)
                .expect("loop fixture is closed"),
        )]);
        let polls = AtomicU32::new(0);
        let error = rasterize_output_cancellable(
            &path_scene,
            RasterBackground::Transparent,
            Some(OutputRasterTarget::new(80, 80).expect("output target is bounded")),
            RasterAntialiasing::On,
            RasterizationLimits::new(100_000).expect("focused edge budget is bounded"),
            &|| {
                let next = polls.fetch_add(1, Ordering::Relaxed) + 1;
                next > 64
            },
        )
        .expect_err("path raster work must stop when the probe cancels");
        assert_eq!(error.path(), "evaluation.cancelled");

        let circle = CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(41),
                ordinal: 0,
            },
            center: Point2::new(5.0, 5.0),
            radius: 4.5,
            scope: toniator_geometry::SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: 0,
                accepted_ordinal: 0,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::EvenOdd,
        };
        let circle_scene = canonical_scene(vec![circle]);
        let polls = AtomicU32::new(0);
        let error = rasterize_cancellable(
            &circle_scene,
            RasterBackground::Transparent,
            RasterizationLimits::default(),
            &|| {
                let next = polls.fetch_add(1, Ordering::Relaxed) + 1;
                next > 8
            },
        )
        .expect_err("canonical ellipse sampling must stop when the probe cancels");
        assert_eq!(error.path(), "evaluation.cancelled");
    }

    /// Proves indexed pixel composition and quantization preserve exact native RGBA bytes.
    #[test]
    fn parallel_raster_output_matches_single_worker_bytes() {
        let scene = canonical_scene(vec![CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(41),
                ordinal: 0,
            },
            center: Point2::new(5.0, 5.0),
            radius: 4.5,
            scope: toniator_geometry::SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: 0,
                accepted_ordinal: 0,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::EvenOdd,
        }]);
        let run = || {
            rasterize_output_cancellable(
                &scene,
                RasterBackground::Transparent,
                Some(OutputRasterTarget::new(160, 160).expect("target is bounded")),
                RasterAntialiasing::On,
                RasterizationLimits::default(),
                &|| false,
            )
            .expect("rasterization completes")
        };
        let one = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("one-worker pool builds")
            .install(run);
        let many = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .expect("four-worker pool builds")
            .install(run);
        assert_eq!(one, many);
        assert_eq!(one.pixels(), many.pixels());
    }

    /// Proves modeled CMYK/source-alpha composition, backgrounds, and quantization are byte exact.
    #[test]
    fn modeled_pixel_stages_match_one_worker_for_transparent_and_opaque_outputs() {
        let layers = modeled_linear_layers();
        for model in [
            HalftoneChannelModel::Cmyk,
            HalftoneChannelModel::SourceColorAlpha,
        ] {
            for background in [RasterBackground::Transparent, RasterBackground::OpaqueWhite] {
                let run = || {
                    let mut pixels = compose_model(model, &layers, &|| false)
                        .expect("modeled composition completes");
                    apply_background(&mut pixels, background, &|| false)
                        .expect("background composition completes");
                    pixels_from_linear(64, 64, pixels, &|| false)
                        .expect("modeled quantization completes")
                };
                let one = rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .build()
                    .unwrap()
                    .install(run);
                let many = rayon::ThreadPoolBuilder::new()
                    .num_threads(4)
                    .build()
                    .unwrap()
                    .install(run);
                assert_eq!(one, many);
                assert_eq!(one.pixels(), many.pixels());
            }
        }
    }

    /// Proves the streaming accumulator preserves the former per-pixel modeled equations byte-for-byte.
    ///
    /// # Panics
    ///
    /// Panics when a modeled RGB, CMYK, or source-over layer order changes its
    /// transparent final raster bytes.
    #[test]
    fn streaming_modeled_composition_matches_reference_layer_equations() {
        let layers = modeled_linear_layers();
        let count = layers[0].len();
        for model in [
            HalftoneChannelModel::Rgb,
            HalftoneChannelModel::Cmyk,
            HalftoneChannelModel::SourceColorAlpha,
        ] {
            let expected = (0..count)
                .map(|index| match model {
                    HalftoneChannelModel::Rgb => {
                        let mut pixel = background_pixel(RasterBackground::Transparent);
                        for layer in &layers {
                            let source = layer[index];
                            pixel.red = (pixel.red + source.red).clamp(0.0, 1.0);
                            pixel.green = (pixel.green + source.green).clamp(0.0, 1.0);
                            pixel.blue = (pixel.blue + source.blue).clamp(0.0, 1.0);
                            pixel.alpha = (pixel.alpha + source.alpha).clamp(0.0, 1.0);
                        }
                        pixel
                    }
                    HalftoneChannelModel::Cmyk => {
                        let mut transmittance = [1.0; 3];
                        let mut uncovered = 1.0;
                        for layer in &layers {
                            let source = layer[index];
                            if source.alpha > 0.0 {
                                let straight = [
                                    source.red / source.alpha,
                                    source.green / source.alpha,
                                    source.blue / source.alpha,
                                ];
                                for component in 0..3 {
                                    transmittance[component] *=
                                        1.0 - source.alpha * (1.0 - straight[component]);
                                }
                                uncovered *= 1.0 - source.alpha;
                            }
                        }
                        let alpha = (1.0 - uncovered).clamp(0.0, 1.0);
                        PremultipliedLinearPixel {
                            red: boundary_clamp(transmittance[0] - (1.0 - alpha)),
                            green: boundary_clamp(transmittance[1] - (1.0 - alpha)),
                            blue: boundary_clamp(transmittance[2] - (1.0 - alpha)),
                            alpha,
                        }
                    }
                    HalftoneChannelModel::SourceColorAlpha => {
                        let mut pixel = background_pixel(RasterBackground::Transparent);
                        for layer in &layers {
                            source_over(&mut pixel, layer[index]);
                        }
                        pixel
                    }
                })
                .collect::<Vec<_>>();
            let actual = compose_model(model, &layers, &|| false)
                .expect("streaming modeled composition completes");
            let expected_surface = pixels_from_linear(64, 64, expected, &|| false)
                .expect("reference composition quantizes");
            let actual_surface = pixels_from_linear(64, 64, actual, &|| false)
                .expect("streaming composition quantizes");
            assert_eq!(actual_surface.pixels(), expected_surface.pixels());
        }
    }

    /// Proves checked raster allocation helpers retain valid sizes and report impossible dimensions safely.
    ///
    /// # Panics
    ///
    /// Panics when a small valid buffer cannot be allocated through the
    /// fallible path or an overflowing surface bypasses `raster.buffer.addressability`.
    #[test]
    fn raster_allocation_helpers_are_checked_and_fallible() {
        assert_eq!(raster_pixel_count(2, 3).expect("small pixel count"), 6);
        assert_eq!(raster_byte_count(2, 3).expect("small byte count"), 24);
        assert_eq!(
            allocate_raster_bytes(2, 3)
                .expect("small byte allocation")
                .len(),
            24
        );
        let error = RasterSurface::new(u32::MAX, u32::MAX, Vec::new())
            .expect_err("overflowing dimensions do not attempt allocation");
        assert_eq!(error.path(), "raster.buffer.addressability");
    }

    /// Proves cancellation can be isolated inside composition, background, and quantization workers.
    #[test]
    fn parallel_pixel_stages_cancel_before_publication() {
        let layers = modeled_linear_layers();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        let composition_observed = AtomicBool::new(false);
        let composition_error = pool
            .install(|| {
                compose_model(
                    HalftoneChannelModel::SourceColorAlpha,
                    &layers,
                    &worker_cancellation_probe(&composition_observed),
                )
            })
            .expect_err("composition cancellation publishes no pixel buffer");
        assert!(composition_observed.load(Ordering::Relaxed));
        assert_eq!(composition_error.path(), "evaluation.cancelled");

        let background_observed = AtomicBool::new(false);
        let mut background_pixels = layers[0].clone();
        let background_error = pool
            .install(|| {
                apply_background(
                    &mut background_pixels,
                    RasterBackground::OpaqueWhite,
                    &worker_cancellation_probe(&background_observed),
                )
            })
            .expect_err("background cancellation publishes no final buffer");
        assert!(background_observed.load(Ordering::Relaxed));
        assert_eq!(background_error.path(), "evaluation.cancelled");

        let quantization_observed = AtomicBool::new(false);
        let quantization_error = pool
            .install(|| {
                pixels_from_linear(
                    64,
                    64,
                    layers[0].clone(),
                    &worker_cancellation_probe(&quantization_observed),
                )
            })
            .expect_err("quantization cancellation publishes no surface");
        assert!(quantization_observed.load(Ordering::Relaxed));
        assert_eq!(quantization_error.path(), "evaluation.cancelled");
    }

    /// Accepts a tiny cubic at large finite coordinates through the control-polygon tolerance fast path.
    #[test]
    fn flatten_cubic_avoids_numeric_failure_for_tiny_large_coordinate_control_polygon() {
        let a = Point2::new(1.0e12, -1.0e12);
        let b = Point2::new(1.0e12 + 0.001, -1.0e12 + 0.001);
        let c = Point2::new(1.0e12 + 0.002, -1.0e12 + 0.001);
        let d = Point2::new(1.0e12 + 0.003, -1.0e12);
        let mut points = vec![a];
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        flatten_cubic(a, b, c, d, 0, &mut points, &mut work)
            .expect("tiny control polygon flattens without numeric subdivision");
        assert_eq!(points, vec![a, d]);
    }
}

#[cfg(test)]
mod preview_buffer_diagnostic_tests {
    use super::*;
    /// Distinguishes impossible layouts from an injected refusal at the actual buffer reserve boundary.
    /// # Panics
    /// Panics if allocator causes alias addressability or successful pixel initialization changes.
    #[test]
    fn actual_reserve_and_addressability_are_distinct() {
        assert_eq!(
            reserve_raster_buffer::<PremultipliedLinearPixel>(isize::MAX as usize)
                .unwrap_err()
                .path(),
            "raster.buffer.addressability"
        );
        FAIL_PREVIEW_BUFFER_RESERVATION.with(|flag| flag.set(true));
        assert_eq!(
            allocate_raster_bytes(2, 3).unwrap_err().path(),
            "raster.buffer.allocation"
        );
        assert_eq!(allocate_raster_bytes(2, 3).unwrap(), vec![0; 24]);
    }
}

#[cfg(test)]
mod sampled_finite_tests {
    use super::*;
    /// Computes independent mature winding on ordinary safe-domain dyadic fixtures.
    fn direct(edges: &[(Point2, Point2)], point: Point2) -> bool {
        let mut winding = 0;
        for &(a, b) in edges {
            let sign = robust::orient2d(
                robust::Coord { x: a.x, y: a.y },
                robust::Coord { x: b.x, y: b.y },
                robust::Coord {
                    x: point.x,
                    y: point.y,
                },
            );
            if a.y <= point.y && b.y > point.y && sign > 0.0 {
                winding += 1;
            } else if a.y > point.y && b.y <= point.y && sign < 0.0 {
                winding -= 1;
            }
        }
        winding != 0
    }
    /// Builds exact dyadic closed paths without flattening or changing contour order.
    fn edges(points: &[(f64, f64)]) -> Vec<(Point2, Point2)> {
        points
            .windows(2)
            .map(|p| (Point2::new(p[0].0, p[0].1), Point2::new(p[1].0, p[1].1)))
            .collect()
    }
    /// Proves sampled stroke construction agrees with an independent robust oracle atS1 and privateS8.
    /// Holes, shared vertices, self-crossings, reversals and exact boundary ties retain half-open rules.
    /// # Panics
    /// Panics on any per-pixel count mismatch or malformed bounded scratch result.
    #[test]
    fn scanline_intervals_match_direct_s1_and_s8() {
        let fixtures = [
            vec![
                (0., 0.),
                (8., 0.),
                (8., 8.),
                (0., 8.),
                (0., 0.),
                (2., 2.),
                (2., 6.),
                (6., 6.),
                (6., 2.),
                (2., 2.),
                (0., 0.),
            ],
            vec![(0., 0.), (8., 8.), (0., 8.), (8., 0.), (0., 0.)],
            vec![
                (0., 0.),
                (4., 0.),
                (4., 4.),
                (0., 4.),
                (0., 0.),
                (4., 4.),
                (8., 4.),
                (8., 8.),
                (4., 8.),
                (4., 4.),
                (0., 0.),
            ],
        ];
        let work = RasterWork::new(
            RasterizationLimits::new(100)
                .unwrap()
                .with_max_boolean_operations(0),
            RasterAntialiasing::Off,
            &|| false,
        );
        for points in fixtures {
            for reverse in [false, true] {
                let mut e = edges(&points);
                if reverse {
                    e = e.into_iter().rev().map(|(a, b)| (b, a)).collect();
                }
                for samples in [1, SUBPIXEL_GRID] {
                    let mut covered = Vec::new();
                    let mut crossings = Vec::new();
                    let mut uncertain = Vec::new();
                    for row in 0..8 {
                        accumulate_nonzero_scanline_coverage(
                            &e,
                            row,
                            0,
                            8,
                            samples,
                            &mut covered,
                            &mut crossings,
                            &mut uncertain,
                            &work,
                        )
                        .unwrap();
                        for x in 0..8 {
                            let mut expected = 0;
                            for sy in 0..samples {
                                for sx in 0..samples {
                                    expected += u16::from(direct(
                                        &e,
                                        Point2::new(
                                            f64::from(x)
                                                + (f64::from(sx) + 0.5) / f64::from(samples),
                                            f64::from(row)
                                                + (f64::from(sy) + 0.5) / f64::from(samples),
                                        ),
                                    ));
                                }
                            }
                            let actual = covered
                                .iter()
                                .find(|(px, _)| *px == x)
                                .map_or(0, |(_, n)| *n);
                            assert_eq!(
                                actual, expected,
                                "row{row} x{x} grid{samples} reverse{reverse}"
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(work.remaining_boolean_operations, 0);
        assert_eq!(work.remaining_edges, 100);
    }

    /// Proves duplicate closed crossing enclosures merge and each uncertain sample is classified once.
    /// # Panics
    /// Panics on dense fallback, duplicate paint or a deviation from direct robust sample membership.
    #[test]
    fn ordinary_diagonal_fallback_is_sparse_and_merged() {
        let mut e = edges(&[(0., 0.), (8., 8.), (8., 0.), (0., 0.)]);
        e.extend(e.clone());
        let work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::Off,
            &|| false,
        );
        for samples in [1, SUBPIXEL_GRID] {
            let mut covered = Vec::new();
            let mut crossings = Vec::new();
            let mut uncertain = Vec::new();
            for row in 0..8 {
                let statistics = accumulate_nonzero_scanline_coverage(
                    &e,
                    row,
                    0,
                    8,
                    samples,
                    &mut covered,
                    &mut crossings,
                    &mut uncertain,
                    &work,
                )
                .unwrap();
                assert_eq!(
                    statistics.uncertain_samples, samples as usize,
                    "duplicate contours must not duplicate fallback"
                );
                assert!(
                    covered
                        .iter()
                        .all(|(_, n)| *n <= u16::try_from(samples * samples).unwrap())
                );
            }
        }
    }

    /// Preserves authored-zero emptiness and rejects positive underflow before another axis can hide it.
    /// # Panics
    /// Panics if a positive mapped-zero radius bypasses invalid mapping or exact-zero semantics change.
    #[test]
    fn mapped_ellipse_zero_authority_and_exact_boundary_controls() {
        let transform = CanonicalRasterTransform {
            scale_x: 5e-201,
            scale_y: 4.0,
            offset_x: 0.0,
            offset_y: 0.0,
        };
        let point = Point2::new(1e200, 1e308);
        assert!(
            mapped_sampled_ellipse(point, 0.0, transform)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            mapped_sampled_ellipse(point, 1e-200, transform)
                .unwrap_err()
                .path(),
            "raster.sample.numeric"
        );
        let circle = mapped_sampled_ellipse(
            Point2::new(0.5, 0.5),
            1.0,
            CanonicalRasterTransform::native(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            ellipse_coverage(circle, 1, 0, RasterAntialiasing::Off, None).unwrap(),
            1.0
        );
        let tiny = mapped_sampled_ellipse(
            Point2::new(0., 0.),
            1e-200,
            CanonicalRasterTransform::native(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            ellipse_coverage(tiny, 0, 0, RasterAntialiasing::Off, None).unwrap(),
            0.0
        );
    }
}
