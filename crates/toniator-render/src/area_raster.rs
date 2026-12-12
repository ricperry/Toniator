//! Output-pixel area coverage for canonical AA-on geometry and opaque same-paint unions.

use super::*;
#[path = "area_coverage_depth.rs"]
mod coverage_depth;
#[path = "area_union_partition.rs"]
mod union_partition;
use crate::GeometryOutputPart;
pub(super) use coverage_depth::{svg_circle_levels, svg_levels};
use i_overlay::{
    core::checked::{CheckedOverlayControl, CheckedOverlayError, CheckedSplitRegion},
    core::{
        fill_rule::FillRule,
        overlay::ShapeType,
        overlay_rule::OverlayRule,
        solver::{Precision, Solver},
    },
    float::overlay::{FloatOverlay, OverlayOptions},
    i_float::{adapter::FloatPointAdapter, float::rect::FloatRect},
};

type AreaPoint = [f64; 2];
type AreaContour = Vec<AreaPoint>;
type AreaShape = Vec<AreaContour>;
type AreaShapes = Vec<AreaShape>;
const AREA_BOOLEAN_SCALE: f64 = 1.0e12;
const MIN_CIRCLE_SIDES: usize = 40;
/// Unit vertices reused by circles that satisfy the sagitta bound at the minimum side count.
/// Larger tessellations use the same angular expression at their own resolved side count.
static UNIT_CIRCLE: std::sync::LazyLock<[[f64; 2]; MIN_CIRCLE_SIDES]> =
    std::sync::LazyLock::new(|| {
        std::array::from_fn(|index| circle_direction(index, MIN_CIRCLE_SIDES))
    });

/// Computes one unit vertex in increasing angular order for a positive resolved tessellation.
fn circle_direction(index: usize, sides: usize) -> [f64; 2] {
    let theta = std::f64::consts::TAU * index as f64 / sides as f64;
    [theta.cos(), theta.sin()]
}
// Less than one millionth of one output pixel across an entire layer.
const MAX_OMITTED_PIXEL_AREA: f64 = 1.0e-6;
const AREA_GRID_DISPLACEMENT: f64 = 2.0 / AREA_BOOLEAN_SCALE;

/// One typed primitive before its fill rule is normalized on the checked shared grid.
struct RawAreaPrimitive {
    shape: AreaShape,
    fill_rule: FillRule,
    omitted_area_bound: f64,
    /// Already incurred local curve recovery error, charged even when the shape stays healthy.
    incurred_area_error_bound: f64,
}

/// Tracks conservative absolute fill error below representable output-pixel geometry.
#[derive(Default)]
pub(super) struct AreaOmissionBudget(
    AreaSum,
    f64,
    Option<AreaFailureKind>,
    Option<AreaDebtLedger>,
);

/// Identifies only a finite checked split certificate that exceeds the cumulative layer budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AreaFailureKind {
    SplitCertificateBudget,
    FinalSplitCertificateBudget,
}

impl AreaOmissionBudget {
    /// Charges a conservative area bound across all primitives in one eager layer, or retains its
    /// original-order event for later whole-region replay on the opt-in uncertified root path.
    ///
    /// # Errors
    /// Rejects nonfinite debt, eager cumulative visible error, or retained-event allocation failure.
    fn record(&mut self, bound: f64) -> Result<(), RenderError> {
        if !bound.is_finite() || bound < 0.0 {
            return Err(area_error(
                "raster.area.precision",
                "omitted area bound is not finite",
            ));
        }
        if let Some(ledger) = &mut self.3 {
            return ledger.push(AreaDebt::Regular(bound));
        }
        self.0.add(bound);
        if self.total_bound() > MAX_OMITTED_PIXEL_AREA {
            return Err(area_error(
                "raster.area.precision",
                "geometry exceeds the absolute fill approximation budget",
            ));
        }
        Ok(())
    }

    /// Records a checked split certificate and preserves its private origin for one exact retry.
    /// Other precision failures never acquire this marker; no public diagnostic text is inspected.
    /// # Errors
    /// Returns the unchanged eager omission diagnostic or deferred numeric/allocation failure.
    fn record_split_certificate(&mut self, bound: f64) -> Result<(), RenderError> {
        if let Some(ledger) = &mut self.3 {
            validate_deferred_bound(bound)?;
            return ledger.push(AreaDebt::Split(bound));
        }
        let result = self.record(bound);
        if result.is_err()
            && bound.is_finite()
            && bound >= 0.0
            && self.total_bound().is_finite()
            && self.total_bound() > MAX_OMITTED_PIXEL_AREA
        {
            self.2 = Some(AreaFailureKind::SplitCertificateBudget);
        }
        result
    }

    /// Marks only final Boolean split-budget failures as eligible for the finer integer attempt.
    /// Earlier debt remains in the same ledger; normalization never gains this typed authority.
    /// # Errors
    /// Returns the original split-budget, numeric or allocation diagnostic.
    fn record_final_split_certificate(&mut self, bound: f64) -> Result<(), RenderError> {
        let result = self.record_split_certificate(bound);
        if self.2 == Some(AreaFailureKind::SplitCertificateBudget) && bound > MAX_OMITTED_PIXEL_AREA
        {
            self.2 = Some(AreaFailureKind::FinalSplitCertificateBudget);
        }
        result
    }

    /// Charges already incurred local recovery error once with upward positive accumulation.
    /// Zero debt leaves eager compensated accounting unchanged; retained roots collect the event
    /// after its independent local bound check, without cumulative certification yet.
    /// # Errors
    /// Rejects nonfinite/negative/local over-budget debt, eager cumulative error or allocation refusal.
    fn record_incurred(&mut self, bound: f64) -> Result<(), RenderError> {
        if let Some(ledger) = &mut self.3 {
            // Preserve the independent local bound check, but defer cumulative replay.
            area_error_bound_sum(0.0, bound)?;
            return ledger.push(AreaDebt::Incurred(bound));
        }
        self.1 = area_error_bound_sum(self.1, bound)?;
        if self.total_bound() > MAX_OMITTED_PIXEL_AREA {
            return Err(area_error(
                "raster.area.precision",
                "geometry exceeds the absolute fill approximation budget",
            ));
        }
        Ok(())
    }

    /// Returns the original bound at zero recovery debt and an upward combined bound otherwise.
    fn total_bound(&self) -> f64 {
        if self.1 == 0.0 {
            self.0.value()
        } else {
            (self.0.value().next_up() + self.1).next_up()
        }
    }
}

/// One original-order layer charge; only proven normalization or final split support can be invisible.
#[derive(Clone, Debug)]
pub(super) enum AreaDebt {
    Regular(f64),
    Incurred(f64),
    Split(f64),
    SpatialSplit {
        bound: f64,
        regions: Vec<AreaSplitRegion>,
        full_clip: [f64; 4],
    },
    Normalization {
        bound: f64,
        boxes: Option<[[f64; 4]; 2]>,
    },
}

/// One exact bucket sum and an outward enclosure of every accepted triangle through final readback.
#[derive(Clone, Debug)]
pub(super) struct AreaSplitRegion {
    doubled_area: u128,
    bounds: [f64; 4],
    /// Actual accepted integer grid; all regions in one event share this exact scale.
    scale: f64,
}

/// Converts an exact nonzero doubled-grid area upward once, preserving the global certificate policy.
#[cfg(test)]
fn area_split_bound(doubled_area: u128) -> f64 {
    area_split_bound_at_scale(doubled_area, AREA_BOOLEAN_SCALE)
}

/// Converts one exact accepted-grid certificate upward without changing its absolute area budget.
fn area_split_bound_at_scale(doubled_area: u128, scale: f64) -> f64 {
    if doubled_area == 0 {
        return 0.0;
    }
    let numerator = (doubled_area as f64).next_up();
    let denominator = (2.0 * scale * scale).next_down();
    (numerator / denominator).next_up()
}

/// Selects full bucket charges against one undivided sampled region, never against individual tiles.
/// Missing/invalid visibility or support and whole-canvas queries retain the original global charge.
/// Pointwise Boolean
/// fill changes remain inside the union of exact split triangles; each stored box encloses that
/// support after the final integer-to-float readback. Touching buckets retain their complete area.
/// # Errors
/// Returns cancellation during the bounded scan; arithmetic uncertainty retains the global bound.
fn area_spatial_split_bound(
    global: f64,
    regions: &[AreaSplitRegion],
    visible: [f64; 4],
    full_clip: [f64; 4],
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    work.check()?;
    if regions.is_empty()
        || !visible.iter().all(|v| v.is_finite())
        || visible[0] >= visible[2]
        || visible[1] >= visible[3]
    {
        return Ok(global);
    }
    if !full_clip.iter().all(|v| v.is_finite())
        || full_clip[0] >= full_clip[2]
        || full_clip[1] >= full_clip[3]
        || (visible[0] <= full_clip[0]
            && visible[1] <= full_clip[1]
            && visible[2] >= full_clip[2]
            && visible[3] >= full_clip[3])
    {
        return Ok(global);
    }
    let scale = regions[0].scale;
    if !scale.is_finite() || scale < AREA_BOOLEAN_SCALE {
        return Ok(global);
    }
    let mut selected = 0_u128;
    for (index, region) in regions.iter().enumerate() {
        if index & 1023 == 0 {
            work.check()?;
        }
        let b = region.bounds;
        if region.scale != scale || !b.iter().all(|v| v.is_finite()) || b[0] > b[2] || b[1] > b[3] {
            return Ok(global);
        }
        if !(b[2] < visible[0] || b[0] > visible[2] || b[3] < visible[1] || b[1] > visible[3]) {
            let Some(sum) = selected.checked_add(region.doubled_area) else {
                return Ok(global);
            };
            selected = sum;
        }
    }
    Ok(area_split_bound_at_scale(selected, scale).min(global))
}

/// Retains all charges independently of paints, including empty accepted geometry.
#[derive(Default, Debug)]
pub(super) struct AreaDebtLedger {
    pub(super) events: Vec<AreaDebt>,
}

/// Carries the original diagnostic and private retry eligibility from exact ordered replay.
pub(super) struct AreaDebtFailure {
    pub(super) error: RenderError,
    pub(super) split_budget: bool,
    pub(super) final_split_budget: bool,
}

impl AreaDebtLedger {
    /// Includes nested spatial proof capacity in retained-root memory observations.
    /// # Errors
    /// Rejects capacity arithmetic overflow instead of hiding proof storage from admission.
    pub(super) fn storage_bytes(&self) -> Result<usize, RenderError> {
        self.events
            .iter()
            .fold(
                self.events
                    .capacity()
                    .checked_mul(std::mem::size_of::<AreaDebt>()),
                |total, event| {
                    let extra = match event {
                        AreaDebt::SpatialSplit { regions, .. } => regions
                            .capacity()
                            .checked_mul(std::mem::size_of::<AreaSplitRegion>()),
                        _ => Some(0),
                    };
                    total.and_then(|total| extra.and_then(|extra| total.checked_add(extra)))
                },
            )
            .ok_or(area_error(
                "raster.allocation",
                "area debt capacity overflows",
            ))
    }

    /// Appends one finite charge fallibly without certifying an output or dropping geometry.
    /// # Errors
    /// Returns allocation refusal; independent numeric checks occur before insertion.
    fn push(&mut self, event: AreaDebt) -> Result<(), RenderError> {
        self.events
            .try_reserve(1)
            .map_err(|_| area_error("raster.allocation", "area debt allocation failed"))?;
        self.events.push(event);
        Ok(())
    }

    /// Replays one complete sampled region in original order under the unchanged layer budget.
    /// Strictly disjoint complete-fill boxes waive normalization; exact final-split boxes can
    /// exclude only their own invisible area in partial views. Whole-canvas queries stay scalar.
    /// Touching, unknown or invalid regions charge fully; no tile can reset this authority.
    /// # Errors
    /// Returns the first original debt/cancellation diagnostic and its typed retry origin.
    pub(super) fn certify(
        &self,
        visible: [f64; 4],
        work: &RasterWork<'_>,
    ) -> Result<f64, AreaDebtFailure> {
        let mut budget = AreaOmissionBudget::default();
        let valid = visible.iter().all(|v| v.is_finite())
            && visible[0] < visible[2]
            && visible[1] < visible[3];
        for (index, event) in self.events.iter().enumerate() {
            if index & 1023 == 0 {
                work.check().map_err(|error| AreaDebtFailure {
                    error,
                    split_budget: false,
                    final_split_budget: false,
                })?;
            }
            let result = match event {
                AreaDebt::Regular(v) => budget.record(*v),
                AreaDebt::Incurred(v) => budget.record_incurred(*v),
                AreaDebt::Split(v) => budget.record_final_split_certificate(*v),
                AreaDebt::SpatialSplit {
                    bound,
                    regions,
                    full_clip,
                } => {
                    let local =
                        area_spatial_split_bound(*bound, regions, visible, *full_clip, work)
                            .map_err(|error| AreaDebtFailure {
                                error,
                                split_budget: false,
                                final_split_budget: false,
                            })?;
                    budget.record_final_split_certificate(local)
                }
                AreaDebt::Normalization { bound, boxes } => {
                    let outside = valid
                        && boxes.as_ref().is_some_and(|boxes| {
                            boxes.iter().all(|b| {
                                b[2] < visible[0]
                                    || b[0] > visible[2]
                                    || b[3] < visible[1]
                                    || b[1] > visible[3]
                            })
                        });
                    if outside {
                        Ok(())
                    } else {
                        budget.record_split_certificate(*bound)
                    }
                }
            };
            if let Err(error) = result {
                return Err(AreaDebtFailure {
                    error,
                    split_budget: budget.2.is_some(),
                    final_split_budget: budget.2
                        == Some(AreaFailureKind::FinalSplitCertificateBudget),
                });
            }
        }
        work.check().map_err(|error| AreaDebtFailure {
            error,
            split_budget: false,
            final_split_budget: false,
        })?;
        Ok(budget.total_bound())
    }
}

/// Validates a deferred charge without granting cumulative certification.
/// # Errors
/// Rejects nonfinite/negative bounds immediately, retaining eager local numeric authority.
fn validate_deferred_bound(bound: f64) -> Result<(), RenderError> {
    if !bound.is_finite() || bound < 0.0 {
        return Err(area_error(
            "raster.area.precision",
            "omitted area bound is not finite",
        ));
    }
    Ok(())
}

/// Adds finite nonnegative recovery bounds upward without changing zero-debt behavior.
/// # Errors
/// Rejects nonfinite, negative, overflowing or independently over-budget local debt.
fn area_error_bound_sum(total: f64, additional: f64) -> Result<f64, RenderError> {
    if !total.is_finite() || !additional.is_finite() || total < 0.0 || additional < 0.0 {
        return Err(area_error(
            "raster.area.precision",
            "incurred area error bound is not finite",
        ));
    }
    if additional == 0.0 {
        return Ok(total);
    }
    let next = (total + additional).next_up();
    if !next.is_finite() || next > MAX_OMITTED_PIXEL_AREA {
        return Err(area_error(
            "raster.area.precision",
            "geometry exceeds the absolute fill approximation budget",
        ));
    }
    Ok(next)
}

/// Bounds a failed original transformed cubic's replacement by its chord inside its outward hull box.
/// Each box side includes the existing grid displacement as a prudent local pad. This is not a
/// universal post-grid guarantee: adapter/grid/split precision remains separately accounted.
/// # Errors
/// Rejects nonfinite or over-budget whole-cubic hulls instead of weakening positional tolerance.
fn area_cubic_recovery_bound(points: [Point2; 4]) -> Result<f64, RenderError> {
    if points.iter().any(|point| !point.is_finite()) {
        return Err(area_error(
            "raster.area.precision",
            "cubic recovery hull is not finite",
        ));
    }
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    let pad = (2.0 * AREA_GRID_DISPLACEMENT).next_up();
    let width = ((max_x - min_x).next_up() + pad).next_up();
    let height = ((max_y - min_y).next_up() + pad).next_up();
    area_error_bound_sum(0.0, (width * height).next_up())
}

/// One linear signed-edge contribution limited to a concrete output-pixel row.
#[derive(Clone, Copy)]
struct AreaRowPiece {
    x0: f64,
    x1: f64,
    height: f64,
    sign: f64,
}

/// Accumulates small signed coverage terms without dropping a positive tail.
#[derive(Clone, Copy, Default)]
struct AreaSum {
    total: f64,
    correction: f64,
    absolute: f64,
}

impl AreaSum {
    /// Adds one f64 contribution using Neumaier compensation and records its magnitude.
    fn add(&mut self, value: f64) {
        let next = self.total + value;
        if self.total.abs() >= value.abs() {
            self.correction += (self.total - next) + value;
        } else {
            self.correction += (value - next) + self.total;
        }
        self.total = next;
        self.absolute += value.abs();
    }

    /// Returns the compensated sum without quantizing a small positive value.
    fn value(self) -> f64 {
        self.total + self.correction
    }
}

/// Returns a stable area-consumer error without changing scene or source state.
fn area_error(path: &'static str, message: &'static str) -> RenderError {
    RenderError::new(path, message)
}

/// Maps one canonical fill rule before any cross-primitive union is considered.
fn area_fill_rule(value: CanonicalFillRule) -> FillRule {
    match value {
        CanonicalFillRule::EvenOdd => FillRule::EvenOdd,
        CanonicalFillRule::NonZero => FillRule::NonZero,
    }
}

/// Appends one finite point while charging the caller's original request-wide edge budget.
///
/// # Errors
/// Returns cancellation, edge-budget, coordinate, or allocation diagnostics.
fn area_push_point(
    points: &mut AreaContour,
    point: Point2,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    work.edge()?;
    if !point.is_finite() {
        return Err(area_error(
            "raster.area.coordinate",
            "output-pixel point is not finite",
        ));
    }
    points
        .try_reserve(1)
        .map_err(|_| area_error("raster.allocation", "area contour allocation failed"))?;
    points.push([point.x, point.y]);
    Ok(())
}

/// Flattens an authored cubic in output pixels, retaining small curved features by a local extent tolerance.
///
/// # Errors
/// Returns cancellation, numeric nonconvergence, edge-budget, or allocation diagnostics.
/// At numeric termination only, repeated endpoint handles or an axis-aligned control hull
/// between endpoints certify an exact chord with zero geometric error. Existing tolerance,
/// depth and all previously successful branches remain unchanged.
fn area_flatten_cubic(
    p: [Point2; 4],
    tolerance: f64,
    depth: u8,
    points: &mut AreaContour,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    work.check()?;
    let flatness = point_line_distance(p[1], p[0], p[3]).max(point_line_distance(p[2], p[0], p[3]));
    if flatness <= tolerance || control_polygon_extent(p) <= tolerance {
        return area_push_point(points, p[3], work);
    }
    let a = midpoint(p[0], p[1]);
    let b = midpoint(p[1], p[2]);
    let c = midpoint(p[2], p[3]);
    let d = midpoint(a, b);
    let e = midpoint(b, c);
    let f = midpoint(d, e);
    if depth >= 60 || f == p[0] || f == p[3] {
        let between =
            |value: f64, start: f64, end: f64| value >= start.min(end) && value <= start.max(end);
        if (p[1] == p[0] && p[2] == p[3])
            || (p.iter().all(|point| point.x == p[0].x)
                && between(p[1].y, p[0].y, p[3].y)
                && between(p[2].y, p[0].y, p[3].y))
            || (p.iter().all(|point| point.y == p[0].y)
                && between(p[1].x, p[0].x, p[3].x)
                && between(p[2].x, p[0].x, p[3].x))
        {
            return area_push_point(points, p[3], work);
        }
        return Err(area_error(
            "raster.flatten.numeric",
            "area cubic cannot meet output-pixel tolerance",
        ));
    }
    area_flatten_cubic([p[0], a, d, f], tolerance, depth + 1, points, work)?;
    area_flatten_cubic([f, e, c, p[3]], tolerance, depth + 1, points, work)
}

/// Converts a canonical contour to a closed output-pixel polygon with its original fill rule.
/// Only numeric flattening failure recovers the whole original cubic as its chord and records
/// its outward padded hull area as incurred pre-grid winding error. Existing grid and split
/// checks remain separate authorities; this local bound is not a universal post-grid bound.
/// A collapsed pair of exactly reversed original cubics has pointwise zero winding and no debt;
/// the proof occurs only after ordinary flattening, coordinate and resource checks have finished.
///
/// # Errors
/// Returns cancellation, flattening, edge-budget, coordinate, allocation, or
/// `raster.area.precision` diagnostics when whole-cubic or aggregate recovery exceeds its bound.
fn area_contour(
    segments: &[CurveSegment],
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<(Option<AreaContour>, f64), RenderError> {
    let Some(first) = segments.first() else {
        return Ok((None, 0.0));
    };
    let mut points = Vec::new();
    let mut incurred_area_error_bound = 0.0;
    let start = transform.point(first.start());
    work.check()?;
    if !start.is_finite() {
        return Err(area_error(
            "raster.area.coordinate",
            "output-pixel point is not finite",
        ));
    }
    points
        .try_reserve(1)
        .map_err(|_| area_error("raster.allocation", "area contour allocation failed"))?;
    points.push([start.x, start.y]);
    for segment in segments {
        work.check()?;
        match segment {
            CurveSegment::Line(line) => {
                area_push_point(&mut points, transform.point(line.end()), work)?
            }
            CurveSegment::CubicBezier(cubic) => {
                let p = [
                    transform.point(cubic.start()),
                    transform.point(cubic.control_1()),
                    transform.point(cubic.control_2()),
                    transform.point(cubic.end()),
                ];
                let extent = control_polygon_extent(p);
                // An absolute one-pixel rule alone can flatten a tiny positive cap to a line.
                let tolerance = work
                    .area_curve_tolerance
                    .min(extent / 64.0)
                    .max(f64::MIN_POSITIVE);
                let checkpoint = points.len();
                if let Err(error) = area_flatten_cubic(p, tolerance, 0, &mut points, work) {
                    if error.path() != "raster.flatten.numeric" {
                        return Err(error);
                    }
                    let bound = area_cubic_recovery_bound(p)?;
                    incurred_area_error_bound =
                        area_error_bound_sum(incurred_area_error_bound, bound)?;
                    // Discard only this original cubic's partial staging; consumed work is retained.
                    points.truncate(checkpoint);
                    area_push_point(&mut points, p[3], work)?;
                }
            }
        }
    }
    if points.last() == points.first() {
        points.pop();
    }
    if points.len() < 3 {
        if let [CurveSegment::CubicBezier(a), CurveSegment::CubicBezier(b)] = segments
            && a.start() == b.end()
            && a.control_1() == b.control_2()
            && a.control_2() == b.control_1()
            && a.end() == b.start()
        {
            return Ok((None, 0.0));
        }
        if segments
            .iter()
            .any(|segment| matches!(segment, CurveSegment::CubicBezier(_)))
        {
            return Err(area_error(
                "raster.area.precision",
                "curved contour collapsed below output-pixel precision",
            ));
        }
        // A one- or two-point line-only closed contour has exactly zero area.
        return Ok((None, incurred_area_error_bound));
    }
    Ok((Some(points), incurred_area_error_bound))
}

/// Tessellates a positive transformed circle with bounded absolute sagitta and sub-1% relative area error.
///
/// # Errors
/// Returns cancellation, representability, edge-budget, or allocation diagnostics.
fn area_circle(
    center: Point2,
    radius: f64,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<(Option<AreaShape>, f64), RenderError> {
    if radius == 0.0 {
        return Ok((None, 0.0));
    }
    let mapped = transform.point(center);
    let rx = radius * transform.scale_x;
    let ry = radius * transform.scale_y;
    if !mapped.is_finite() || !rx.is_finite() || !ry.is_finite() || rx < 0.0 || ry < 0.0 {
        return Err(area_error(
            "raster.area.circle",
            "positive circle cannot be mapped to finite output pixels",
        ));
    }
    if rx == 0.0 || ry == 0.0 {
        return Ok((None, 4.0 * rx * ry));
    }
    let largest = rx.max(ry);
    let ratio = work.area_curve_tolerance / (2.0 * largest);
    if ratio == 0.0 {
        return Err(area_error(
            "raster.area.circle",
            "circle sagitta cannot be represented at output scale",
        ));
    }
    let angle = 2.0 * ratio.min(1.0).sqrt().asin();
    let count = (std::f64::consts::PI / angle)
        .ceil()
        .max(MIN_CIRCLE_SIDES as f64);
    if !count.is_finite() || count > usize::MAX as f64 {
        return Err(area_error(
            "raster.area.circle",
            "circle polygon count is not representable",
        ));
    }
    let sides = count as usize;
    if sides > work.remaining_edges {
        return Err(area_error(
            "raster.limits.flattened_edges",
            "flattened raster edge limit exceeded",
        ));
    }
    let mut contour = Vec::new();
    contour
        .try_reserve_exact(sides)
        .map_err(|_| area_error("raster.allocation", "circle contour allocation failed"))?;
    let directions = (sides == MIN_CIRCLE_SIDES).then(|| &*UNIT_CIRCLE);
    for index in 0..sides {
        let [x, y] = directions.map_or_else(|| circle_direction(index, sides), |unit| unit[index]);
        area_push_point(
            &mut contour,
            Point2::new(mapped.x + rx * x, mapped.y + ry * y),
            work,
        )?;
    }
    if contour.iter().all(|point| *point == contour[0]) {
        return Ok((None, 4.0 * rx * ry));
    }
    Ok((Some(vec![contour]), 4.0 * rx * ry))
}

/// Rejects only circles whose finite transformed bounds lie strictly outside visible output pixels.
///
/// A tangent or sub-ULP positive circle remains in precision accounting; this only avoids
/// tessellating geometry that cannot contribute to the target or its fitted preview clip.
fn area_circle_outside_visible(
    center: Point2,
    radius: f64,
    transform: CanonicalRasterTransform,
    visible: [f64; 4],
) -> bool {
    let mapped = transform.point(center);
    let rx = radius * transform.scale_x;
    let ry = radius * transform.scale_y;
    mapped.is_finite()
        && rx.is_finite()
        && ry.is_finite()
        && rx >= 0.0
        && ry >= 0.0
        && (mapped.x + rx < visible[0]
            || mapped.y + ry < visible[1]
            || mapped.x - rx > visible[2]
            || mapped.y - ry > visible[3])
}

/// Intersects the output canvas with the optional fitted-preview geometric clip.
fn area_visible_bounds(width: u32, height: u32, clip: Option<[f64; 4]>) -> [f64; 4] {
    let [left, top, right, bottom] = clip.unwrap_or([0.0, 0.0, width as f64, height as f64]);
    [
        left.max(0.0),
        top.max(0.0),
        right.min(width as f64),
        bottom.min(height as f64),
    ]
}

/// Visits primitives in their canonical painter order, preserving each original paint index.
///
/// # Errors
/// Returns cancellation, flattening, edge-budget, coordinate, or allocation diagnostics.
fn for_each_area_primitive(
    geometry: &GeometryOutput,
    transform: CanonicalRasterTransform,
    visible: [f64; 4],
    work: &mut RasterWork<'_>,
    mut visit: impl FnMut(usize, RawAreaPrimitive, &mut RasterWork<'_>) -> Result<(), RenderError>,
) -> Result<usize, RenderError> {
    let mut count = 0;
    for part in geometry.parts() {
        match part {
            GeometryOutputPart::CircularMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    if area_circle_outside_visible(mark.center, mark.radius, transform, visible) {
                        count += 1;
                        continue;
                    }
                    let (shape, omitted_area_bound) =
                        area_circle(mark.center, mark.radius, transform, work)?;
                    if shape.is_some() || omitted_area_bound > 0.0 {
                        visit(
                            index,
                            RawAreaPrimitive {
                                shape: shape.unwrap_or_default(),
                                fill_rule: FillRule::NonZero,
                                omitted_area_bound,
                                incurred_area_error_bound: 0.0,
                            },
                            work,
                        )?;
                    }
                    count += 1;
                }
            }
            GeometryOutputPart::CanonicalMarks(marks) => {
                for (index, mark) in marks.iter().enumerate() {
                    let raw = match mark {
                        CanonicalMark::DeferredPath(_) => None,

                        CanonicalMark::Circle { center, radius, .. } => {
                            if area_circle_outside_visible(*center, *radius, transform, visible) {
                                count += 1;
                                continue;
                            }
                            let (shape, omitted_area_bound) =
                                area_circle(*center, *radius, transform, work)?;
                            (shape.is_some() || omitted_area_bound > 0.0).then(|| {
                                RawAreaPrimitive {
                                    shape: shape.unwrap_or_default(),
                                    fill_rule: FillRule::NonZero,
                                    omitted_area_bound,
                                    incurred_area_error_bound: 0.0,
                                }
                            })
                        }
                        CanonicalMark::ClosedPath(mark) => {
                            let (contour, incurred_area_error_bound) =
                                area_contour(mark.path.segments(), transform, work)?;
                            contour.map(|contour| RawAreaPrimitive {
                                shape: vec![contour],
                                fill_rule: area_fill_rule(mark.fill_rule),
                                omitted_area_bound: 0.0,
                                incurred_area_error_bound,
                            })
                        }
                    };
                    if let Some(raw) = raw {
                        visit(index, raw, work)?;
                    }
                    count += 1;
                }
            }
            GeometryOutputPart::CanonicalStrokes(strokes) => {
                for (index, stroke) in strokes.iter().enumerate() {
                    let mut shape = Vec::new();
                    let mut incurred_area_error_bound = 0.0;
                    for contour in &stroke.outline.contours {
                        let (contour, bound) = area_contour(&contour.segments, transform, work)?;
                        incurred_area_error_bound =
                            area_error_bound_sum(incurred_area_error_bound, bound)?;
                        if let Some(contour) = contour {
                            shape.try_reserve(1).map_err(|_| {
                                area_error(
                                    "raster.allocation",
                                    "stroke contour list allocation failed",
                                )
                            })?;
                            shape.push(contour);
                        }
                    }
                    if !shape.is_empty() {
                        visit(
                            index,
                            RawAreaPrimitive {
                                shape,
                                fill_rule: area_fill_rule(stroke.outline.fill_rule),
                                omitted_area_bound: 0.0,
                                incurred_area_error_bound,
                            },
                            work,
                        )?;
                    }
                    count += 1;
                }
            }
            GeometryOutputPart::CanonicalRegions(regions) => {
                for (index, region) in regions.regions().iter().enumerate() {
                    let (contour, incurred_area_error_bound) =
                        area_contour(region.ring.segments(), transform, work)?;
                    if let Some(contour) = contour {
                        visit(
                            index,
                            RawAreaPrimitive {
                                shape: vec![contour],
                                fill_rule: FillRule::NonZero,
                                omitted_area_bound: 0.0,
                                incurred_area_error_bound,
                            },
                            work,
                        )?;
                    }
                    count += 1;
                }
            }
        }
    }
    Ok(count)
}

/// Builds one conservative, shared i64 adapter over actual run geometry and optional fitted-canvas clip.
///
/// # Errors
/// Returns a coordinate or grid representability diagnostic instead of lowering precision.
fn area_adapter(
    raw: &[RawAreaPrimitive],
    clip: Option<[f64; 4]>,
    work: &RasterWork<'_>,
) -> Result<FloatRect<f64>, RenderError> {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (index, point) in raw
        .iter()
        .flat_map(|primitive| primitive.shape.iter())
        .flat_map(|contour| contour.iter())
        .enumerate()
    {
        if index & 1023 == 0 {
            work.check()?;
        }
        min_x = min_x.min(point[0]);
        max_x = max_x.max(point[0]);
        min_y = min_y.min(point[1]);
        max_y = max_y.max(point[1]);
    }
    if let Some([left, top, right, bottom]) = clip {
        min_x = min_x.min(left);
        max_x = max_x.max(right);
        min_y = min_y.min(top);
        max_y = max_y.max(bottom);
    }
    let rect = FloatRect::new(min_x, max_x, min_y, max_y).map_err(|_| {
        area_error(
            "raster.area.coordinate",
            "area bounds are not finite and ordered",
        )
    })?;
    FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
        .map_err(|_| {
            area_error(
                "raster.area.precision",
                "area Boolean grid cannot represent geometry bounds",
            )
        })?;
    Ok(rect)
}

/// Bounds the input-edge area swept by the checked grid neighborhood.
///
/// A fill that is exactly empty may still have a nonzero swept-edge bound; charging that small
/// uncertainty avoids treating its entire bounding box as positive geometry. This is an input
/// snapping bound, not a universal displacement guarantee for Boolean topology repair.
///
/// # Errors
/// Returns cancellation or a nonfinite input-edge bound diagnostic.
fn area_perturbation_bound(
    shape: &[AreaContour],
    work: &RasterWork<'_>,
) -> Result<f64, RenderError> {
    let mut perimeter = AreaSum::default();
    let mut edges = 0_usize;
    for contour in shape {
        for index in 0..contour.len() {
            if edges & 1023 == 0 {
                work.check()?;
            }
            let a = contour[index];
            let b = contour[(index + 1) % contour.len()];
            perimeter.add((b[0] - a[0]).hypot(b[1] - a[1]));
            edges = edges
                .checked_add(1)
                .ok_or(area_error("raster.area.work", "area edge count overflows"))?;
        }
    }
    let bound = 2.0 * AREA_GRID_DISPLACEMENT * perimeter.value()
        + std::f64::consts::PI * AREA_GRID_DISPLACEMENT.powi(2) * edges as f64;
    if !bound.is_finite() {
        return Err(area_error(
            "raster.area.precision",
            "snapped-edge area bound is not finite",
        ));
    }
    Ok(bound)
}

/// Certifies original coincident contours under their typed fill, charging every search step.
///
/// Only opposite traversals cancel NonZero; either traversal cancels EvenOdd. Original f64
/// equality is required, so snapped coincidence cannot exempt approximation error.
///
/// # Errors
/// Returns cancellation or the caller's shared work-limit diagnostic for an ambiguous search.
fn exact_contours_cancel(
    a: &AreaContour,
    b: &AreaContour,
    rule: FillRule,
    work: &mut RasterWork<'_>,
) -> Result<bool, RenderError> {
    work.edge()?;
    if a.len() != b.len() || a.is_empty() {
        return Ok(false);
    }
    let n = a.len();
    for (offset, point) in b.iter().enumerate() {
        work.edge()?;
        if *point != a[0] {
            continue;
        }
        for reverse in [true, false] {
            if !reverse && rule != FillRule::EvenOdd {
                continue;
            }
            let mut equal = true;
            for (index, point) in a.iter().enumerate() {
                work.edge()?;
                let other = if reverse {
                    (offset + n - index) % n
                } else {
                    (offset + index) % n
                };
                if *point != b[other] {
                    equal = false;
                    break;
                }
            }
            if equal {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Detects a contour lacking any noncollinear triangle on the actual shared Boolean grid.
///
/// This narrow check does not certify interactions between individually nondegenerate rings.
///
/// # Errors
/// Returns cancellation, checked grid conversion, or integer determinant overflow diagnostics.
fn area_contour_collapses(
    contour: &AreaContour,
    adapter: &FloatPointAdapter<AreaPoint, i64>,
    work: &RasterWork<'_>,
) -> Result<bool, RenderError> {
    let mut origin = None;
    let mut direction = None;
    for (index, point) in contour.iter().enumerate() {
        if index & 1023 == 0 {
            work.check()?;
        }
        let point = adapter.try_float_to_int(point).map_err(|_| {
            area_error(
                "raster.area.precision",
                "contour point cannot be mapped to the Boolean grid",
            )
        })?;
        let Some(first) = origin else {
            origin = Some(point);
            continue;
        };
        let dx = i128::from(point.x) - i128::from(first.x);
        let dy = i128::from(point.y) - i128::from(first.y);
        let Some((bx, by)) = direction else {
            if dx != 0 || dy != 0 {
                direction = Some((dx, dy));
            }
            continue;
        };
        let determinant = dx
            .checked_mul(by)
            .and_then(|left| dy.checked_mul(bx).and_then(|right| left.checked_sub(right)))
            .ok_or(area_error(
                "raster.area.precision",
                "Boolean grid triangle exceeds checked integer bounds",
            ))?;
        if determinant != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Bounds independently collapsed contours, pairing only exact original typed cancellations.
///
/// Healthy contours add no global perimeter charge. Losing a hole can add paint, so the swept
/// edge charge bounds absolute fill error rather than only missing positive components.
///
/// # Errors
/// Returns allocation, cancellation, shared work-limit, coordinate, or precision diagnostics.
fn area_collapsed_contour_bound(
    shape: &AreaShape,
    rule: FillRule,
    rect: FloatRect<f64>,
    work: &mut RasterWork<'_>,
) -> Result<f64, RenderError> {
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "contour grid cannot represent area bounds",
                )
            })?;
    let mut collapsed = Vec::new();
    for (index, contour) in shape.iter().enumerate() {
        work.check()?;
        if area_contour_collapses(contour, &adapter, work)? {
            collapsed.try_reserve(1).map_err(|_| {
                area_error("raster.allocation", "collapsed contour allocation failed")
            })?;
            collapsed.push(index);
        }
    }
    let mut bound = AreaSum::default();
    while let Some(index) = collapsed.pop() {
        let mut partner = None;
        for (position, other) in collapsed.iter().enumerate() {
            if exact_contours_cancel(&shape[index], &shape[*other], rule, work)? {
                partner = Some(position);
                break;
            }
        }
        if let Some(position) = partner {
            collapsed.swap_remove(position);
        } else {
            bound.add(area_perturbation_bound(
                std::slice::from_ref(&shape[index]),
                work,
            )?);
        }
    }
    Ok(bound.value())
}

/// Retains the complete typed input and unchanged grid for a normalization-only visibility proof.
/// Final split support uses its independent exact-triangle proof; no geometry or work is omitted.
struct AreaNormalizationScope<'a> {
    original: &'a [AreaShape],
    adapter: FloatPointAdapter<AreaPoint, i64>,
    visible: [f64; 4],
}

impl AreaNormalizationScope<'_> {
    /// Proves both complete fills stay outside the pixel rectangle through downstream readback.
    /// All rings participate. Touching, nonfinite, empty, or unrepresentable enclosures decline the
    /// proof, retaining the entire certificate. Normalization has already validated the geometry.
    /// # Errors
    /// Returns cancellation from the additional bounded-storage, periodically polled scans.
    fn proves_zero_visible_difference(
        &self,
        normalized: &[AreaShape],
        work: &RasterWork<'_>,
    ) -> Result<bool, RenderError> {
        if !self.visible.iter().all(|v| v.is_finite())
            || self.visible[0] >= self.visible[2]
            || self.visible[1] >= self.visible[3]
        {
            return Ok(false);
        }
        // The original fill traverses normalization readback and final-union requantization;
        // the accepted normalized fill has only the latter remaining. The same adapter is used.
        for (shapes, readbacks) in [(self.original, 2), (normalized, 1)] {
            let Some(bounds) = area_readback_enclosure(shapes, readbacks, &self.adapter, work)?
            else {
                return Ok(false);
            };
            if !(bounds[2] < self.visible[0]
                || bounds[0] > self.visible[2]
                || bounds[3] < self.visible[1]
                || bounds[1] > self.visible[3])
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Encloses a complete fill and every intermediate readback on its unchanged adapter.
/// Empty/nonfinite/unrepresentable input declines the optional proof; geometry is never omitted.
/// # Errors
/// Returns cancellation from bounded scans; no approximation or numeric policy is introduced.
fn area_readback_enclosure(
    shapes: &[AreaShape],
    readbacks: usize,
    adapter: &FloatPointAdapter<AreaPoint, i64>,
    work: &RasterWork<'_>,
) -> Result<Option<[f64; 4]>, RenderError> {
    let Some(mut bounds) = area_complete_fill_bounds(shapes, work)? else {
        return Ok(None);
    };
    for _ in 0..readbacks {
        let Some(mapped) = area_grid_readback_bounds(bounds, adapter) else {
            return Ok(None);
        };
        for axis in 0..2 {
            bounds[axis] = bounds[axis].min(mapped[axis]);
            bounds[axis + 2] = bounds[axis + 2].max(mapped[axis + 2]);
        }
    }
    Ok(Some(bounds))
}

/// Bounds every vertex of every ring of the complete typed fill without allocating geometry.
/// Polygon fills lie within their vertex box, irrespective of winding, holes, or self-crossings.
/// Nonfinite or empty input declines the optional proof rather than masking a Boolean diagnostic.
/// # Errors
/// Returns cancellation, polling at most every 1024 vertices and once at entry.
fn area_complete_fill_bounds(
    shapes: &[AreaShape],
    work: &RasterWork<'_>,
) -> Result<Option<[f64; 4]>, RenderError> {
    work.check()?;
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for (index, point) in shapes.iter().flatten().flatten().enumerate() {
        if index & 1023 == 0 {
            work.check()?;
        }
        if !point.iter().all(|v| v.is_finite()) {
            return Ok(None);
        }
        for axis in 0..2 {
            bounds[axis] = bounds[axis].min(point[axis]);
            bounds[axis + 2] = bounds[axis + 2].max(point[axis]);
        }
    }
    Ok(bounds.iter().all(|v| v.is_finite()).then_some(bounds))
}

/// Encloses one actual float→integer→float adapter roundtrip without moving the grid or geometry.
/// Positive-scale quantization is monotone, so actual corner conversions bound every input point.
/// Each integer cast, positive multiplication, and offset addition is enclosed outward separately;
/// these are floating-operation intervals, not an assumed pixel halo or a changed tolerance.
/// Invalid scales, range failure, or nonfinite intervals conservatively decline the optional proof.
fn area_grid_readback_bounds(
    bounds: [f64; 4],
    adapter: &FloatPointAdapter<AreaPoint, i64>,
) -> Option<[f64; 4]> {
    let scale = adapter.inv_scale();
    if !scale.is_finite()
        || scale <= 0.0
        || !adapter.dir_scale().is_finite()
        || adapter.dir_scale() <= 0.0
    {
        return None;
    }
    let lower = adapter.try_float_to_int(&[bounds[0], bounds[1]]).ok()?;
    let upper = adapter.try_float_to_int(&[bounds[2], bounds[3]]).ok()?;
    let offset = adapter.offset();
    let mut mapped = [0.0; 4];
    for (axis, (lo, hi)) in [(lower.x, upper.x), (lower.y, upper.y)]
        .into_iter()
        .enumerate()
    {
        mapped[axis] = (((lo as f64).next_down() * scale).next_down() + offset[axis]).next_down();
        mapped[axis + 2] = (((hi as f64).next_up() * scale).next_up() + offset[axis]).next_up();
    }
    mapped.iter().all(|v| v.is_finite()).then_some(mapped)
}

/// Encloses every accepted split triangle through the final adapter readback without changing it.
/// Allocation refusal, incomplete exact sums or invalid numeric support decline the entire proof;
/// the original scalar certificate remains charged. At most 1024 regions are scanned and retained.
/// # Errors
/// Returns cancellation before publishing optional metadata.
fn area_split_regions(
    regions: Option<Vec<CheckedSplitRegion>>,
    doubled_area: u128,
    adapter: &FloatPointAdapter<AreaPoint, i64>,
    work: &RasterWork<'_>,
) -> Result<Option<Vec<AreaSplitRegion>>, RenderError> {
    let Some(regions) = regions else {
        return Ok(None);
    };
    if regions.is_empty() || regions.len() > 1024 {
        return Ok(None);
    }
    let mut mapped = Vec::new();
    if mapped.try_reserve_exact(regions.len()).is_err() {
        return Ok(None);
    }
    let mut total = 0_u128;
    let scale = adapter.inv_scale();
    let offset = adapter.offset();
    if !scale.is_finite() || scale <= 0.0 || !offset.iter().all(|v| v.is_finite()) {
        return Ok(None);
    }
    for (index, region) in regions.into_iter().enumerate() {
        if index & 1023 == 0 {
            work.check()?;
        }
        let Some(sum) = total.checked_add(region.doubled_area) else {
            return Ok(None);
        };
        total = sum;
        let b = region.bounds;
        if b[0] > b[2] || b[1] > b[3] {
            return Ok(None);
        }
        let mut bounds = [0.0; 4];
        for axis in 0..2 {
            // Enclose integer cast, positive multiplication, then offset addition separately.
            bounds[axis] =
                (((b[axis] as f64).next_down() * scale).next_down() + offset[axis]).next_down();
            bounds[axis + 2] =
                (((b[axis + 2] as f64).next_up() * scale).next_up() + offset[axis]).next_up();
        }
        if !bounds.iter().all(|v| v.is_finite()) {
            return Ok(None);
        }
        mapped.push(AreaSplitRegion {
            doubled_area: region.doubled_area,
            bounds,
            scale: adapter.dir_scale(),
        });
    }
    work.check()?;
    Ok((total == doubled_area).then_some(mapped))
}

/// Builds owned integer-segment storage with the existing checked area options and solver.
/// The caller supplies the already-authoritative common adapter and original capacity policy.
fn area_overlay_builder(
    adapter: FloatPointAdapter<AreaPoint, i64>,
    capacity: usize,
) -> FloatOverlay<AreaPoint, i64> {
    let mut options = OverlayOptions::<f64, i64>::default();
    options.min_output_area = 0.0;
    options.clean_result = false;
    FloatOverlay::<AreaPoint, i64>::new_custom(
        adapter,
        options,
        Solver {
            precision: Precision::ABSOLUTE,
            ..Solver::AUTO
        },
        capacity,
    )
}

/// Creates the original clipped-run builder with capacity four on the same common grid.
/// # Errors
/// Returns the existing clip-grid precision diagnostic without changing the adapter or tolerance.
fn clipped_area_overlay(rect: FloatRect<f64>) -> Result<FloatOverlay<AreaPoint, i64>, RenderError> {
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "clip grid cannot represent area bounds",
                )
            })?;
    Ok(area_overlay_builder(adapter, 4))
}

/// Copies a completed positive fill to the original global union builder, then releases floats.
/// Contour order, exact edge-count reservation/overflow and the single checked certificate remain unchanged.
/// # Errors
/// Returns the original cancellation, precision, edge-count or checked Boolean diagnostic.
fn area_owned_union(
    shapes: AreaShapes,
    rect: FloatRect<f64>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<AreaShapes, RenderError> {
    work.check()?;
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "area Boolean grid cannot represent geometry bounds",
                )
            })?;
    let edge_count = shapes
        .iter()
        .flat_map(|part| part.iter())
        .try_fold(0_usize, |sum, contour| sum.checked_add(contour.len()))
        .ok_or(area_error("raster.area.work", "area edge count overflows"))?;
    let overlay =
        area_overlay_builder(adapter, edge_count).unsafe_add_source(&shapes, ShapeType::Subject);
    drop(shapes);
    area_checked_overlay(
        overlay,
        OverlayRule::Subject,
        FillRule::NonZero,
        work,
        omissions,
        AreaOverlayPurpose::Final,
        None,
    )
}

/// Applies one typed fill with bounded checked retries on the run's common integer grid.
///
/// # Errors
/// Returns Boolean or precision diagnostics; there is no minimum positive-area threshold.
/// Optional visibility scopes only the accepted normalization certificate, never its geometry.
fn area_overlay(
    shape: &[AreaShape],
    rect: FloatRect<f64>,
    rule: FillRule,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    visible: Option<[f64; 4]>,
) -> Result<AreaShapes, RenderError> {
    work.check()?;
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "area Boolean grid cannot represent geometry bounds",
                )
            })?;
    let edge_count = shape
        .iter()
        .flat_map(|part| part.iter())
        .try_fold(0_usize, |sum, contour| sum.checked_add(contour.len()))
        .ok_or(area_error("raster.area.work", "area edge count overflows"))?;
    let normalization = visible.map(|visible| AreaNormalizationScope {
        original: shape,
        adapter: adapter.clone(),
        visible,
    });
    let overlay =
        area_overlay_builder(adapter, edge_count).unsafe_add_source(shape, ShapeType::Subject);
    area_checked_overlay(
        overlay,
        OverlayRule::Subject,
        rule,
        work,
        omissions,
        AreaOverlayPurpose::Normalization(normalization),
        None,
    )
}

/// Distinguishes normalization from final fill operations independently of optional visibility proof.
enum AreaOverlayPurpose<'a> {
    Normalization(Option<AreaNormalizationScope<'a>>),
    Final,
}

/// Maps checked Boolean failures without replacing their resource or precision authority.
fn checked_overlay_error(error: CheckedOverlayError) -> RenderError {
    match error {
        CheckedOverlayError::Cancelled => {
            area_error("evaluation.cancelled", "rasterization was cancelled")
        }
        CheckedOverlayError::WorkLimit => area_error(
            "raster.limits.boolean_operations",
            "Boolean operation limit exceeded",
        ),
        CheckedOverlayError::NonConvergent => area_error(
            "raster.area.precision",
            "Boolean splitting did not converge within bounded precision attempts",
        ),
        CheckedOverlayError::UncertifiedCleanup => area_error(
            "raster.area.precision",
            "Boolean output cleanup has no split certificate",
        ),
        CheckedOverlayError::Allocation => {
            area_error("raster.allocation", "coverage depth allocation failed")
        }
        CheckedOverlayError::CertificateOverflow => area_error(
            "raster.area.precision",
            "Boolean split certificate exceeds checked integer bounds",
        ),
    }
}

/// Charges accepted split-mutation uncertainty and all Boolean attempts before returning shapes.
///
/// The exact doubled-area certificate concerns the already-quantized integer input. Initial float
/// quantization, curve flattening, and upstream graph extraction are separate authority boundaries.
/// Healthy unchanged contours receive no global perimeter charge. A normalization-only scope may
/// omit its certificate when both complete fills provably vanish in the visible pixel rectangle;
/// final operations retain their exact global certificate, optionally localized by complete split
/// supports for one preview region. All incurred/collapsed debt retains global cumulative authority.
/// Overflow and bounded convergence failures discard local geometry; no partial pixels are published.
///
/// # Errors
/// Returns cancellation, Boolean work exhaustion, precision, or cumulative layer-error diagnostics.
/// Disposable normalizations and non-refining final calls release solver input/graph storage
/// before float readback; the optional final-refinement route retains its original input.
fn area_checked_overlay(
    overlay: FloatOverlay<AreaPoint, i64>,
    overlay_rule: OverlayRule,
    fill_rule: FillRule,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    purpose: AreaOverlayPurpose<'_>,
    split_scope: Option<(FloatRect<f64>, [f64; 4], [f64; 4])>,
) -> Result<AreaShapes, RenderError> {
    let (final_operation, normalization) = match purpose {
        AreaOverlayPurpose::Normalization(scope) => (false, scope),
        AreaOverlayPurpose::Final => (true, None),
    };
    work.check()?;
    let mut control =
        CheckedOverlayControl::new(work.remaining_boolean_operations, work.is_cancelled);
    // Only final preview/root clipping requests this optional proof. Export and per-primitive
    // normalization keep their existing scalar certificates and grid authority.
    let mut spatial_adapter = split_scope.and_then(|(rect, _, full_clip)| {
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .ok()
            .and_then(|adapter| {
                let lo = adapter.try_float_to_int(&[rect.min_x, rect.min_y]).ok()?;
                let hi = adapter.try_float_to_int(&[rect.max_x, rect.max_y]).ok()?;
                Some((adapter, [lo.x, lo.y, hi.x, hi.y], full_clip))
            })
    });
    if let Some((_, bounds, _)) = &spatial_adapter
        && (omissions.3.is_none()
            || work.remaining_spatial_certificate_bytes
                >= 1024 * std::mem::size_of::<AreaSplitRegion>())
    {
        control = control.with_spatial_certificate(*bounds);
    }
    // Only the explicit final-refinement route needs original segments after this call.
    let mut retained_overlay = None;
    let result = if work.refine_final_overlay && final_operation {
        retained_overlay
            .insert(overlay)
            .overlay_checked(overlay_rule, fill_rule, &mut control)
    } else {
        overlay.into_overlay_checked(overlay_rule, fill_rule, &mut control)
    };
    work.remaining_boolean_operations -= control.operations();
    let (mut shapes, mut doubled_area) = result.map_err(checked_overlay_error)?;
    work.check()?;
    let mut certificate_scale = AREA_BOOLEAN_SCALE;
    if let Some(overlay) = retained_overlay.as_ref()
        && area_split_bound_at_scale(doubled_area, certificate_scale) > MAX_OMITTED_PIXEL_AREA
    {
        let mut refined_control =
            CheckedOverlayControl::new(work.remaining_boolean_operations, work.is_cancelled);
        // The original adapter origin is unchanged; only two exact binary fraction bits are added.
        let refined_adapter = spatial_adapter
            .as_ref()
            .and_then(|(adapter, _, full_clip)| {
                let fine = FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(
                    *adapter.rect(),
                    AREA_BOOLEAN_SCALE * 4.0,
                )
                .ok()?;
                let lo = fine
                    .try_float_to_int(&[fine.rect().min_x, fine.rect().min_y])
                    .ok()?;
                let hi = fine
                    .try_float_to_int(&[fine.rect().max_x, fine.rect().max_y])
                    .ok()?;
                Some((fine, [lo.x, lo.y, hi.x, hi.y], *full_clip))
            });
        if let Some((_, bounds, _)) = &refined_adapter
            && (omissions.3.is_none()
                || work.remaining_spatial_certificate_bytes
                    >= 1024 * std::mem::size_of::<AreaSplitRegion>())
        {
            refined_control = refined_control.with_spatial_certificate(*bounds);
        }
        let refined =
            overlay.overlay_checked_refined(overlay_rule, fill_rule, &mut refined_control);
        work.remaining_boolean_operations -= refined_control.operations();
        work.check()?;
        if let Some((fine_shapes, fine_area)) = refined.map_err(checked_overlay_error)? {
            shapes = fine_shapes;
            doubled_area = fine_area;
            certificate_scale *= 4.0;
            control = refined_control;
            spatial_adapter = refined_adapter;
        }
    }
    if doubled_area != 0 {
        if let Some((adapter, _, full_clip)) = spatial_adapter
            && let Some(regions) = area_split_regions(
                control.take_spatial_certificate(),
                doubled_area,
                &adapter,
                work,
            )?
        {
            let bound = area_split_bound_at_scale(doubled_area, certificate_scale);
            if let Some(ledger) = &mut omissions.3 {
                let bytes = regions.capacity() * std::mem::size_of::<AreaSplitRegion>();
                if bytes <= work.remaining_spatial_certificate_bytes {
                    work.remaining_spatial_certificate_bytes -= bytes;
                    ledger.push(AreaDebt::SpatialSplit {
                        bound,
                        regions,
                        full_clip,
                    })?;
                    return Ok(shapes);
                }
            } else {
                let visible = split_scope.map(|(_, visible, full_clip)| (visible, full_clip));
                if let Some((visible, full_clip)) = visible {
                    omissions.record_final_split_certificate(area_spatial_split_bound(
                        bound, &regions, visible, full_clip, work,
                    )?)?;
                    return Ok(shapes);
                }
            }
        }
        if let Some(ledger) = &mut omissions.3 {
            let boxes = match normalization.as_ref() {
                Some(scope) => {
                    match (
                        area_readback_enclosure(scope.original, 2, &scope.adapter, work)?,
                        area_readback_enclosure(&shapes, 1, &scope.adapter, work)?,
                    ) {
                        (Some(original), Some(normalized)) => Some([original, normalized]),
                        _ => None,
                    }
                }
                None => None,
            };
            let bound = area_split_bound_at_scale(doubled_area, certificate_scale);
            validate_deferred_bound(bound)?;
            let event = if final_operation {
                AreaDebt::Split(bound)
            } else {
                AreaDebt::Normalization { bound, boxes }
            };
            ledger.push(event)?;
        } else if !normalization
            .as_ref()
            .map(|scope| scope.proves_zero_visible_difference(&shapes, work))
            .transpose()?
            .unwrap_or(false)
        {
            // Same upward conversion/division and downward denominator as the eager path.
            if !final_operation {
                omissions.record_split_certificate(area_split_bound_at_scale(
                    doubled_area,
                    certificate_scale,
                ))?;
            } else {
                omissions.record_final_split_certificate(area_split_bound_at_scale(
                    doubled_area,
                    certificate_scale,
                ))?;
            }
        }
    }
    Ok(shapes)
}

/// Consumes temporary contours through the unchanged common-grid normalization and global overlay.
///
/// Raw contours are released after normalization. Clipped consumers copy normalized contours into
/// one owned global builder in original order; unclipped consumers preserve exact reservation and
/// release positive floats after their integer edges are copied. No graph, certificate or debt is reset.
///
/// Independently grid-collapsed contours consume the layer's absolute fill-error budget even
/// beside retained paint. Checked split-mutation certificates share that same cumulative budget.
/// A preview rectangle intersects the positive subjects in one checked operation on the same
/// adapter, avoiding an intermediate global union and float-grid roundtrip. Unclipped consumers
/// retain their original global union. Both branches charge actual request-wide Boolean work.
/// Optional visible bounds scope only normalization certificates proven irrelevant to every pixel;
/// the adapter and exact final certificate remain unchanged. Optional bounded final-split supports
/// exclude only error proven strictly outside the entire sampled region.
///
/// # Errors
/// Returns cancellation, precision, allocation or Boolean diagnostics without painting partial pixels.
/// Already incurred local recovery debt is charged once for every primitive, independently of
/// healthy geometry or holes; potential circle/subgrid loss retains its existing separate semantics.
fn normalize_owned_and_union(
    mut raw: impl AsMut<[RawAreaPrimitive]>,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    visible: Option<[f64; 4]>,
) -> Result<AreaShapes, RenderError> {
    let partition = (raw.as_mut().len() >= 65_536).then_some(128.0);
    normalize_owned_and_union_with_partition(raw, clip, work, omissions, visible, partition)
}

/// Normalizes each primitive once and selects one final graph or disjoint pixel-cell graphs.
/// All cells share the original complete-target adapter and cumulative proof/work/refinement ledger.
/// # Errors
/// Returns the ordinary normalization, precision, allocation, checked-work or cancellation diagnostics.
fn normalize_owned_and_union_with_partition(
    mut raw: impl AsMut<[RawAreaPrimitive]>,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    visible: Option<[f64; 4]>,
    partition_step: Option<f64>,
) -> Result<AreaShapes, RenderError> {
    let raw_slice = raw.as_mut();
    if raw_slice.is_empty() {
        return Ok(Vec::new());
    }
    for primitive in raw_slice.iter() {
        omissions.record_incurred(primitive.incurred_area_error_bound)?;
    }
    let mut omitted = AreaSum::default();
    for primitive in raw_slice
        .iter()
        .filter(|primitive| primitive.shape.is_empty())
    {
        omitted.add(primitive.omitted_area_bound);
    }
    if !raw_slice
        .iter()
        .any(|primitive| !primitive.shape.is_empty())
    {
        omissions.record(omitted.value())?;
        return Ok(Vec::new());
    }
    let rect = area_adapter(raw_slice, clip, work)?;
    let mut positive = Vec::new();
    let mut combined = None;
    let mut partition = match (partition_step, clip.or(visible)) {
        (Some(step), Some(scope)) if scope[2] > scope[0] && scope[3] > scope[1] => Some(
            union_partition::PartitionedUnion::new(rect, scope, step, work)?,
        ),
        _ => None,
    };
    for primitive in raw_slice
        .iter_mut()
        .filter(|primitive| !primitive.shape.is_empty())
    {
        let shape = std::mem::take(&mut primitive.shape);
        work.check()?;
        let mut bound = area_collapsed_contour_bound(&shape, primitive.fill_rule, rect, work)?;
        let normalized = area_overlay(
            std::slice::from_ref(&shape),
            rect,
            primitive.fill_rule,
            work,
            omissions,
            visible,
        )?;
        let exact_empty = normalized.is_empty()
            && shape.len() == 2
            && exact_contours_cancel(&shape[0], &shape[1], primitive.fill_rule, work)?;
        if normalized.is_empty() && !exact_empty {
            bound = bound
                .max(primitive.omitted_area_bound)
                .max(area_perturbation_bound(&shape, work)?);
        }
        omitted.add(bound);
        if let Some(partition) = &mut partition {
            partition.add(&normalized, work)?;
        } else if clip.is_some() {
            let overlay = match combined.take() {
                Some(overlay) => overlay,
                None => clipped_area_overlay(rect)?,
            };
            combined = Some(overlay.unsafe_add_source(&normalized, ShapeType::Subject));
        } else {
            positive.try_reserve(normalized.len()).map_err(|_| {
                area_error(
                    "raster.allocation",
                    "normalized area shape allocation failed",
                )
            })?;
            positive.extend(normalized);
        }
    }
    drop(raw);
    omissions.record(omitted.value())?;
    work.check()?;
    if let Some(partition) = partition {
        return partition.finish(work, omissions, visible);
    }
    if let Some([left, top, right, bottom]) = clip {
        work.check()?;
        let rectangle = vec![vec![vec![
            [left, top],
            [right, top],
            [right, bottom],
            [left, bottom],
        ]]];
        let overlay = match combined {
            Some(overlay) => overlay,
            None => clipped_area_overlay(rect)?,
        };
        let overlay = overlay.unsafe_add_source(&rectangle, ShapeType::Clip);
        area_checked_overlay(
            overlay,
            OverlayRule::Intersect,
            FillRule::NonZero,
            work,
            omissions,
            AreaOverlayPurpose::Final,
            visible.map(|visible| (rect, visible, [left, top, right, bottom])),
        )
    } else {
        area_owned_union(positive, rect, work, omissions)
    }
}

/// Computes one contour's recentered signed Cartesian area for stable outer/hole orientation.
fn area_signed_contour(contour: &[AreaPoint], work: &RasterWork<'_>) -> Result<f64, RenderError> {
    if contour.len() < 3 {
        return Ok(0.0);
    }
    let origin = contour[0];
    let mut sum = AreaSum::default();
    for index in 0..contour.len() {
        if index & 1023 == 0 {
            work.check()?;
        }
        let a = contour[index];
        let b = contour[(index + 1) % contour.len()];
        sum.add((a[0] - origin[0]) * (b[1] - origin[1]) - (b[0] - origin[0]) * (a[1] - origin[1]));
    }
    Ok(sum.value() * 0.5)
}

/// Integrates one affine directed edge's clamped contribution across a pixel row exactly in f64.
fn area_edge_right(piece: AreaRowPiece, left: f64) -> f64 {
    let right = left + 1.0;
    let mut cuts = [0.0, 1.0, 1.0, 1.0];
    let mut count = 2;
    if piece.x0 != piece.x1 {
        for boundary in [left, right] {
            let t = (boundary - piece.x0) / (piece.x1 - piece.x0);
            if t > 0.0 && t < 1.0 {
                cuts[count] = t;
                count += 1;
            }
        }
    }
    cuts[..count].sort_by(f64::total_cmp);
    let mut sum = AreaSum::default();
    for pair in cuts[..count].windows(2) {
        let a = pair[0];
        let b = pair[1];
        if b <= a {
            continue;
        }
        let middle = (a + b) * 0.5;
        let edge_x = piece.x0 + (piece.x1 - piece.x0) * middle;
        let value = if edge_x <= left {
            1.0
        } else if edge_x >= right {
            0.0
        } else {
            right - edge_x
        };
        sum.add((b - a) * value);
    }
    piece.height * sum.value()
}

/// Visits positive geometric pixel areas only inside the shapes' target-clipped bounding box.
///
/// Inner row work and prefix accumulation remain f64 until the outer caller applies its paint.
///
/// # Errors
/// Returns cancellation, finite-coordinate, allocation, or out-of-range area diagnostics.
fn for_each_area_pixel(
    shapes: &AreaShapes,
    width: u32,
    height: u32,
    work: &mut RasterWork<'_>,
    paint: impl FnMut(usize, f64),
) -> Result<(), RenderError> {
    for_each_area_pixel_in_rows(shapes, width, height, 0, height, work, paint)
}

/// Checks one half-open region in the unchanged root pixel frame; internal row wrappers may be empty.
#[derive(Clone, Copy, Debug)]
pub(super) struct PixelRegion {
    pub(super) x0: u32,
    pub(super) y0: u32,
    pub(super) x1: u32,
    pub(super) y1: u32,
}
impl PixelRegion {
    /// Validates ordered bounds against the root without allocating or changing sample phase.
    /// # Errors
    /// Returns raster.crop.region for reversed or out-of-root bounds.
    pub(super) fn new(
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        width: u32,
        height: u32,
    ) -> Result<Self, RenderError> {
        if x0 > x1 || y0 > y1 || x1 > width || y1 > height {
            return Err(area_error(
                "raster.crop.region",
                "crop bounds exceed the root pixel frame",
            ));
        }
        Ok(Self { x0, y0, x1, y1 })
    }
    /// Returns local row width without changing global edge coordinates.
    pub(super) fn width(self) -> u32 {
        self.x1 - self.x0
    }
    /// Returns local row count without changing global edge coordinates.
    pub(super) fn height(self) -> u32 {
        self.y1 - self.y0
    }
}

/// Integrates a full-X row band through the shared region path with unchanged arithmetic.
/// # Errors
/// Returns cancellation, allocation, coordinate, bounds or coverage diagnostics.
fn for_each_area_pixel_in_rows(
    shapes: &AreaShapes,
    width: u32,
    height: u32,
    first_row: u32,
    end_row: u32,
    work: &mut RasterWork<'_>,
    paint: impl FnMut(usize, f64),
) -> Result<(), RenderError> {
    let region = PixelRegion::new(0, first_row, width, end_row, width, height)?;
    for_each_area_pixel_in_region(shapes, width, height, region, work, paint)
}

/// Integrates unchanged global geometry inside a checked region while retaining the full-X prefix.
///
/// Row bins cover this interval only. Floating-point coordinates, contour orientation,
/// and edge arithmetic retain the full target's coordinate system. Returned indices address
/// local region storage. Global X arrays, events, loop order and compensated sums stay unchanged;
/// only row bins and final emitted indices are restricted. No edge or left prefix is recentered.
///
/// # Errors
/// Returns cancellation, allocation, coordinate, or coverage diagnostics without changing geometry.
fn for_each_area_pixel_in_region(
    shapes: &AreaShapes,
    width: u32,
    height: u32,
    region: PixelRegion,
    work: &mut RasterWork<'_>,
    mut paint: impl FnMut(usize, f64),
) -> Result<(), RenderError> {
    if shapes.is_empty() {
        return Ok(());
    }
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (index, point) in shapes
        .iter()
        .flat_map(|shape| shape.iter())
        .flat_map(|contour| contour.iter())
        .enumerate()
    {
        if index & 1023 == 0 {
            work.check()?;
        }
        min_x = min_x.min(point[0]);
        max_x = max_x.max(point[0]);
        min_y = min_y.min(point[1]);
        max_y = max_y.max(point[1]);
    }
    if ![min_x, max_x, min_y, max_y].into_iter().all(f64::is_finite) {
        return Err(area_error(
            "raster.area.coordinate",
            "normalized area bounds are not finite",
        ));
    }
    let x0 = min_x.floor().clamp(0.0, f64::from(width)) as usize;
    let x1 = max_x.ceil().clamp(0.0, f64::from(width)) as usize;
    let y0 = (min_y.floor().clamp(0.0, f64::from(height)) as usize).max(region.y0 as usize);
    let y1 = (max_y.ceil().clamp(0.0, f64::from(height)) as usize).min(region.y1 as usize);
    if x0 >= x1 || y0 >= y1 {
        return Ok(());
    }
    let crop_width = x1 - x0;
    let crop_height = y1 - y0;
    let mut rows: Vec<Vec<AreaRowPiece>> = Vec::new();
    rows.try_reserve_exact(crop_height)
        .map_err(|_| area_error("raster.allocation", "area row-bin allocation failed"))?;
    rows.resize_with(crop_height, Vec::new);
    for shape in shapes {
        work.check()?;
        let outer = shape.first().ok_or(area_error(
            "raster.area.shape",
            "normalized area shape is empty",
        ))?;
        let outer_area = area_signed_contour(outer, work)?;
        if !outer_area.is_finite() || outer_area == 0.0 {
            return Err(area_error(
                "raster.area.shape",
                "normalized outer contour has no finite area",
            ));
        }
        let outer_sign = outer_area.signum();
        for contour in shape {
            if contour.len() < 3 {
                return Err(area_error(
                    "raster.area.shape",
                    "normalized area contour has fewer than three vertices",
                ));
            }
            for index in 0..contour.len() {
                if index & 1023 == 0 {
                    work.check()?;
                }
                let a = contour[index];
                let b = contour[(index + 1) % contour.len()];
                if a[1] == b[1] {
                    continue;
                }
                let low = a[1].min(b[1]);
                let high = a[1].max(b[1]);
                let first = low.floor().max(y0 as f64).min(y1 as f64) as usize;
                let last = high.ceil().max(y0 as f64).min(y1 as f64) as usize;
                let sign = if b[1] > a[1] { -outer_sign } else { outer_sign };
                for row in first..last {
                    work.check()?;
                    let ya = low.max(row as f64);
                    let yb = high.min((row + 1) as f64);
                    if yb <= ya {
                        continue;
                    }
                    let slope = (b[0] - a[0]) / (b[1] - a[1]);
                    let xa = a[0] + (ya - a[1]) * slope;
                    let xb = a[0] + (yb - a[1]) * slope;
                    if !xa.is_finite() || !xb.is_finite() {
                        return Err(area_error(
                            "raster.area.coordinate",
                            "area row edge is not finite",
                        ));
                    }
                    let bin = &mut rows[row - y0];
                    bin.try_reserve(1).map_err(|_| {
                        area_error("raster.allocation", "area row-piece allocation failed")
                    })?;
                    bin.push(AreaRowPiece {
                        x0: xa,
                        x1: xb,
                        height: yb - ya,
                        sign,
                    });
                }
            }
        }
    }
    let mut partial = Vec::new();
    partial
        .try_reserve_exact(crop_width)
        .map_err(|_| area_error("raster.allocation", "area partial-row allocation failed"))?;
    partial.resize(crop_width, AreaSum::default());
    let mut events = Vec::new();
    events
        .try_reserve_exact(crop_width + 1)
        .map_err(|_| area_error("raster.allocation", "area prefix-row allocation failed"))?;
    events.resize(crop_width + 1, AreaSum::default());
    for (row, pieces) in rows.iter().enumerate() {
        work.check()?;
        if pieces.is_empty() {
            continue;
        }
        let left = pieces
            .iter()
            .map(|piece| piece.x0.min(piece.x1))
            .fold(f64::INFINITY, f64::min);
        let right = pieces
            .iter()
            .map(|piece| piece.x0.max(piece.x1))
            .fold(f64::NEG_INFINITY, f64::max);
        let start = left.floor().max(x0 as f64).min(x1 as f64) as usize;
        let end = right.ceil().max(x0 as f64).min(x1 as f64) as usize;
        if start >= end {
            continue;
        }
        for piece in pieces {
            let first = piece.x0.min(piece.x1).floor().max(x0 as f64).min(x1 as f64) as usize;
            let last = piece.x0.max(piece.x1).ceil().max(x0 as f64).min(x1 as f64) as usize;
            for x in first..last {
                if x & 1023 == 0 {
                    work.check()?;
                }
                partial[x - x0].add(piece.sign * area_edge_right(*piece, x as f64));
            }
            if last < x1 {
                events[last - x0].add(piece.sign * piece.height);
            }
        }
        let mut prefix = AreaSum::default();
        for x in start..end {
            if x & 1023 == 0 {
                work.check()?;
            }
            prefix.add(events[x - x0].value());
            let mut sum = partial[x - x0];
            sum.add(prefix.value());
            let raw = sum.value();
            let roundoff = 64.0 * f64::EPSILON * (1.0 + sum.absolute + prefix.absolute);
            if !raw.is_finite() || raw < -roundoff || raw > 1.0 + roundoff {
                return Err(area_error(
                    "raster.area.coverage",
                    "geometric pixel area is outside one pixel",
                ));
            }
            let coverage = raw.clamp(0.0, 1.0);
            if coverage > 0.0 && x >= region.x0 as usize && x < region.x1 as usize {
                paint(
                    (y0 + row - region.y0 as usize) * region.width() as usize
                        + (x - region.x0 as usize),
                    coverage,
                );
            }
            partial[x - x0] = AreaSum::default();
            events[x - x0] = AreaSum::default();
        }
        events[end - x0] = AreaSum::default();
    }
    Ok(())
}

/// Paints one typed shape after independent fill normalization with its original ordered paint.
///
/// # Errors
/// Returns cancellation, precision, allocation, or area diagnostics without publishing a final surface.
#[expect(
    clippy::too_many_arguments,
    reason = "ordered paint retains explicit target, paint, work, and omission state"
)]
fn paint_ordered_primitive(
    pixels: &mut Vec<PremultipliedLinearPixel>,
    raw: RawAreaPrimitive,
    width: u32,
    height: u32,
    clip: Option<[f64; 4]>,
    color: &ColorValue,
    opacity: f64,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(), RenderError> {
    let shapes = normalize_owned_and_union(
        [raw],
        clip,
        work,
        omissions,
        Some(area_visible_bounds(width, height, clip)),
    )?;
    for_each_area_pixel(&shapes, width, height, work, |index, coverage| {
        pixels.paint_shape(index, coverage, color, opacity)
    })
}

/// Paints a contiguous uniform-ink run after opaque union or translucent coverage-depth integration.
///
/// # Errors
/// Returns cancellation, precision, allocation, or area diagnostics before exposing a final raster.
#[expect(
    clippy::too_many_arguments,
    reason = "opaque union retains explicit target, transform, work, and omission state"
)]
fn paint_opaque_run(
    pixels: &mut Vec<PremultipliedLinearPixel>,
    outputs: &[&RenderOutputLayer],
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(), RenderError> {
    if layer.color.alpha > 0.0 && layer.color.alpha < 1.0 && !outputs.is_empty() {
        let (levels, units) =
            coverage_depth::prepare(outputs, width, height, transform, clip, work, omissions)?;
        let mut prepared = PreparedAreaLayer {
            paints: Vec::new(),
            sampled: None,
            opacity: 1.0,
        };
        prepared.push_depths(levels, &layer.color, 1.0)?;
        prepared.paint_band(pixels, width, height, 0, height, work)?;
        for _ in 0..units {
            work.primitive();
        }
        return Ok(());
    }
    let (unioned, units) =
        prepare_opaque_run(outputs, width, height, transform, clip, work, omissions)?;
    paint_prepared_opaque_run(pixels, &unioned, units, layer, width, height, work)
}

/// Integrates one solid union at authored paint alpha before reporting logical progress.
/// Channel opacity belongs to the completed layer; translucent paint retains geometric multiplicity.
/// # Errors
/// Returns area-integration allocation, numeric, resource or cancellation diagnostics; partial
/// private pixels are discarded by the caller's existing single complete-stroke retry boundary.
fn paint_prepared_opaque_run<P: RasterPixelSink>(
    pixels: &mut P,
    unioned: &AreaShapes,
    units: usize,
    layer: &RenderLayer,
    width: u32,
    height: u32,
    work: &mut RasterWork<'_>,
) -> Result<(), RenderError> {
    for_each_area_pixel(unioned, width, height, work, |index, coverage| {
        pixels.paint_shape(index, coverage, &layer.color, 1.0)
    })?;
    for _ in 0..units {
        work.primitive();
    }
    Ok(())
}

/// Transforms, flattens, and unions one opaque run once in the complete target coordinates.
///
/// # Errors
/// Returns shared request-wide precision, edge, Boolean-work, cancellation, or allocation errors.
fn prepare_opaque_run(
    outputs: &[&RenderOutputLayer],
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(AreaShapes, usize), RenderError> {
    if outputs.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut raw = Vec::new();
    let mut units = 0_usize;
    let visible = area_visible_bounds(width, height, clip);
    for output in outputs {
        units = units
            .checked_add(for_each_area_primitive(
                output.geometry(),
                transform,
                visible,
                work,
                |_, primitive, work| {
                    work.check()?;
                    raw.try_reserve(1).map_err(|_| {
                        area_error(
                            "raster.allocation",
                            "opaque primitive list allocation failed",
                        )
                    })?;
                    raw.push(primitive);
                    Ok(())
                },
            )?)
            .ok_or(area_error(
                "raster.area.work",
                "opaque primitive progress count overflows",
            ))?;
    }
    let unioned = normalize_owned_and_union(raw, clip, work, omissions, Some(visible))?;
    Ok((unioned, units))
}

/// Retains normalized local paint in order and applies channel opacity once after band integration.
pub(super) struct PreparedAreaLayer {
    paints: Vec<PreparedAreaPaint>,
    sampled: Option<streaming_png::PreparedSampledLayer>,
    opacity: f64,
}

/// Associates one normalized primitive or opaque union with its original channel paint.
struct PreparedAreaPaint {
    shapes: AreaShapes,
    color: ColorValue,
    opacity: f64,
    /// Nested geometric footprints beyond depth one for uniform channel-owned ink.
    extra_depths: Vec<AreaShapes>,
}

impl PreparedAreaPaint {
    /// Adds nested geometric coverage with its analytic source-over depth weight, then paints once.
    /// The temporary field covers only the requested band/crop; geometry remains global.
    /// # Errors
    /// Returns cancellation, fallible allocation or the unchanged area-integration diagnostic.
    fn paint_region(
        &self,
        pixels: &mut Vec<PremultipliedLinearPixel>,
        width: u32,
        height: u32,
        region: PixelRegion,
        work: &mut RasterWork<'_>,
    ) -> Result<(), RenderError> {
        if self.extra_depths.is_empty() {
            return for_each_area_pixel_in_region(
                &self.shapes,
                width,
                height,
                region,
                work,
                |index, coverage| pixels.paint_shape(index, coverage, &self.color, self.opacity),
            );
        }
        let mut alpha = reserve_raster_buffer(pixels.len())?;
        alpha.resize(pixels.len(), 0.0_f64);
        let mut weight = self.color.alpha * self.opacity;
        for shapes in std::iter::once(&self.shapes).chain(&self.extra_depths) {
            work.check()?;
            for_each_area_pixel_in_region(
                shapes,
                width,
                height,
                region,
                work,
                |index, coverage| alpha[index] += coverage * weight,
            )?;
            weight *= 1.0 - self.color.alpha * self.opacity;
        }
        let mut opaque_color = self.color.clone();
        opaque_color.alpha = 1.0;
        for (index, coverage) in alpha.into_iter().enumerate() {
            if index & 1023 == 0 {
                work.check()?;
            }
            if coverage > 0.0 {
                pixels.paint_shape(index, coverage.min(1.0), &opaque_color, 1.0);
            }
        }
        Ok(())
    }
}

impl PreparedAreaLayer {
    /// Appends a normalized paint through fallible reservation, preserving ordering and empty runs.
    ///
    /// # Errors
    /// Returns an allocation diagnostic before adding this paint.
    fn push(
        &mut self,
        shapes: AreaShapes,
        color: &ColorValue,
        opacity: f64,
    ) -> Result<(), RenderError> {
        if !shapes.is_empty() {
            self.paints.try_reserve(1).map_err(|_| {
                area_error("raster.allocation", "prepared area paint allocation failed")
            })?;
            self.paints.push(PreparedAreaPaint {
                shapes,
                color: color.clone(),
                opacity,
                extra_depths: Vec::new(),
            });
        }
        Ok(())
    }

    /// Normalizes one contiguous uniform-ink run with depth or opaque-union semantics.
    /// # Errors
    /// Returns unchanged shared preparation, resource, precision, cancellation or allocation errors.
    #[expect(
        clippy::too_many_arguments,
        reason = "uniform run shares complete target and request ledgers"
    )]
    fn append_uniform_run(
        &mut self,
        outputs: &[&RenderOutputLayer],
        layer: &RenderLayer,
        width: u32,
        height: u32,
        transform: CanonicalRasterTransform,
        clip: Option<[f64; 4]>,
        work: &mut RasterWork<'_>,
        omissions: &mut AreaOmissionBudget,
    ) -> Result<(), RenderError> {
        if outputs.is_empty() {
            return Ok(());
        }
        if layer.color.alpha > 0.0 && layer.color.alpha < 1.0 {
            let (levels, _) =
                coverage_depth::prepare(outputs, width, height, transform, clip, work, omissions)?;
            self.push_depths(levels, &layer.color, 1.0)
        } else {
            let (shapes, _) =
                prepare_opaque_run(outputs, width, height, transform, clip, work, omissions)?;
            self.push(shapes, &layer.color, 1.0)
        }
    }

    /// Retains one uniform ink run as nested coverage levels, preserving true overlap buildup.
    /// # Errors
    /// Returns allocation diagnostics before publishing any prepared geometry.
    fn push_depths(
        &mut self,
        mut levels: Vec<AreaShapes>,
        color: &ColorValue,
        opacity: f64,
    ) -> Result<(), RenderError> {
        if levels.is_empty() {
            return Ok(());
        }
        let first = levels.remove(0);
        self.push(first, color, opacity)?;
        if let Some(paint) = self.paints.last_mut() {
            paint.extra_depths = levels;
        }
        Ok(())
    }

    /// Reports retained vector capacity for geometry diagnostics, excluding allocator metadata.
    pub(super) fn storage_bytes(&self) -> usize {
        self.pilot_storage()
            .map_or(usize::MAX, |(bytes, _, _)| bytes)
    }

    /// Paints one band using global row arithmetic and local pixel storage without renormalizing.
    ///
    /// # Errors
    /// Returns cancellation or geometric integration/allocation errors before exposing a band.
    pub(super) fn paint_band(
        &self,
        pixels: &mut Vec<PremultipliedLinearPixel>,
        width: u32,
        height: u32,
        first_row: u32,
        end_row: u32,
        work: &mut RasterWork<'_>,
    ) -> Result<(), RenderError> {
        if let Some(sampled) = &self.sampled {
            return sampled.paint_region(
                pixels,
                PixelRegion {
                    x0: 0,
                    x1: width,
                    y0: first_row,
                    y1: end_row,
                },
                work,
            );
        }
        for paint in &self.paints {
            work.check()?;
            paint.paint_region(
                pixels,
                width,
                height,
                PixelRegion {
                    x0: 0,
                    y0: first_row,
                    x1: width,
                    y1: end_row,
                },
                work,
            )?;
        }
        apply_plate_opacity(pixels, self.opacity, work)
    }
    /// Paints a checked local crop without preparation, geometry changes or edge/Boolean charges.
    /// # Errors
    /// Returns cancellation, local allocation or unchanged area integration diagnostics.
    pub(super) fn paint_region(
        &self,
        pixels: &mut Vec<PremultipliedLinearPixel>,
        width: u32,
        height: u32,
        region: PixelRegion,
        work: &mut RasterWork<'_>,
    ) -> Result<(), RenderError> {
        if let Some(sampled) = &self.sampled {
            return sampled.paint_region(pixels, region, work);
        }
        for paint in &self.paints {
            work.check()?;
            paint.paint_region(pixels, width, height, region, work)?;
        }
        apply_plate_opacity(pixels, self.opacity, work)
    }

    /// Counts actual retained vector capacity and normalized cardinalities with checked arithmetic.
    /// # Errors
    /// Returns estimated-payload overflow rather than saturating an admission measurement.
    pub(super) fn pilot_storage(&self) -> Result<(usize, usize, usize), RenderError> {
        if let Some(sampled) = &self.sampled {
            return sampled.storage();
        }
        let mut bytes = self
            .paints
            .capacity()
            .checked_mul(std::mem::size_of::<PreparedAreaPaint>())
            .ok_or(area_error(
                "raster.crop.memory",
                "prepared capacity overflows",
            ))?;
        let mut edges = 0usize;
        for paint in &self.paints {
            bytes = pilot_add_capacity(
                bytes,
                paint.shapes.capacity(),
                std::mem::size_of::<AreaShape>(),
            )?;
            bytes = pilot_add_capacity(
                bytes,
                paint.extra_depths.capacity(),
                std::mem::size_of::<AreaShapes>(),
            )?;
            for level in &paint.extra_depths {
                bytes =
                    pilot_add_capacity(bytes, level.capacity(), std::mem::size_of::<AreaShape>())?;
            }
            for shape in std::iter::once(&paint.shapes)
                .chain(&paint.extra_depths)
                .flatten()
            {
                bytes = pilot_add_capacity(
                    bytes,
                    shape.capacity(),
                    std::mem::size_of::<AreaContour>(),
                )?;
                for contour in shape {
                    bytes = pilot_add_capacity(
                        bytes,
                        contour.capacity(),
                        std::mem::size_of::<AreaPoint>(),
                    )?;
                    edges = edges.checked_add(contour.len()).ok_or(area_error(
                        "raster.crop.memory",
                        "prepared edge count overflows",
                    ))?;
                }
            }
        }
        Ok((bytes, self.paints.len(), edges))
    }

    /// Estimates the worst single paint's row-bin growth/transient and original global-X scratch.
    /// P counts all Y-clipped edge spans without X culling; m<=min(H,P). Twice the current-toolchain
    /// capacity estimate covers growth/reallocation payload, not portable allocator metadata/RSS.
    /// # Errors
    /// Returns cancellation or checked-memory overflow before any worker dispatch.
    pub(super) fn pilot_scratch(
        &self,
        width: u32,
        height: u32,
        region: PixelRegion,
        work: &RasterWork<'_>,
    ) -> Result<usize, RenderError> {
        if let Some(sampled) = &self.sampled {
            return sampled.scratch(work);
        }
        let mut maximum = 0;
        for paint in &self.paints {
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut pieces = 0usize;
            for contour in std::iter::once(&paint.shapes)
                .chain(&paint.extra_depths)
                .flatten()
                .flatten()
            {
                for index in 0..contour.len() {
                    if index & 1023 == 0 {
                        work.check()?;
                    }
                    let a = contour[index];
                    let b = contour[(index + 1) % contour.len()];
                    min_x = min_x.min(a[0]);
                    max_x = max_x.max(a[0]);
                    if a[1] == b[1] {
                        continue;
                    }
                    let first = a[1]
                        .min(b[1])
                        .floor()
                        .clamp(f64::from(region.y0), f64::from(region.y1))
                        as usize;
                    let last = a[1]
                        .max(b[1])
                        .ceil()
                        .clamp(f64::from(region.y0), f64::from(region.y1))
                        as usize;
                    pieces = pieces
                        .checked_add(last - first)
                        .ok_or(area_error("raster.crop.memory", "row span count overflows"))?;
                }
            }
            let span = if min_x.is_finite() && max_x.is_finite() {
                (max_x.ceil().clamp(0.0, f64::from(width)) as usize)
                    - (min_x.floor().clamp(0.0, f64::from(width)) as usize)
            } else {
                0
            };
            let rows = region.height().min(height) as usize;
            let nonempty = rows.min(pieces);
            let mut bytes = pilot_add_capacity(0, rows, std::mem::size_of::<Vec<AreaRowPiece>>())?;
            let capacity = pieces
                .checked_add(nonempty)
                .and_then(|x| x.checked_mul(4))
                .ok_or(area_error("raster.crop.memory", "bin capacity overflows"))?;
            bytes = pilot_add_capacity(bytes, capacity, std::mem::size_of::<AreaRowPiece>())?;
            let sums = span
                .checked_mul(2)
                .and_then(|x| x.checked_add(1))
                .ok_or(area_error(
                    "raster.crop.memory",
                    "global X scratch overflows",
                ))?;
            bytes = pilot_add_capacity(bytes, sums, std::mem::size_of::<AreaSum>())?;
            if !paint.extra_depths.is_empty() {
                let count = (region.width() as usize)
                    .checked_mul(region.height() as usize)
                    .ok_or(area_error(
                        "raster.crop.memory",
                        "coverage scratch count overflows",
                    ))?;
                bytes = pilot_add_capacity(bytes, count, std::mem::size_of::<f64>())?;
            }
            maximum = maximum.max(bytes);
        }
        Ok(maximum)
    }
}

/// Adds actual/estimated vector payload with checked platform arithmetic, excluding allocator metadata.
/// # Errors
/// Returns raster.crop.memory when a count, element size or cumulative byte sum overflows.
fn pilot_add_capacity(bytes: usize, count: usize, size: usize) -> Result<usize, RenderError> {
    count
        .checked_mul(size)
        .and_then(|n| bytes.checked_add(n))
        .ok_or(area_error(
            "raster.crop.memory",
            "estimated payload overflows",
        ))
}

/// Attempts private layer preparation, retaining successful ordinary and complete-stroke routes.
/// Only a remaining typed final-split budget failure enables one finer-grid attempt.
/// Failed pixels/paints and their approximation ledger drop before source-free full materialization.
/// All attempts share the edge and Boolean allowances. Each retry suppresses logical progress
/// already reported by discarded attempts.
/// # Errors
/// Returns the original error when no recovery applies, a cancellation or storage error during
/// recovery, or the error from the last eligible attempt.
fn with_complete_stroke_retry<T>(
    layer: &RenderLayer,
    work: &mut RasterWork<'_>,
    mut attempt: impl FnMut(
        &RenderLayer,
        &mut RasterWork<'_>,
        &mut AreaOmissionBudget,
    ) -> Result<T, RenderError>,
) -> Result<T, RenderError> {
    let started_units = work.completed_units;
    let mut omissions = AreaOmissionBudget::default();
    let failure = match attempt(layer, work, &mut omissions) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if omissions.2.is_none() {
        return Err(failure);
    }
    let previous_suppression = work.suppressed_retry_units;
    let previous_refinement = work.refine_final_overlay;
    let result = (|| {
        work.check()?;
        let restored = materialization::complete_restricted_stroke_layer(layer, work.is_cancelled)?;
        let mut failure = failure;
        if let Some(restored) = &restored {
            work.suppressed_retry_units = work.completed_units.saturating_sub(started_units);
            omissions = AreaOmissionBudget::default();
            match attempt(restored, work, &mut omissions) {
                Ok(value) => return Ok(value),
                Err(error) => failure = error,
            }
        }
        if omissions.2 != Some(AreaFailureKind::FinalSplitCertificateBudget) {
            return Err(failure);
        }
        work.check()?;
        work.suppressed_retry_units = work.completed_units.saturating_sub(started_units);
        work.refine_final_overlay = true;
        attempt(
            restored.as_ref().unwrap_or(layer),
            work,
            &mut AreaOmissionBudget::default(),
        )
    })();
    work.refine_final_overlay = previous_refinement;
    work.suppressed_retry_units = previous_suppression;
    result
}

/// Prepares one complete-target AA layer before any streaming encoder receives bytes.
/// Passing Canvas geometry stays borrowed; a typed split-budget rejection permits one frozen retry.
/// # Errors
/// Returns the unchanged preparation, cumulative work, cancellation or checked restoration error.
pub(super) fn prepare_area_layer(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    work: &mut RasterWork<'_>,
) -> Result<PreparedAreaLayer, RenderError> {
    prepare_area_layer_with_clip(layer, width, height, transform, None, work)
}

/// Prepares one root under its original full-canvas clip and cumulative retry/work authority.
/// Native streaming passes None through its wrapper; diagnostic Main uses the actual preview clip.
/// # Errors
/// Returns unchanged preparation, allocation, precision, cancellation or cumulative work errors.
pub(super) fn prepare_area_layer_with_clip(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
) -> Result<PreparedAreaLayer, RenderError> {
    with_complete_stroke_retry(layer, work, |layer, work, omissions| {
        prepare_area_layer_once(layer, width, height, transform, clip, work, omissions)
    })
}

/// Prepares full-root geometry while retaining, rather than publishing, its ordered charges.
/// Only later complete-region replay grants certification. Extra preparation work and local errors
/// can precede a cumulative debt failure on this opt-in path; ordinary eager callers stay unchanged.
/// # Errors
/// Returns local geometry, independent numeric, allocation, cancellation or consumed-work errors.
pub(super) fn prepare_retained_area_layer(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: [f64; 4],
    work: &mut RasterWork<'_>,
) -> Result<(PreparedAreaLayer, AreaDebtLedger), RenderError> {
    let mut budget = AreaOmissionBudget {
        3: Some(AreaDebtLedger::default()),
        ..Default::default()
    };
    let prepared = prepare_area_layer_once(
        layer,
        width,
        height,
        transform,
        Some(clip),
        work,
        &mut budget,
    )?;
    Ok((
        prepared,
        budget.3.take().expect("retained collector exists"),
    ))
}

/// Rasterizes a private AA layer through ordinary, complete-stroke and bounded final-refinement routes.
/// Passing former routes remain unchanged; only a remaining final split-budget failure refines.
/// Successful layers preserve original paint order and every consumed request-wide work unit.
/// # Errors
/// Propagates unchanged raster/precision/resource errors or source-free restoration failures.
pub(super) fn rasterize_area_layer(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    with_complete_stroke_retry(layer, work, |layer, work, omissions| {
        rasterize_area_layer_once(layer, width, height, transform, clip, work, omissions)
    })
}

/// Stores only the final opaque union's once-emitted geometric coverage, before channel opacity.
/// Other geometry walkers never receive this sink; overlapping input marks have already been unioned.
struct OpaqueCoveragePixels(Vec<f64>);

impl RasterPixelSink for OpaqueCoveragePixels {
    const IS_OCCUPANCY: bool = false;

    /// Records one final union coverage; the shared opaque union walker emits closed shapes only.
    /// # Panics
    /// Panics only if the checked target walker supplies an index outside its pixel extent.
    fn paint_ellipse(&mut self, index: usize, coverage: f64, _color: &ColorValue, _opacity: f64) {
        self.0[index] = coverage;
    }

    /// Records the same scalar consumed by the original RGBA shape source-over operation.
    /// # Panics
    /// Panics only if the checked target walker supplies an index outside its pixel extent.
    fn paint_shape(&mut self, index: usize, coverage: f64, _color: &ColorValue, _opacity: f64) {
        self.0[index] = coverage;
    }
}

/// Uses the existing complete-stroke retry and whole-opaque union to retain exact pre-opacity area.
/// The caller has checked opaque eligibility; a declined layer returns `None` without geometry work.
/// # Errors
/// Returns the same allocation, precision, cumulative work and cancellation diagnostics as RGBA.
pub(super) fn rasterize_area_coverage_layer(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
) -> Result<Option<Vec<f64>>, RenderError> {
    if work.antialiasing != RasterAntialiasing::On {
        return Ok(None);
    }
    with_complete_stroke_retry(layer, work, |layer, work, omissions| {
        let Some(outputs) = whole_opaque_layer_outputs(layer, work)? else {
            return Ok(None);
        };
        rasterize_whole_opaque_run(
            layer,
            &outputs,
            width,
            height,
            transform,
            clip,
            work,
            omissions,
            || {
                let count = raster_pixel_count(width, height)?;
                let mut coverage = reserve_raster_buffer(count)?;
                coverage.resize(count, 0.0);
                Ok(OpaqueCoveragePixels(coverage))
            },
        )
        .map(|pixels| Some(pixels.0))
    })
}

/// Shares opaque geometry preparation, final area integration, ledgers and progress across storage.
/// Allocation occurs at the same post-preparation boundary for full RGBA and exact scalar coverage.
/// # Errors
/// Returns the original checked union, allocation, area-integration and cancellation diagnostics.
#[expect(
    clippy::too_many_arguments,
    reason = "opaque geometry authority and output allocation remain explicit"
)]
fn rasterize_whole_opaque_run<P: RasterPixelSink>(
    layer: &RenderLayer,
    outputs: &[&RenderOutputLayer],
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    allocate: impl FnOnce() -> Result<P, RenderError>,
) -> Result<P, RenderError> {
    let (unioned, units) =
        prepare_opaque_run(outputs, width, height, transform, clip, work, omissions)?;
    work.check()?;
    let mut pixels = allocate()?;
    paint_prepared_opaque_run(&mut pixels, &unioned, units, layer, width, height, work)?;
    Ok(pixels)
}

/// Prepares one visible layer with opaque unions, uniform-ink depth fields and ordered sampled paint.
///
/// The complete target determines circle tessellation and all Boolean adapters. Each layer retains
/// one omission budget across its entire original traversal; bands never participate in preparation.
/// A certified disjoint same-ink mark partition measures combined coverage before channel opacity.
///
/// # Errors
/// Returns cancellation, shared edge/Boolean/precision limits, or fallible allocation failures.
fn prepare_area_layer_once(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<PreparedAreaLayer, RenderError> {
    if work.antialiasing == RasterAntialiasing::Off {
        return Ok(PreparedAreaLayer {
            paints: Vec::new(),
            sampled: Some(streaming_png::PreparedSampledLayer::new(
                layer, width, height, transform, clip, work,
            )?),
            opacity: 1.0,
        });
    }
    let mut prepared = PreparedAreaLayer {
        paints: Vec::new(),
        sampled: None,
        opacity: layer.opacity,
    };
    if !layer.visible {
        return Ok(prepared);
    }
    // A disjoint same-ink partition has one coverage field even at fractional channel opacity.
    // Only the producer declares that invariant; sampled/translucent source paint stays ordered.
    if layer.has_disjoint_solid_partition() {
        let (shapes, _) = prepare_opaque_run(
            &[&layer.outputs[0]],
            width,
            height,
            transform,
            clip,
            work,
            omissions,
        )?;
        prepared.push(shapes, &layer.color, 1.0)?;
        return Ok(prepared);
    }
    let mut pending = Vec::new();
    for output in &layer.outputs {
        work.check()?;
        if output.primitive_paints().is_none() {
            pending.try_reserve(1).map_err(|_| {
                area_error("raster.allocation", "opaque output-run allocation failed")
            })?;
            pending.push(output);
            continue;
        }
        prepared.append_uniform_run(
            &pending, layer, width, height, transform, clip, work, omissions,
        )?;
        pending.clear();
        for_each_area_primitive(
            output.geometry(),
            transform,
            area_visible_bounds(width, height, clip),
            work,
            |index, raw, work| {
                let shapes = normalize_owned_and_union(
                    [raw],
                    clip,
                    work,
                    omissions,
                    Some(area_visible_bounds(width, height, clip)),
                )?;
                prepared.push(
                    shapes,
                    output_primitive_paint(layer, Some(output), index),
                    1.0,
                )
            },
        )?;
    }
    prepared.append_uniform_run(
        &pending, layer, width, height, transform, clip, work, omissions,
    )?;
    Ok(prepared)
}

/// Rasterizes one layer, deferring its pixel buffer until eligible whole-layer preparation finishes.
/// Uniformly opaque layers and certified disjoint same-ink partitions prepare one union; other
/// uniform translucent runs retain analytic coverage-depth fields and sampled colors retain order.
/// One caller-owned retry/work/omission ledger governs geometry, adapter and certificates.
/// # Errors
/// Returns the existing raster diagnostics. Eligible geometry/cancellation errors can precede a
/// pixel-allocation failure; failed preparation work is consumed and never refunded.
fn rasterize_area_layer_once(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    if let Some(outputs) = whole_opaque_layer_outputs(layer, work)? {
        let mut pixels = rasterize_whole_opaque_run(
            layer,
            &outputs,
            width,
            height,
            transform,
            clip,
            work,
            omissions,
            || {
                allocate_linear_pixels(
                    width,
                    height,
                    background_pixel(RasterBackground::Transparent),
                )
            },
        )?;
        apply_plate_opacity(&mut pixels, layer.opacity, work)?;
        return Ok(pixels);
    }
    if layer.visible
        && layer.color.alpha < 1.0
        && layer
            .outputs
            .iter()
            .all(|output| output.primitive_paints().is_none())
    {
        let prepared =
            prepare_area_layer_once(layer, width, height, transform, clip, work, omissions)?;
        let mut pixels = allocate_linear_pixels(
            width,
            height,
            background_pixel(RasterBackground::Transparent),
        )?;
        prepared.paint_band(&mut pixels, width, height, 0, height, work)?;
        for output in &layer.outputs {
            for _ in 0..output.geometry.primitive_count() {
                work.primitive();
            }
        }
        return Ok(pixels);
    }
    rasterize_area_layer_preallocated(layer, width, height, transform, clip, work, omissions)
}

/// Collects references for a visible opaque-paint layer independently of channel opacity.
/// Cancellation is polled during eligibility and reference collection; neither pass consumes
/// Boolean work or logical progress. Fractional paint uses separate depth preparation; channel
/// opacity does not affect local opaque-union admission.
/// Empty opaque outputs remain eligible transparent layers.
/// # Errors
/// Returns cancellation or reference-allocation failure before geometry or pixels are prepared.
fn whole_opaque_layer_outputs<'a>(
    layer: &'a RenderLayer,
    work: &RasterWork<'_>,
) -> Result<Option<Vec<&'a RenderOutputLayer>>, RenderError> {
    if !opaque_area_layer_eligible(layer, work)? {
        return Ok(None);
    }
    let mut outputs = Vec::new();
    outputs
        .try_reserve_exact(layer.outputs.len())
        .map_err(|_| area_error("raster.allocation", "opaque output-run allocation failed"))?;
    for output in &layer.outputs {
        work.check()?;
        outputs.push(output);
    }
    Ok(Some(outputs))
}

/// Owns the unchanged whole-union admission for both scalar and full RGBA area storage.
/// Channel opacity is independent; sampled or fractional paint and hidden layers decline.
/// # Errors
/// Returns cancellation while checking the original ordered outputs.
pub(super) fn opaque_area_layer_eligible(
    layer: &RenderLayer,
    work: &RasterWork<'_>,
) -> Result<bool, RenderError> {
    if !layer.visible || layer.color.alpha != 1.0 {
        return Ok(false);
    }
    for output in &layer.outputs {
        work.check()?;
        if output.primitive_paints().is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Rasterizes one layer with floating geometric AA, keeping ineligible paint in canonical order.
///
/// Eligible outputs form maximal contiguous runs; the model's cross-channel composition remains
/// outside this function. Preview clipping is a geometric rectangle before pixel-area integration.
///
/// # Errors
/// Returns target, cancellation, precision, allocation, flattening, or area diagnostics.
fn rasterize_area_layer_preallocated(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<Vec<PremultipliedLinearPixel>, RenderError> {
    let mut pixels = allocate_linear_pixels(
        width,
        height,
        background_pixel(RasterBackground::Transparent),
    )?;
    if !layer.visible {
        return Ok(pixels);
    }
    let mut pending: Vec<&RenderOutputLayer> = Vec::new();
    for output in &layer.outputs {
        let eligible = output.primitive_paints().is_none();
        if eligible {
            pending.try_reserve(1).map_err(|_| {
                area_error("raster.allocation", "opaque output-run allocation failed")
            })?;
            pending.push(output);
            continue;
        }
        paint_opaque_run(
            &mut pixels,
            &pending,
            layer,
            width,
            height,
            transform,
            clip,
            work,
            omissions,
        )?;
        pending.clear();
        for_each_area_primitive(
            output.geometry(),
            transform,
            area_visible_bounds(width, height, clip),
            work,
            |index, primitive, work| {
                let color = output_primitive_paint(layer, Some(output), index);
                paint_ordered_primitive(
                    &mut pixels,
                    primitive,
                    width,
                    height,
                    clip,
                    color,
                    1.0,
                    work,
                    omissions,
                )
            },
        )?;
        // Zero-geometry primitives still count toward the original progress cardinality.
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
        for _ in 0..count {
            work.primitive();
        }
    }
    paint_opaque_run(
        &mut pixels,
        &pending,
        layer,
        width,
        height,
        transform,
        clip,
        work,
        omissions,
    )?;
    apply_plate_opacity(&mut pixels, layer.opacity, work)?;
    Ok(pixels)
}

/// Copies borrowed test inputs into the owned normalization path without changing product authority.
/// # Errors
/// Returns the same geometry, cancellation, precision or resource diagnostic as production.
#[cfg(test)]
fn normalize_and_union(
    raw: &[RawAreaPrimitive],
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
    visible: Option<[f64; 4]>,
) -> Result<AreaShapes, RenderError> {
    let owned = raw
        .iter()
        .map(|primitive| RawAreaPrimitive {
            shape: primitive.shape.clone(),
            fill_rule: primitive.fill_rule,
            omitted_area_bound: primitive.omitted_area_bound,
            incurred_area_error_bound: primitive.incurred_area_error_bound,
        })
        .collect::<Vec<_>>();
    normalize_owned_and_union(owned, clip, work, omissions, visible)
}

#[cfg(test)]
#[path = "area_raster_lifetime_tests.rs"]
mod lifetime_tests;

#[cfg(test)]
mod compact_coverage_tests {
    use super::*;

    /// Reuses the real bridged-hole witness and disjoint touching rectangle partitions.
    /// Scalar and original RGBA sinks must preserve raw premultiplied bits, holes and shared edges;
    /// explicit small final-union cells additionally exercise the existing partitioned graph path.
    /// # Panics
    /// Panics if a hole fills, shared edges lose/double area, or compact decoding changes any f64 bit.
    #[test]
    fn compact_coverage_holes_and_touching_partition_edges_match_rgba() {
        let layer = allocation_lifetime_tests::layer();
        let mut ordinary_work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let rgba = rasterize_area_layer(
            &layer,
            19,
            13,
            CanonicalRasterTransform::native(),
            Some([0.0, 0.0, 19.0, 13.0]),
            &mut ordinary_work,
        )
        .unwrap();
        let mut compact_work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let coverage = rasterize_area_coverage_layer(
            &layer,
            19,
            13,
            CanonicalRasterTransform::native(),
            Some([0.0, 0.0, 19.0, 13.0]),
            &mut compact_work,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            coverage[3 * 19 + 3],
            0.0,
            "bridged contour retains a real interior hole"
        );
        assert_eq!(compact_work.remaining_edges, ordinary_work.remaining_edges);
        assert_eq!(
            compact_work.remaining_boolean_operations,
            ordinary_work.remaining_boolean_operations
        );
        let bits = |pixel: PremultipliedLinearPixel| {
            [
                pixel.red.to_bits(),
                pixel.green.to_bits(),
                pixel.blue.to_bits(),
                pixel.alpha.to_bits(),
            ]
        };
        for (expected, coverage) in rgba.iter().zip(&coverage) {
            assert_eq!(
                bits(opaque_coverage_pixel(*coverage, &layer.color)),
                bits(*expected)
            );
        }
        let rectangle = |left, top, right, bottom| RawAreaPrimitive {
            shape: vec![vec![
                [left, top],
                [right, top],
                [right, bottom],
                [left, bottom],
            ]],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        };
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let shapes = normalize_owned_and_union_with_partition(
            vec![rectangle(0.0, 0.0, 4.0, 8.0), rectangle(4.0, 0.0, 8.0, 8.0)],
            Some([0.0, 0.0, 8.0, 8.0]),
            &mut work,
            &mut AreaOmissionBudget::default(),
            Some([0.0, 0.0, 8.0, 8.0]),
            Some(4.0),
        )
        .unwrap();
        let mut rgba =
            allocate_linear_pixels(8, 8, background_pixel(RasterBackground::Transparent)).unwrap();
        paint_prepared_opaque_run(&mut rgba, &shapes, 2, &layer, 8, 8, &mut work).unwrap();
        let mut compact = OpaqueCoveragePixels(vec![0.0; 64]);
        paint_prepared_opaque_run(&mut compact, &shapes, 2, &layer, 8, 8, &mut work).unwrap();
        for (expected, coverage) in rgba.iter().zip(&compact.0) {
            assert_eq!(*coverage, 1.0);
            assert_eq!(
                bits(opaque_coverage_pixel(*coverage, &layer.color)),
                bits(*expected)
            );
        }
    }
}

#[cfg(test)]
mod allocation_lifetime_tests {
    use super::*;
    use toniator_domain::PatternMechanismId;
    use toniator_geometry::*;

    /// Supplies bridged holes, overlapping marks, an intentional zero-radius primitive and empty slots.
    /// # Panics
    /// Panics only if the finite canonical fixture fails public geometry/layer admission.
    pub(crate) fn layer() -> RenderLayer {
        let marks = [
            vec![
                (-2., -2.),
                (12., -2.),
                (12., 10.),
                (-2., 10.),
                (-2., -2.),
                (2., 2.),
                (2., 6.),
                (6., 6.),
                (6., 2.),
                (2., 2.),
                (-2., -2.),
            ],
            vec![(4., 1.), (9., 1.), (9., 5.), (4., 5.)],
        ]
        .into_iter()
        .enumerate()
        .map(|(ordinal, points)| {
            CanonicalMark::ClosedPath(
                CanonicalPathMark::new(
                    FamilySiteId {
                        mechanism_id: PatternMechanismId(1),
                        ordinal,
                    },
                    CurvePath::polyline(
                        points.into_iter().map(|(x, y)| Point2::new(x, y)).collect(),
                        PathClosure::Closed,
                    )
                    .unwrap(),
                    SiteScope::Canvas,
                    FamilySiteProvenance::Random {
                        candidate_ordinal: ordinal,
                        accepted_ordinal: ordinal,
                        exclusion_neighbor_ordinal: None,
                    },
                    CanonicalFillRule::NonZero,
                )
                .unwrap(),
            )
        })
        .chain([CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal: 2,
            },
            center: Point2::new(1., 1.),
            radius: 0.,
            scope: SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: 2,
                accepted_ordinal: 2,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::EvenOdd,
        }])
        .collect();
        RenderLayer::new_outputs(
            ChannelId(1),
            true,
            ColorValue {
                red: 0.2,
                green: 0.4,
                blue: 0.8,
                alpha: 1.,
            },
            1.,
            vec![
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(1),
                    GeometryOutput::CanonicalMarks(Vec::new()),
                    None,
                ),
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(2),
                    GeometryOutput::CanonicalMarks(marks),
                    None,
                ),
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(3),
                    GeometryOutput::CanonicalMarks(Vec::new()),
                    None,
                ),
            ],
        )
        .unwrap()
    }

    /// Compares actual fallback and deferred paths without rounding away f64 or ledger differences.
    /// # Panics
    /// Panics if pixels, certificates, consumed work or successful logical progress differ.
    fn assert_parity(
        layer: &RenderLayer,
        transform: CanonicalRasterTransform,
        clip: Option<[f64; 4]>,
    ) {
        let mut facts = Vec::new();
        for deferred in [false, true] {
            let progress = std::sync::Mutex::new(Vec::new());
            let report = |done, total| progress.lock().unwrap().push((done, total));
            let mut work = RasterWork::with_progress(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
                3,
                &report,
            );
            let mut omissions = AreaOmissionBudget::default();
            let pixels = if deferred {
                rasterize_area_layer_once(layer, 19, 13, transform, clip, &mut work, &mut omissions)
            } else {
                rasterize_area_layer_preallocated(
                    layer,
                    19,
                    13,
                    transform,
                    clip,
                    &mut work,
                    &mut omissions,
                )
            }
            .unwrap();
            let bits = pixels
                .iter()
                .map(|p| {
                    [
                        p.red.to_bits(),
                        p.green.to_bits(),
                        p.blue.to_bits(),
                        p.alpha.to_bits(),
                    ]
                })
                .collect::<Vec<_>>();
            let rgba = pixels_from_linear(19, 13, pixels, &|| false).unwrap();
            facts.push((
                bits,
                rgba.pixels().to_vec(),
                work.remaining_edges,
                work.remaining_boolean_operations,
                work.completed_units,
                work.suppressed_retry_units,
                omissions.total_bound().to_bits(),
                progress.into_inner().unwrap(),
            ));
        }
        assert_eq!(facts[0], facts[1]);
    }

    /// Preserves raw bits, bytes, ledgers and units across whole-layer union, empty slots and target phases.
    /// # Panics
    /// Panics on any changed prepared/preallocated result, including transparent empty unions.
    #[test]
    fn opaque_allocation_deferral_matches_preallocated_bits_work_and_progress() {
        let mut layer = layer();
        for (transform, clip) in [
            (CanonicalRasterTransform::native(), None),
            (
                CanonicalRasterTransform {
                    scale_x: 1.5,
                    scale_y: 1.5,
                    offset_x: -0.375,
                    offset_y: 0.625,
                },
                Some([0.125, 0.375, 17.875, 12.625]),
            ),
            (
                CanonicalRasterTransform {
                    scale_x: 1.75,
                    scale_y: 0.875,
                    offset_x: 0.,
                    offset_y: 0.,
                },
                None,
            ),
        ] {
            assert_parity(&layer, transform, clip);
        }
        layer.outputs.remove(1);
        assert_parity(&layer, CanonicalRasterTransform::native(), None);
        layer.outputs.clear();
        assert_parity(&layer, CanonicalRasterTransform::native(), None);
    }

    /// Keeps invisible, translucent-paint and independently painted outputs on the ordered path.
    /// Fractional channel opacity remains eligible for the opaque local union.
    /// # Panics
    /// Panics if a fallback becomes eligible or changes pixels/work/progress.
    #[test]
    fn opaque_allocation_deferral_preserves_ineligible_ordered_paths() {
        for kind in 0..4 {
            let mut layer = layer();
            match kind {
                0 => layer.visible = false,
                1 => layer.opacity = 0.5,
                2 => layer.color.alpha = 0.5,
                _ => {
                    layer.outputs[1].primitive_paints = Some(Arc::new(vec![layer.color.clone(); 3]))
                }
            }
            assert!(
                whole_opaque_layer_outputs(
                    &layer,
                    &RasterWork::new(
                        RasterizationLimits::default(),
                        RasterAntialiasing::On,
                        &|| false
                    )
                )
                .unwrap()
                .is_none()
                    == (kind != 1)
            );
            assert_parity(
                &layer,
                CanonicalRasterTransform::native(),
                Some([0.25, 0.5, 18.75, 12.5]),
            );
        }
    }

    /// Polls both reference passes and preserves failed resource work without exposing partial pixels.
    /// # Panics
    /// Panics if eligibility/collection ignores cancellation or resource errors refund/change work.
    #[test]
    fn opaque_allocation_deferral_preserves_cancellation_and_resource_failures() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let layer = layer();
        for stop in [0, 3, 4] {
            let polls = AtomicUsize::new(0);
            let cancel = || polls.fetch_add(1, Ordering::Relaxed) >= stop;
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &cancel,
            );
            assert_eq!(
                rasterize_area_layer_once(
                    &layer,
                    19,
                    13,
                    CanonicalRasterTransform::native(),
                    None,
                    &mut work,
                    &mut AreaOmissionBudget::default()
                )
                .unwrap_err()
                .path(),
                "evaluation.cancelled"
            );
            assert_eq!(work.completed_units, 0);
            assert_eq!(
                work.remaining_edges,
                RasterizationLimits::default().max_flattened_edges()
            );
            assert_eq!(
                work.remaining_boolean_operations,
                RasterizationLimits::default().max_boolean_operations()
            );
        }
        // With no outputs, preparation has no inner poll: the explicit pre-allocation poll is required.
        let mut empty = layer.clone();
        empty.outputs.clear();
        let mut cancelled = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| true,
        );
        assert_eq!(
            rasterize_area_layer_once(
                &empty,
                19,
                13,
                CanonicalRasterTransform::native(),
                None,
                &mut cancelled,
                &mut AreaOmissionBudget::default()
            )
            .unwrap_err()
            .path(),
            "evaluation.cancelled"
        );
        for limits in [
            RasterizationLimits::new(1).unwrap(),
            RasterizationLimits::default().with_max_boolean_operations(1),
        ] {
            let mut facts = Vec::new();
            for deferred in [false, true] {
                let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
                let mut omissions = AreaOmissionBudget::default();
                let err = if deferred {
                    rasterize_area_layer_once(
                        &layer,
                        19,
                        13,
                        CanonicalRasterTransform::native(),
                        None,
                        &mut work,
                        &mut omissions,
                    )
                } else {
                    rasterize_area_layer_preallocated(
                        &layer,
                        19,
                        13,
                        CanonicalRasterTransform::native(),
                        None,
                        &mut work,
                        &mut omissions,
                    )
                }
                .unwrap_err();
                facts.push((
                    err.path().to_string(),
                    work.remaining_edges,
                    work.remaining_boolean_operations,
                    work.completed_units,
                ));
            }
            assert_eq!(facts[0], facts[1]);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Encloses actual adapter readbacks across offsets, quantization ties and wide integer casts.
    /// # Panics
    /// Panics if any actual first or second grid readback escapes the outward operation intervals.
    #[test]
    fn visible_certificate_enclosure_contains_actual_adapter_roundtrips() {
        for (rect, scale) in [
            (
                FloatRect {
                    min_x: -200.0,
                    max_x: 10200.0,
                    min_y: -170.0,
                    max_y: 10200.0,
                },
                AREA_BOOLEAN_SCALE,
            ),
            (
                FloatRect {
                    min_x: -1.0e6,
                    max_x: 1.0e6,
                    min_y: -1.0e6,
                    max_y: 1.0e6,
                },
                AREA_BOOLEAN_SCALE,
            ),
            (
                FloatRect {
                    min_x: -10.0,
                    max_x: 30.0,
                    min_y: -20.0,
                    max_y: 40.0,
                },
                8.0,
            ),
        ] {
            let adapter =
                FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, scale)
                    .unwrap();
            let wide = if rect.max_x > 1.0e5 {
                999_999.123_456_789
            } else {
                1.0
            };
            for point in [
                [wide, wide],
                [0.0, 0.0],
                [0.0625, -0.0625],
                [0.1, 0.3],
                [1.0_f64.next_down(), 1.0_f64.next_up()],
                [20.25, 30.375],
            ] {
                let mut bounds = [point[0], point[1], point[0], point[1]];
                let mut actual = point;
                for _ in 0..2 {
                    let mapped = area_grid_readback_bounds(bounds, &adapter).unwrap();
                    actual = adapter.try_snap_to_grid(&actual).unwrap();
                    for axis in 0..2 {
                        assert!(mapped[axis] <= actual[axis] && actual[axis] <= mapped[axis + 2]);
                        bounds[axis] = bounds[axis].min(mapped[axis]);
                        bounds[axis + 2] = bounds[axis + 2].max(mapped[axis + 2]);
                        assert!(bounds[axis] <= point[axis] && point[axis] <= bounds[axis + 2]);
                    }
                }
            }
        }
    }

    /// Requires strict separation of every ring of both complete fills, including intermediate snaps.
    /// # Panics
    /// Panics if touching, uncertain, empty or one-sided fill evidence can waive a certificate.
    #[test]
    fn visible_certificate_scope_requires_both_complete_strictly_disjoint_fills() {
        let never = || false;
        let work = RasterWork::new(
            RasterizationLimits::new(100_000).unwrap(),
            RasterAntialiasing::On,
            &never,
        );
        let adapter = FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(
            FloatRect {
                min_x: -20.0,
                max_x: 20.0,
                min_y: -20.0,
                max_y: 20.0,
            },
            8.0,
        )
        .unwrap();
        let outside = vec![rectangle(2.0, 2.0, 3.0, 3.0)];
        let inside = vec![rectangle(0.25, 0.25, 0.75, 0.75)];
        let original = vec![outside.clone()];
        let scope = AreaNormalizationScope {
            original: &original,
            adapter: adapter.clone(),
            visible: [0.0, 0.0, 1.0, 1.0],
        };
        assert!(
            scope
                .proves_zero_visible_difference(&original, &work)
                .unwrap()
        );
        assert!(
            !scope
                .proves_zero_visible_difference(std::slice::from_ref(&inside), &work)
                .unwrap()
        );
        assert!(!scope.proves_zero_visible_difference(&[], &work).unwrap());
        for shape in [
            inside,
            vec![rectangle(1.0, 0.0, 2.0, 1.0)],
            vec![rectangle(1.01, 0.0, 2.0, 1.0)], // Actual 1/8-grid snap touches the ROI.
            vec![
                rectangle(2.0, 2.0, 3.0, 3.0),
                rectangle(0.25, 0.25, 0.75, 0.75),
            ],
            vec![vec![[f64::NAN, 2.0], [3.0, 2.0], [3.0, 3.0]]],
            vec![rectangle(21.0, 21.0, 22.0, 22.0)], // Outside the adapter's validated range.
        ] {
            let original = vec![shape];
            let scope = AreaNormalizationScope {
                original: &original,
                adapter: adapter.clone(),
                visible: [0.0, 0.0, 1.0, 1.0],
            };
            assert!(
                !scope
                    .proves_zero_visible_difference(&[outside.clone()], &work)
                    .unwrap()
            );
        }
        let cancelled = || true;
        let cancelled_work = RasterWork::new(
            RasterizationLimits::new(100_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        assert_eq!(
            scope
                .proves_zero_visible_difference(&original, &cancelled_work)
                .unwrap_err()
                .path(),
            "evaluation.cancelled"
        );
    }

    /// Omits only an offscreen normalization certificate, retaining exact geometry and charged work.
    /// # Panics
    /// Panics if global/intersecting certificates, incurred debt or collapsed loss lose authority.
    #[test]
    fn visible_certificate_scope_preserves_geometry_work_and_other_debt() {
        let never = || false;
        let limits = RasterizationLimits::new(100_000).unwrap();
        let shape = vec![vec![vec![
            [10.1, 10.1],
            [12.9, 11.3],
            [10.2, 12.7],
            [12.2, 10.4],
        ]]];
        let rect = FloatRect {
            min_x: 0.0,
            max_x: 20.0,
            min_y: 0.0,
            max_y: 20.0,
        };
        let mut global_work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut global_budget = AreaOmissionBudget::default();
        let global = area_overlay(
            &shape,
            rect,
            FillRule::NonZero,
            &mut global_work,
            &mut global_budget,
            None,
        )
        .unwrap();
        assert!(
            global_budget.total_bound() > 0.0,
            "fixture must exercise an actual split certificate"
        );
        let mut scoped_work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut scoped_budget = AreaOmissionBudget::default();
        let scoped = area_overlay(
            &shape,
            rect,
            FillRule::NonZero,
            &mut scoped_work,
            &mut scoped_budget,
            Some([0.0, 0.0, 1.0, 1.0]),
        )
        .unwrap();
        assert_eq!(global, scoped);
        assert_eq!(
            global_work.remaining_boolean_operations,
            scoped_work.remaining_boolean_operations
        );
        assert_eq!(scoped_budget.total_bound(), 0.0);
        let mut intersecting_work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut intersecting_budget = AreaOmissionBudget::default();
        assert_eq!(
            global,
            area_overlay(
                &shape,
                rect,
                FillRule::NonZero,
                &mut intersecting_work,
                &mut intersecting_budget,
                Some([10.0, 10.0, 13.0, 13.0])
            )
            .unwrap()
        );
        assert_eq!(
            global_budget.total_bound(),
            intersecting_budget.total_bound()
        );
        // The same cumulative ledger rejects a relevant split certificate, never a proven zero.
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut budget = AreaOmissionBudget::default();
        budget.record(MAX_OMITTED_PIXEL_AREA).unwrap();
        assert!(
            area_overlay(
                &shape,
                rect,
                FillRule::NonZero,
                &mut work,
                &mut budget,
                None
            )
            .is_err()
        );
        assert!(budget.2 == Some(AreaFailureKind::SplitCertificateBudget));
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut budget = AreaOmissionBudget::default();
        budget.record(MAX_OMITTED_PIXEL_AREA).unwrap();
        assert_eq!(
            global,
            area_overlay(
                &shape,
                rect,
                FillRule::NonZero,
                &mut work,
                &mut budget,
                Some([0.0, 0.0, 1.0, 1.0])
            )
            .unwrap()
        );
        assert_eq!(budget.total_bound(), MAX_OMITTED_PIXEL_AREA);
        assert!(budget.2.is_none());
        let empty = [RawAreaPrimitive {
            shape: Vec::new(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound: MAX_OMITTED_PIXEL_AREA * 2.0,
            incurred_area_error_bound: 0.0,
        }];
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        assert_eq!(
            normalize_and_union(
                &empty,
                None,
                &mut work,
                &mut AreaOmissionBudget::default(),
                Some([0.0, 0.0, 1.0, 1.0])
            )
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
        for visible in [None, Some([0.0, 0.0, 1.0, 1.0])] {
            let mut work = RasterWork::new(
                limits.with_max_boolean_operations(1),
                RasterAntialiasing::On,
                &never,
            );
            assert_eq!(
                area_overlay(
                    &shape,
                    rect,
                    FillRule::NonZero,
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                    visible
                )
                .unwrap_err()
                .path(),
                "raster.limits.boolean_operations"
            );
        }
        let raw = [RawAreaPrimitive {
            shape: shape[0].clone(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: MAX_OMITTED_PIXEL_AREA * 2.0,
        }];
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        assert_eq!(
            normalize_and_union(
                &raw,
                None,
                &mut work,
                &mut AreaOmissionBudget::default(),
                Some([0.0, 0.0, 1.0, 1.0])
            )
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
    }

    /// Compares the actual flattened Boolean adapter frame, including independent sampled-paint slots.
    /// # Panics
    /// Panics if retained geometry changes normalization extrema at native or anisotropic scale.
    #[test]
    fn construction_materialization_preserves_actual_area_adapter_rectangles() {
        use toniator_domain::{GuideDimensionId, PathStrokeStyle};
        use toniator_geometry::*;
        /// Builds the complete or certified outline fixture through the production geometry service.
        /// # Panics
        /// Panics on invalid finite fixture geometry.
        fn fixture(mode: ConstructionMode, bias: f64) -> (GeometryOutput, ConstructionMetrics) {
            let canvas = Bounds::new(Point2::new(0., 0.), Point2::new(32., 24.)).unwrap();
            let mut points = vec![Point2::new(4., 5.), Point2::new(-15., 5.)];
            points.extend((0..80).map(|i| Point2::new(-20. - i as f64 * 0.5, 6. + (i % 3) as f64)));
            points.extend([Point2::new(-15., 16.), Point2::new(27., 16.)]);
            let path = CurvePath::polyline(points, PathClosure::Open).unwrap();
            let mut profile = Vec::new();
            for (i, segment) in path.segments().iter().enumerate() {
                for parameter in [0., 1.] {
                    profile.push(StrokeProfileSample {
                        location: PathLocation::new(i, parameter).unwrap(),
                        center: segment.point_at(parameter).unwrap(),
                        normalized_thickness: (2. + (i % 4) as f64 * 0.1) / 4.,
                        width: 2. + (i % 4) as f64 * 0.1,
                    });
                }
            }
            let samples = profile
                .iter()
                .map(|v| VariableWidthPathSample {
                    location: v.location,
                    width: v.width,
                })
                .collect::<Vec<_>>();
            let context = ConstructionContext::new(mode, Some(canvas), true);
            let outline = context
                .run(|| {
                    build_variable_width_outline_cancellable(
                        &path,
                        &samples,
                        PathStrokeStyle::default(),
                        bias,
                        0.125,
                        VariableWidthOutlineLimits::new(usize::MAX).unwrap(),
                        &|| false,
                    )
                })
                .unwrap();
            let stroke = CanonicalStroke::new(
                StructuralPathInstanceId::guide_dimension(GuideDimensionId(1), 0, 0),
                None,
                path,
                4.,
                PathStrokeStyle::default(),
                profile,
                outline,
            )
            .unwrap();
            (
                GeometryOutput::CanonicalStrokes(vec![stroke]),
                context.measurements.unwrap().snapshot(),
            )
        }
        /// Builds one deferred middle decision with differing paints and stable semantic slots.
        /// # Panics
        /// Panics on invalid finite fixture geometry.
        fn authored_fixture() -> (GeometryOutput, GeometryOutput, Vec<ColorValue>) {
            use std::sync::Arc;
            let prototype = Arc::new(PreparedMarkPrototype::new(
                CurvePath::polyline(
                    vec![
                        Point2::new(-2., -2.),
                        Point2::new(2., -2.),
                        Point2::new(2., 2.),
                        Point2::new(-2., 2.),
                    ],
                    PathClosure::Closed,
                )
                .unwrap(),
                Point2::new(0., 0.),
            ));
            let coverage = MaterializationCoverage::for_canvas(
                Bounds::new(Point2::new(0., 0.), Point2::new(32., 24.)).unwrap(),
            );
            let mut complete = Vec::new();
            let mut pruned = Vec::new();
            for (i, destination) in [
                Point2::new(-60., -30.),
                Point2::new(5., 5.),
                Point2::new(-40., 9.),
                Point2::new(20., 15.),
                Point2::new(60., 50.),
            ]
            .into_iter()
            .enumerate()
            {
                let bounds = prepared_mark_hulls(
                    prototype.path(),
                    prototype.anchor(),
                    1.,
                    17.,
                    destination,
                    &|| false,
                )
                .unwrap()
                .0;
                let decision = DeferredPathMark {
                    prototype: Arc::clone(&prototype),
                    scale: 1.,
                    orientation_degrees: 17.,
                    destination,
                    source_site_id: FamilySiteId {
                        mechanism_id: toniator_domain::PatternMechanismId(1),
                        ordinal: i,
                    },
                    scope: if i == 2 {
                        SiteScope::Guard
                    } else {
                        SiteScope::Canvas
                    },
                    provenance: FamilySiteProvenance::Random {
                        candidate_ordinal: i,
                        accepted_ordinal: i,
                        exclusion_neighbor_ordinal: None,
                    },
                    fill_rule: CanonicalFillRule::EvenOdd,
                    bounds,
                    coverage,
                };
                let full = CanonicalMark::ClosedPath(decision.materialize(&|| false).unwrap());
                complete.push(full.clone());
                pruned.push(if i == 2 {
                    CanonicalMark::DeferredPath(Arc::new(decision))
                } else {
                    full
                });
            }
            (
                GeometryOutput::CanonicalMarks(complete),
                GeometryOutput::CanonicalMarks(pruned),
                vec![
                    ColorValue {
                        red: 0.4,
                        green: 0.4,
                        blue: 0.4,
                        alpha: 1.,
                    },
                    ColorValue {
                        red: 1.,
                        green: 0.,
                        blue: 0.,
                        alpha: 1.,
                    },
                    ColorValue {
                        red: 0.,
                        green: 1.,
                        blue: 0.,
                        alpha: 1.,
                    },
                    ColorValue {
                        red: 0.,
                        green: 0.,
                        blue: 1.,
                        alpha: 1.,
                    },
                    ColorValue {
                        red: 0.8,
                        green: 0.8,
                        blue: 0.8,
                        alpha: 1.,
                    },
                ],
            )
        }

        for transform in [
            CanonicalRasterTransform::native(),
            CanonicalRasterTransform {
                scale_x: 3.03125,
                scale_y: 1.7083333333333333,
                offset_x: 0.,
                offset_y: 0.,
            },
        ] {
            for bias in [-1., 0., 1.] {
                let (full, _) = fixture(ConstructionMode::Complete, bias);
                let (pruned, _) = fixture(ConstructionMode::Canvas, bias);
                let mut rectangles = Vec::new();
                for geometry in [&full, &pruned] {
                    let mut work = RasterWork::new(
                        RasterizationLimits::default(),
                        RasterAntialiasing::On,
                        &|| false,
                    );
                    let mut raw = Vec::new();
                    for_each_area_primitive(
                        geometry,
                        transform,
                        [0., 0., 97., 41.],
                        &mut work,
                        |_, primitive, _| {
                            raw.push(primitive);
                            Ok(())
                        },
                    )
                    .unwrap();
                    let rect = area_adapter(&raw, None, &work).unwrap();
                    rectangles.push([rect.min_x, rect.max_x, rect.min_y, rect.max_y]);
                }
                assert_eq!(rectangles[0], rectangles[1]);
            }
            let (full, pruned, paints) = authored_fixture();
            assert_ne!(paints[0], paints[2]);
            let mut frames = Vec::new();
            for geometry in [&full, &pruned] {
                let GeometryOutput::CanonicalMarks(marks) = geometry else {
                    unreachable!()
                };
                let mut work = RasterWork::new(
                    RasterizationLimits::default(),
                    RasterAntialiasing::On,
                    &|| false,
                );
                let mut output = Vec::new();
                for_each_area_primitive(
                    geometry,
                    transform,
                    [0., 0., 97., 41.],
                    &mut work,
                    |index, raw, work| {
                        let id = match &marks[index] {
                            CanonicalMark::ClosedPath(mark) => mark.source_site_id,
                            _ => unreachable!(),
                        };
                        let rect = area_adapter(&[raw], None, work)?;
                        output.push((id, [rect.min_x, rect.max_x, rect.min_y, rect.max_y]));
                        Ok(())
                    },
                )
                .unwrap();
                frames.push(output);
            }
            assert_eq!(frames[0].len(), 5);
            assert_eq!(frames[1].len(), 4);
            for retained in &frames[1] {
                assert_eq!(
                    frames[0].iter().find(|frame| frame.0 == retained.0),
                    Some(retained)
                );
            }
        }
    }

    use super::*;
    use toniator_geometry::{CubicBezierSegment, LineSegment};

    /// Preserves the exact captured one-ULP native chord when absolute products cancel badly.
    /// # Panics
    /// Panics if endpoint publication, edge accounting, cancellation or neighboring-curve
    /// rejection changes at the existing numeric-termination boundary.
    #[test]
    fn captured_goatlocker_chord_numeric_termination_is_exact_and_checked() {
        let start = Point2::new(
            f64::from_bits(0x40b3aa90552c92ca),
            f64::from_bits(0x40b3aa922b783388),
        );
        let end = Point2::new(
            f64::from_bits(0x40b3aa90552c92c9),
            f64::from_bits(0x40b3aa922b783389),
        );
        let tolerance = 2.0097183471152322e-14;
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).expect("one edge"),
            RasterAntialiasing::On,
            &|| false,
        );
        let mut points = Vec::new();
        area_flatten_cubic(
            [start, start, end, end],
            tolerance,
            0,
            &mut points,
            &mut work,
        )
        .expect("exact chord");
        assert_eq!(points, vec![[end.x, end.y]]);
        assert_eq!(work.remaining_edges, 0);
        assert_eq!(
            area_flatten_cubic(
                [start, start, end, end],
                tolerance,
                0,
                &mut points,
                &mut work
            )
            .unwrap_err()
            .path(),
            "raster.limits.flattened_edges"
        );
        assert_eq!(points.len(), 1);
        let mut cancelled = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &|| true,
        );
        assert_eq!(
            area_flatten_cubic(
                [start, start, end, end],
                tolerance,
                0,
                &mut points,
                &mut cancelled
            )
            .unwrap_err()
            .path(),
            "evaluation.cancelled"
        );
        let neighbor = Point2::new(start.x, f64::from_bits(start.y.to_bits() + 1));
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        assert_eq!(
            area_flatten_cubic(
                [start, neighbor, end, end],
                tolerance,
                60,
                &mut points,
                &mut work
            )
            .unwrap_err()
            .path(),
            "raster.flatten.numeric"
        );
        assert_eq!(work.remaining_edges, 1);
    }

    /// Preserves the exact captured Fit-transformed axis chord with an interior handle at numeric termination.
    /// # Panics
    /// Panics if exact endpoint/edge publication, cancellation or curved-neighbor rejection changes.
    #[test]
    fn captured_fit_axis_chord_numeric_termination_is_exact_and_checked() {
        let x = f64::from_bits(0x4081c9fa2963ce44);
        let p = [
            0x407c67f3f57db512,
            0x407c67f3f57db512,
            0x407c67f3f57db511,
            0x407c67f3f57db510,
        ]
        .map(|bits| Point2::new(x, f64::from_bits(bits)));
        let tolerance = 3.552713678800501e-15;
        let canonical = [
            0x40a39d7de350e240,
            0x40a39d7de350e23f,
            0x40a39d7de350e23e,
            0x40a39d7de350e23d,
        ]
        .map(|bits| Point2::new(f64::from_bits(0x40a38faea20af715), f64::from_bits(bits)));
        let scale = 908.0 / 5016.0;
        let mapped = canonical.map(|q| Point2::new(116.0 + q.x * scale, q.y * scale));
        assert_eq!(
            mapped.map(|q| q.y.to_bits()),
            [
                0x407c67f3f57db512,
                0x407c67f3f57db511,
                0x407c67f3f57db510,
                0x407c67f3f57db50e
            ]
        );
        let mut transformed_work = RasterWork::new(
            RasterizationLimits::new(8).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        let mut transformed_points = Vec::new();
        area_flatten_cubic(
            mapped,
            tolerance,
            0,
            &mut transformed_points,
            &mut transformed_work,
        )
        .unwrap();
        assert_eq!(transformed_points.last(), Some(&[mapped[3].x, mapped[3].y]));
        assert_eq!(
            transformed_work.remaining_edges,
            8 - transformed_points.len()
        );
        for points in [p, p.map(|point| Point2::new(point.y, point.x))] {
            let mut work = RasterWork::new(
                RasterizationLimits::new(1).unwrap(),
                RasterAntialiasing::On,
                &|| false,
            );
            let mut result = Vec::new();
            area_flatten_cubic(points, tolerance, 1, &mut result, &mut work).unwrap();
            assert_eq!(result, vec![[points[3].x, points[3].y]]);
            assert_eq!(work.remaining_edges, 0);
            assert_eq!(
                area_flatten_cubic(points, tolerance, 1, &mut result, &mut work)
                    .unwrap_err()
                    .path(),
                "raster.limits.flattened_edges"
            );
            assert_eq!(result.len(), 1);
            let mut work = RasterWork::new(
                RasterizationLimits::new(1).unwrap(),
                RasterAntialiasing::On,
                &|| true,
            );
            assert_eq!(
                area_flatten_cubic(points, tolerance, 1, &mut result, &mut work)
                    .unwrap_err()
                    .path(),
                "evaluation.cancelled"
            );
        }
        let mut neighbor = p;
        neighbor[1].x = f64::from_bits(p[1].x.to_bits() + 1);
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        let mut result = Vec::new();
        assert_eq!(
            area_flatten_cubic(neighbor, tolerance, 60, &mut result, &mut work)
                .unwrap_err()
                .path(),
            "raster.flatten.numeric"
        );
        assert!(result.is_empty());
        assert_eq!(work.remaining_edges, 1);
    }

    /// Builds the captured640Fit cubic inside a healthy closed contour without normalizing away its recovery debt.
    /// # Panics
    /// Panics if the captured finite controls or exact line endpoints cannot be constructed.
    fn captured_fit_recovery_contour(scale: f64) -> Vec<CurveSegment> {
        let points = [
            (0x4073f00a9fa349db, 0x406e2cc0b65e0292),
            (0x4073f00a9fa349dc, 0x406e2cc0b65e0292),
            (0x4073f00a9fa349dc, 0x406e2cc0b65e0293),
            (0x4073f00a9fa349dd, 0x406e2cc0b65e0293),
        ]
        .map(|(x, y)| Point2::new(f64::from_bits(x) * scale, f64::from_bits(y) * scale));
        let mut segments = vec![CurveSegment::CubicBezier(
            CubicBezierSegment::new(points[0], points[1], points[2], points[3]).unwrap(),
        )];
        let corners = [
            points[3],
            Point2::new(points[3].x + 0.5 * scale, points[3].y),
            Point2::new(points[3].x + 0.5 * scale, points[3].y + 0.5 * scale),
            Point2::new(points[0].x, points[0].y + 0.5 * scale),
            points[0],
        ];
        segments.extend(
            corners
                .windows(2)
                .map(|pair| CurveSegment::Line(LineSegment::new(pair[0], pair[1]).unwrap())),
        );
        segments
    }

    /// Recovers only an actual numeric cubic failure with outward whole-hull debt and original work/cancel authority.
    /// # Panics
    /// Panics on lost healthy geometry, uncharged debt, refunded work, masked cancellation or budget admission.
    #[test]
    fn bounded_numeric_curve_recovery_retains_work_and_charges_healthy_shape() {
        let segments = captured_fit_recovery_contour(1.0);
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        let (shape, debt) =
            area_contour(&segments, CanonicalRasterTransform::native(), &mut work).unwrap();
        let contour = shape.unwrap();
        assert!(debt > 0.0 && debt < MAX_OMITTED_PIXEL_AREA);
        assert_eq!(contour.len(), 5);
        assert_eq!(
            work.remaining_edges, 94,
            "one discarded partial endpoint still consumes work"
        );
        let mut omissions = AreaOmissionBudget::default();
        let raw = RawAreaPrimitive {
            shape: vec![contour],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 2.0,
            incurred_area_error_bound: debt,
        };
        assert!(
            !normalize_and_union(&[raw], None, &mut work, &mut omissions, None)
                .unwrap()
                .is_empty()
        );
        assert!(
            omissions.total_bound() >= debt && omissions.total_bound() < debt * 1.0000001,
            "actual debt is charged once; potential healthy-shape loss is not charged"
        );
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        assert_eq!(
            area_contour(&segments, CanonicalRasterTransform::native(), &mut work)
                .unwrap_err()
                .path(),
            "raster.limits.flattened_edges"
        );
        assert_eq!(work.remaining_edges, 0);
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &|| true,
        );
        assert_eq!(
            area_contour(&segments, CanonicalRasterTransform::native(), &mut work)
                .unwrap_err()
                .path(),
            "evaluation.cancelled"
        );
        assert_eq!(work.remaining_edges, 100);
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        assert_eq!(
            area_contour(
                &captured_fit_recovery_contour(2.0_f64.powi(40)),
                CanonicalRasterTransform::native(),
                &mut work
            )
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
    }

    /// Propagates actual recovered debt through validated closed marks and multi-contour strokes.
    /// # Panics
    /// Panics on dropped caller debt, duplicate charging, changed degenerate behavior or invalid fixtures.
    #[test]
    fn bounded_numeric_curve_recovery_propagates_typed_primitive_debt() {
        use toniator_domain::{PathStrokeStyle, PatternMechanismId};
        use toniator_geometry::{
            CanonicalFilledOutline, CanonicalOutlineContour, CanonicalPathMark,
            CanonicalRegionLimits, CanonicalRegionProposal, CanonicalRegionSourceGroup,
            CanonicalRegionSourceId, CurvePath, FamilySiteId, FamilySiteProvenance, PathClosure,
            PathLocation, SiteScope, StrokeProfileSample, StructuralPathInstanceId,
            StructuralPathSourceId, build_canonical_regions_cancellable,
        };
        let segments = captured_fit_recovery_contour(1.0);
        let path = CurvePath::new(segments.clone(), PathClosure::Closed).unwrap();
        let mut work = RasterWork::new(
            RasterizationLimits::new(100_000).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        let (_, debt) =
            area_contour(&segments, CanonicalRasterTransform::native(), &mut work).unwrap();
        let mark = CanonicalPathMark::new(
            FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal: 0,
            },
            path.clone(),
            SiteScope::Canvas,
            FamilySiteProvenance::Random {
                candidate_ordinal: 0,
                accepted_ordinal: 0,
                exclusion_neighbor_ordinal: None,
            },
            CanonicalFillRule::NonZero,
        )
        .unwrap();
        let location = PathLocation::new(0, 0.0).unwrap();
        let stroke = CanonicalStroke::new(
            StructuralPathInstanceId {
                source: StructuralPathSourceId::ParametricCurve(PatternMechanismId(1)),
                repetition_index: 0,
                component_ordinal: 0,
            },
            None,
            path.clone(),
            1.0,
            PathStrokeStyle::default(),
            vec![StrokeProfileSample {
                location,
                center: path.point_at(location).unwrap(),
                normalized_thickness: 1.0,
                width: 1.0,
            }],
            CanonicalFilledOutline {
                full_segment_count: None,
                prepared: None,
                coverage: Default::default(),
                contours: vec![
                    CanonicalOutlineContour {
                        segments: segments.clone(),
                    },
                    CanonicalOutlineContour {
                        segments: segments.clone(),
                    },
                ],
                fill_rule: CanonicalFillRule::NonZero,
                bounds: Some(path.bounds().unwrap()),
            },
        )
        .unwrap();
        let regions = build_canonical_regions_cancellable(
            CanonicalRegionProposal {
                output_layer_id: toniator_domain::PatternOutputLayerId(1),
                source_groups: vec![CanonicalRegionSourceGroup {
                    source_id: CanonicalRegionSourceId::SiteOwners(vec![FamilySiteId {
                        mechanism_id: PatternMechanismId(1),
                        ordinal: 0,
                    }]),
                    components: vec![
                        CurvePath::polyline(
                            vec![
                                Point2::new(0.0, 0.0),
                                Point2::new(1.0, 0.0),
                                Point2::new(0.0, 1.0),
                            ],
                            PathClosure::Closed,
                        )
                        .unwrap(),
                    ],
                }],
            },
            CanonicalRegionLimits::default(),
            || false,
        )
        .unwrap()
        .0;
        for (geometry, expected) in [
            (
                GeometryOutput::CanonicalMarks(vec![CanonicalMark::ClosedPath(mark)]),
                debt,
            ),
            (
                GeometryOutput::CanonicalStrokes(vec![stroke]),
                area_error_bound_sum(area_error_bound_sum(0.0, debt).unwrap(), debt).unwrap(),
            ),
            (GeometryOutput::CanonicalRegions(regions), 0.0),
        ] {
            let mut visits = 0;
            for_each_area_primitive(
                &geometry,
                CanonicalRasterTransform::native(),
                [0.0, 0.0, 1000.0, 1000.0],
                &mut work,
                |_, raw, work| {
                    visits += 1;
                    assert_eq!(raw.incurred_area_error_bound, expected);
                    let mut omissions = AreaOmissionBudget::default();
                    omissions.record(MAX_OMITTED_PIXEL_AREA).unwrap();
                    let result = normalize_and_union(&[raw], None, work, &mut omissions, None);
                    if expected > 0.0 {
                        assert_eq!(result.unwrap_err().path(), "raster.area.precision");
                    } else {
                        assert!(!result.unwrap().is_empty());
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(visits, 1);
        }
        let a = Point2::new(0.0, 0.0);
        let b = Point2::new(1.0, 0.0);
        let lines = [
            CurveSegment::Line(LineSegment::new(a, b).unwrap()),
            CurveSegment::Line(LineSegment::new(b, a).unwrap()),
        ];
        assert_eq!(
            area_contour(&lines, CanonicalRasterTransform::native(), &mut work).unwrap(),
            (None, 0.0)
        );
        let collapsed = [
            CurveSegment::CubicBezier(CubicBezierSegment::new(a, a, b, b).unwrap()),
            CurveSegment::Line(LineSegment::new(b, a).unwrap()),
        ];
        assert_eq!(
            area_contour(&collapsed, CanonicalRasterTransform::native(), &mut work)
                .unwrap_err()
                .path(),
            "raster.area.precision"
        );
        let points = [
            (0x408c24f2137c6717, 0x4082b59d25e5338d),
            (0x408c24f2137c6717, 0x4082b59d25e5338c),
            (0x408c24f2137c6716, 0x4082b59d25e5338c),
            (0x408c24f2137c6716, 0x4082b59d25e5338b),
        ]
        .map(|(x, y)| Point2::new(f64::from_bits(x), f64::from_bits(y)));
        let captured = CurveSegment::CubicBezier(
            CubicBezierSegment::new(points[0], points[1], points[2], points[3]).unwrap(),
        );
        let corners = [
            points[3],
            Point2::new(points[3].x + 0.5, points[3].y),
            Point2::new(points[3].x + 0.5, points[3].y + 0.5),
            Point2::new(points[0].x, points[0].y + 0.5),
            points[0],
        ];
        let mut large = vec![captured];
        large.extend(
            corners
                .windows(2)
                .map(|p| CurveSegment::Line(LineSegment::new(p[0], p[1]).unwrap())),
        );
        let (shape, debt) =
            area_contour(&large, CanonicalRasterTransform::native(), &mut work).unwrap();
        assert!(
            shape.is_some() && debt > 0.0,
            "captured1800Fit failure incurs positive whole-cubic debt"
        );
    }

    /// Certifies only the captured Maze cubic and its exact reverse as zero winding after flattening.
    /// A one-ULP control change remains fail-closed, and ordinary edge/cancellation gates still apply.
    /// # Panics
    /// Panics if the captured diagonal cancellation incurs debt or a nearby positive cap is accepted.
    #[test]
    fn exact_reversed_collapsed_cubics_are_zero_winding() {
        let points = [
            Point2::new(341.33333333333337, 265.66388514575965),
            Point2::new(355.5555555555556, 273.8750889742343),
            Point2::new(369.77777777777777, 282.086292802709),
            Point2::new(384.0, 290.29749663118366),
        ];
        let segment = |p: [Point2; 4]| {
            CurveSegment::CubicBezier(CubicBezierSegment::new(p[0], p[1], p[2], p[3]).unwrap())
        };
        let original = segment(points);
        let mut reverse = [points[3], points[2], points[1], points[0]];
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let before = work.remaining_edges;
        assert_eq!(
            area_contour(
                &[original.clone(), segment(reverse)],
                CanonicalRasterTransform::native(),
                &mut work
            )
            .unwrap(),
            (None, 0.0)
        );
        assert!(work.remaining_edges < before);
        reverse[1].y = reverse[1].y.next_up();
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        assert_eq!(
            area_contour(
                &[original.clone(), segment(reverse)],
                CanonicalRasterTransform::native(),
                &mut work
            )
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        assert_eq!(
            area_contour(
                &[
                    original.clone(),
                    segment([points[3], points[2], points[1], points[0]])
                ],
                CanonicalRasterTransform::native(),
                &mut work
            )
            .unwrap_err()
            .path(),
            "raster.limits.flattened_edges"
        );
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| true,
        );
        assert_eq!(
            area_contour(&[original], CanonicalRasterTransform::native(), &mut work)
                .unwrap_err()
                .path(),
            "evaluation.cancelled"
        );
    }

    /// Rejects nonfinite/underflow/aggregate error hazards while retaining the existing healthy-circle potential-loss rule.
    /// # Panics
    /// Panics if incurred error escapes healthy/hole accounting or changes zero-debt circle admission.
    #[test]
    fn bounded_numeric_curve_recovery_observes_finite_layer_budget_and_circle_potential() {
        assert_eq!(
            area_cubic_recovery_bound([Point2::new(f64::NAN, 0.0); 4])
                .unwrap_err()
                .path(),
            "raster.area.precision"
        );
        assert_eq!(
            area_cubic_recovery_bound([
                Point2::new(-f64::MAX, 0.0),
                Point2::new(f64::MAX, 0.0),
                Point2::new(0.0, 1.0),
                Point2::new(0.0, 0.0)
            ])
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
        let tiny = f64::from_bits(1);
        assert!(area_error_bound_sum(0.0, tiny).unwrap() >= tiny);
        assert!(
            area_cubic_recovery_bound([
                Point2::new(0.0, 0.0),
                Point2::new(tiny, 0.0),
                Point2::new(0.0, tiny),
                Point2::new(tiny, tiny)
            ])
            .unwrap()
                > 0.0
        );
        assert_eq!(
            area_error_bound_sum(0.0, f64::INFINITY).unwrap_err().path(),
            "raster.area.precision"
        );
        let mut hole = rectangle(0.25, 0.25, 0.75, 0.75);
        hole.reverse();
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let raw = [
                RawAreaPrimitive {
                    shape: vec![rectangle(0.0, 0.0, 1.0, 1.0), hole.clone()],
                    fill_rule: rule,
                    omitted_area_bound: 2.0,
                    incurred_area_error_bound: MAX_OMITTED_PIXEL_AREA * 0.6,
                },
                RawAreaPrimitive {
                    shape: vec![rectangle(0.0, 0.0, 1.0, 1.0)],
                    fill_rule: rule,
                    omitted_area_bound: 2.0,
                    incurred_area_error_bound: MAX_OMITTED_PIXEL_AREA * 0.6,
                },
            ];
            let mut work = RasterWork::new(
                RasterizationLimits::new(100_000).unwrap(),
                RasterAntialiasing::On,
                &|| false,
            );
            let mut omissions = AreaOmissionBudget::default();
            assert_eq!(
                normalize_and_union(&raw, None, &mut work, &mut omissions, None)
                    .unwrap_err()
                    .path(),
                "raster.area.precision"
            );
        }
        let mut work = RasterWork::new(
            RasterizationLimits::new(100_000).unwrap(),
            RasterAntialiasing::On,
            &|| false,
        );
        let (shape, potential) = area_circle(
            Point2::new(0.5, 0.5),
            0.1,
            CanonicalRasterTransform::native(),
            &mut work,
        )
        .unwrap();
        assert!(potential > MAX_OMITTED_PIXEL_AREA);
        let mut omissions = AreaOmissionBudget::default();
        normalize_and_union(
            &[RawAreaPrimitive {
                shape: shape.unwrap(),
                fill_rule: FillRule::NonZero,
                omitted_area_bound: potential,
                incurred_area_error_bound: 0.0,
            }],
            None,
            &mut work,
            &mut omissions,
            None,
        )
        .unwrap();
        assert_eq!(omissions.total_bound(), 0.0);
        let mut omissions = AreaOmissionBudget::default();
        omissions.record(MAX_OMITTED_PIXEL_AREA).unwrap();
        assert_eq!(
            omissions.record_incurred(tiny).unwrap_err().path(),
            "raster.area.precision",
            "even tiny actual debt cannot bypass a fully consumed layer bound"
        );
    }

    /// Builds one counter-clockwise analytic rectangular contour.
    fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> AreaContour {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    /// Returns one f64 coverage value at a selected pixel without quantizing the integrator.
    fn pixel_area(shapes: &AreaShapes, x: usize, y: usize) -> f64 {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(1_000_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let mut found = 0.0;
        for_each_area_pixel(
            shapes,
            (x + 1) as u32,
            (y + 1) as u32,
            &mut work,
            |index, q| {
                if index == y * (x + 1) + x {
                    found = q;
                }
            },
        )
        .unwrap();
        found
    }

    /// Checks thin horizontal and vertical areas against their exact pixel intersections.
    #[test]
    fn f64_area_retains_phase_and_tiny_positive_slivers() {
        for width in [0.005, 0.001, 1.0e-7] {
            for phase in [0.0, 0.03125, 0.06249, 0.06251, 0.5, 0.93749, 0.93751, 1.0] {
                for origin in [0_usize, 1024] {
                    let o = origin as f64;
                    let low = o + phase - width * 0.5;
                    let high = o + phase + width * 0.5;
                    let expected = (high.min(o + 1.0) - low.max(o)).max(0.0);
                    for contour in [
                        rectangle(o - 1.0, low, o + 2.0, high),
                        rectangle(low, o - 1.0, high, o + 2.0),
                    ] {
                        let area = pixel_area(&vec![vec![contour]], origin, origin);
                        assert!(area > 0.0, "width={width} phase={phase} origin={origin}");
                        assert!(
                            (area - expected).abs() < 2.0e-10,
                            "area={area} expected={expected} width={width} phase={phase} origin={origin}"
                        );
                    }
                }
            }
        }
    }

    /// Checks typed per-primitive union of touching and overlapping opaque shapes.
    #[test]
    fn opaque_union_counts_touching_and_overlap_once() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let raw = [
            RawAreaPrimitive {
                shape: vec![rectangle(0.0, 0.0, 0.6, 1.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
            RawAreaPrimitive {
                shape: vec![rectangle(0.3, 0.0, 0.9, 1.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
        ];
        let unioned = normalize_and_union(
            &raw,
            None,
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        assert!((pixel_area(&unioned, 0, 0) - 0.9).abs() < 1.0e-12);
        let touching = [
            RawAreaPrimitive {
                shape: vec![rectangle(0.0, 0.0, 0.5, 1.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
            RawAreaPrimitive {
                shape: vec![rectangle(0.5, 0.0, 1.0, 1.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
        ];
        let unioned = normalize_and_union(
            &touching,
            None,
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        assert!((pixel_area(&unioned, 0, 0) - 1.0).abs() < 1.0e-12);
    }

    /// Accepts exact even-odd and opposite-winding cancellation without inventing lost fill.
    #[test]
    fn intentional_empty_typed_fills_do_not_fail_precision_budget() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let square = rectangle(0.0, 0.0, 1.0, 1.0);
        let mut reversed = square.clone();
        reversed.reverse();
        let raw = [
            RawAreaPrimitive {
                shape: vec![square.clone(), square.clone()],
                fill_rule: FillRule::EvenOdd,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
            RawAreaPrimitive {
                shape: vec![square, reversed],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
        ];
        let mut omissions = AreaOmissionBudget::default();
        let normalized = normalize_and_union(&raw, None, &mut work, &mut omissions, None).unwrap();
        assert!(normalized.is_empty());
        assert_eq!(omissions.0.value(), 0.0);
    }

    /// Checks small-circle relative area, anisotropic ellipse mapping, and a fractional geometric clip.
    #[test]
    fn circles_and_fractional_clip_keep_output_pixel_area() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(100_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        for radius in [0.25, 0.05, 0.005, 0.0001] {
            let (shape, bound) = area_circle(
                Point2::new(0.5, 0.5),
                radius,
                CanonicalRasterTransform::native(),
                &mut work,
            )
            .unwrap();
            let raw = [RawAreaPrimitive {
                shape: shape.unwrap(),
                fill_rule: FillRule::NonZero,
                omitted_area_bound: bound,
                incurred_area_error_bound: 0.0,
            }];
            let normalized = normalize_and_union(
                &raw,
                None,
                &mut work,
                &mut AreaOmissionBudget::default(),
                None,
            )
            .unwrap();
            let expected = std::f64::consts::PI * radius * radius;
            assert!((pixel_area(&normalized, 0, 0) - expected).abs() / expected < 0.007);
        }
        let (shape, bound) = area_circle(
            Point2::new(0.25, 1.0 / 3.0),
            0.1,
            CanonicalRasterTransform {
                scale_x: 2.0,
                scale_y: 1.5,
                offset_x: 0.0,
                offset_y: 0.0,
            },
            &mut work,
        )
        .unwrap();
        let raw = [RawAreaPrimitive {
            shape: shape.unwrap(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound: bound,
            incurred_area_error_bound: 0.0,
        }];
        let ellipse = normalize_and_union(
            &raw,
            None,
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        let expected = std::f64::consts::PI * 0.2 * 0.15;
        assert!((pixel_area(&ellipse, 0, 0) - expected).abs() / expected < 0.007);
        let clipped = [RawAreaPrimitive {
            shape: vec![rectangle(-1.0, -1.0, 2.0, 2.0)],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        }];
        let clipped = normalize_and_union(
            &clipped,
            Some([0.25, 0.25, 0.75, 0.75]),
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        assert!((pixel_area(&clipped, 0, 0) - 0.25).abs() < 1.0e-12);
    }

    /// Checks that sampled or translucent primitives retain separate ordered source-over terms.
    #[test]
    fn ordered_translucent_paint_keeps_repeated_faint_contributions() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let color = ColorValue {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.5,
        };
        let mut pixels =
            allocate_linear_pixels(1, 1, background_pixel(RasterBackground::Transparent)).unwrap();
        let mut omissions = AreaOmissionBudget::default();
        for _ in 0..3 {
            let raw = RawAreaPrimitive {
                shape: vec![rectangle(0.0, 0.0, 0.5, 1.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            };
            paint_ordered_primitive(
                &mut pixels,
                raw,
                1,
                1,
                None,
                &color,
                1.0,
                &mut work,
                &mut omissions,
            )
            .unwrap();
        }
        assert!((pixels[0].alpha - (1.0 - 0.75_f64.powi(3))).abs() < 1.0e-12);
    }

    /// Measures a uniform isolated-dot midtone before and after final byte quantization.
    #[test]
    fn uniform_midtone_dots_have_bounded_polygon_area_loss() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(20_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let radius = (0.5 / std::f64::consts::PI).sqrt();
        let mut raw = Vec::new();
        for y in 0..16 {
            for x in 0..16 {
                let (shape, bound) = area_circle(
                    Point2::new(x as f64 + 0.5, y as f64 + 0.5),
                    radius,
                    CanonicalRasterTransform::native(),
                    &mut work,
                )
                .unwrap();
                raw.push(RawAreaPrimitive {
                    shape: shape.unwrap(),
                    fill_rule: FillRule::NonZero,
                    omitted_area_bound: bound,
                    incurred_area_error_bound: 0.0,
                });
            }
        }
        let normalized = normalize_and_union(
            &raw,
            None,
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        let mut values = vec![0.0; 256];
        for_each_area_pixel(&normalized, 16, 16, &mut work, |index, q| values[index] = q).unwrap();
        let mean = values.iter().sum::<f64>() / 256.0;
        let expected = 0.5
            * (MIN_CIRCLE_SIDES as f64 * (std::f64::consts::TAU / MIN_CIRCLE_SIDES as f64).sin()
                / std::f64::consts::TAU);
        assert!(
            (mean - expected).abs() < 2.0e-10,
            "mean={mean} expected={expected}"
        );
        assert!(0.5 - mean < 0.0025, "midpoint area loss={}", 0.5 - mean);
        let encoded_mean = values
            .iter()
            .map(|q| (linear_to_srgb(*q) * 255.0).round())
            .sum::<f64>()
            / 256.0;
        println!(
            "UNIFORM_MIDTONE sides={MIN_CIRCLE_SIDES} analytic_q=0.5 measured_q={mean:.12} encoded_srgb_mean={encoded_mean:.3} exact_encoded_srgb={:.3}",
            (linear_to_srgb(0.5) * 255.0).round()
        );
    }

    /// Preflights circle allocation and charges only bounded unrepresentable positive area.
    #[test]
    fn circle_budget_and_collapsed_area_are_explicit() {
        let cancelled = || false;
        let mut narrow = RasterWork::new(
            RasterizationLimits::new(39).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let error = area_circle(
            Point2::new(0.5, 0.5),
            0.1,
            CanonicalRasterTransform::native(),
            &mut narrow,
        )
        .unwrap_err();
        assert_eq!(error.path(), "raster.limits.flattened_edges");
        let mut work = RasterWork::new(
            RasterizationLimits::new(10_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let mut omissions = AreaOmissionBudget::default();
        let (shape, bound) = area_circle(
            Point2::new(1.0e20, 1.0e20),
            1.0e-7,
            CanonicalRasterTransform::native(),
            &mut work,
        )
        .unwrap();
        assert!(shape.is_none());
        let raw = [RawAreaPrimitive {
            shape: Vec::new(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound: bound,
            incurred_area_error_bound: 0.0,
        }];
        assert!(
            normalize_and_union(&raw, None, &mut work, &mut omissions, None)
                .unwrap()
                .is_empty()
        );
        let (shape, bound) = area_circle(
            Point2::new(1.0e20, 1.0e20),
            1.0,
            CanonicalRasterTransform::native(),
            &mut work,
        )
        .unwrap();
        assert!(shape.is_none());
        let raw = [RawAreaPrimitive {
            shape: Vec::new(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound: bound,
            incurred_area_error_bound: 0.0,
        }];
        assert_eq!(
            normalize_and_union(&raw, None, &mut work, &mut omissions, None)
                .unwrap_err()
                .path(),
            "raster.area.precision"
        );
    }

    /// Charges a grid-collapsed component or hole even when the same primitive retains paint.
    ///
    /// The original typed fill remains authoritative; the ledger bounds absolute fill error,
    /// including extra paint caused by losing a negative hole.
    ///
    /// # Panics
    /// Panics if a finite fixture fails normalization or its collapsed contour escapes the ledger.
    #[test]
    fn partial_contour_collapse_charges_absolute_fill_error() {
        let cancelled = || false;
        let h = 1.0e-13;
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            for hole in [false, true] {
                let mut tiny = rectangle(-h, -h, h, h);
                let mut shape = if hole {
                    tiny.reverse();
                    vec![rectangle(-2.0, -1.0, 2.0, 1.0)]
                } else {
                    vec![
                        rectangle(-2.0, -1.0, -1.0, 1.0),
                        rectangle(1.0, -1.0, 2.0, 1.0),
                    ]
                };
                shape.push(tiny);
                let mut work = RasterWork::new(
                    RasterizationLimits::new(100).unwrap(),
                    RasterAntialiasing::On,
                    &cancelled,
                );
                let mut omissions = AreaOmissionBudget::default();
                let normalized = normalize_and_union(
                    &[RawAreaPrimitive {
                        shape,
                        fill_rule: rule,
                        omitted_area_bound: 0.0,
                        incurred_area_error_bound: 0.0,
                    }],
                    None,
                    &mut work,
                    &mut omissions,
                    None,
                )
                .unwrap();
                assert!(!normalized.is_empty());
                assert!(omissions.0.value() > 0.0, "rule={rule:?} hole={hole}");
            }
        }
    }

    /// Enforces one cumulative layer budget without charging ordinary retained contour perimeters.
    ///
    /// # Panics
    /// Panics if healthy paint is charged, successive collapsed strips escape the shared budget,
    /// or an entirely empty primitive charges its same collapsed contour twice.
    #[test]
    fn collapsed_contours_share_budget_without_global_perimeter_charge() {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(10_000).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let clip = Some([-10_000.0, -2.0, 10_000.0, 2.0]);
        let healthy = rectangle(-10_000.0, -1.0, 10_000.0, 1.0);
        let mut omissions = AreaOmissionBudget::default();
        let raw = [RawAreaPrimitive {
            shape: vec![healthy.clone()],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        }];
        normalize_and_union(&raw, clip, &mut work, &mut omissions, None).unwrap();
        assert_eq!(omissions.0.value(), 0.0);

        let strip = rectangle(-10_000.0, -1.0e-13, 10_000.0, 1.0e-13);
        let bound = area_perturbation_bound(std::slice::from_ref(&strip), &work).unwrap();
        assert!((bound - 1.6e-7).abs() < 1.0e-18);
        let raw = [RawAreaPrimitive {
            shape: vec![healthy, strip.clone()],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        }];
        omissions
            .record(MAX_OMITTED_PIXEL_AREA - 1.5 * bound)
            .unwrap();
        normalize_and_union(&raw, clip, &mut work, &mut omissions, None).unwrap();
        assert_eq!(
            normalize_and_union(&raw, clip, &mut work, &mut omissions, None)
                .unwrap_err()
                .path(),
            "raster.area.precision"
        );

        let mut omissions = AreaOmissionBudget::default();
        omissions
            .record(MAX_OMITTED_PIXEL_AREA - 1.5 * bound)
            .unwrap();
        let raw = [RawAreaPrimitive {
            shape: vec![strip],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: bound * 0.5,
            incurred_area_error_bound: 0.0,
        }];
        assert!(
            normalize_and_union(&raw, clip, &mut work, &mut omissions, None)
                .unwrap()
                .is_empty()
        );
        assert!((omissions.0.value() - (MAX_OMITTED_PIXEL_AREA - 0.5 * bound)).abs() < 1.0e-20);
    }

    /// Exempts original exact typed cancellation beside retained paint but never snapped equality.
    ///
    /// # Panics
    /// Panics if cancellation changes fill authority, an unmatched duplicate is exempted,
    /// or differently authored rings gain a snapped-coordinate exemption.
    #[test]
    fn collapsed_contour_cancellation_uses_original_typed_fill() {
        let cancelled = || false;
        let tiny = rectangle(-1.0e-13, -1.0e-13, 1.0e-13, 1.0e-13);
        let mut opposite = tiny.clone();
        opposite.reverse();
        opposite.rotate_left(1);
        let mut shifted = tiny.clone();
        shifted.rotate_left(2);
        let different = rectangle(-2.0e-13, -2.0e-13, 2.0e-13, 2.0e-13);
        for (rule, contours, expected_charge) in [
            (
                FillRule::NonZero,
                vec![tiny.clone(), opposite.clone()],
                false,
            ),
            (
                FillRule::EvenOdd,
                vec![tiny.clone(), opposite.clone()],
                false,
            ),
            (
                FillRule::EvenOdd,
                vec![tiny.clone(), shifted.clone()],
                false,
            ),
            (FillRule::NonZero, vec![tiny.clone(), shifted], true),
            (
                FillRule::EvenOdd,
                vec![tiny.clone(), tiny.clone(), opposite],
                true,
            ),
            (FillRule::EvenOdd, vec![tiny, different], true),
        ] {
            let mut work = RasterWork::new(
                RasterizationLimits::new(1_000).unwrap(),
                RasterAntialiasing::On,
                &cancelled,
            );
            let mut shape = vec![rectangle(-2.0, -1.0, 2.0, 1.0)];
            shape.extend(contours);
            let mut omissions = AreaOmissionBudget::default();
            normalize_and_union(
                &[RawAreaPrimitive {
                    shape,
                    fill_rule: rule,
                    omitted_area_bound: 0.0,
                    incurred_area_error_bound: 0.0,
                }],
                None,
                &mut work,
                &mut omissions,
                None,
            )
            .unwrap();
            assert_eq!(omissions.0.value() > 0.0, expected_charge, "rule={rule:?}");
        }
    }

    /// Keeps exact-cancellation search under request-wide work and cancellation authority.
    ///
    /// # Panics
    /// Panics if a bounded exact-pair search ignores work exhaustion or cancellation.
    #[test]
    fn collapsed_contour_pair_search_obeys_work_and_cancellation() {
        let tiny = rectangle(-1.0e-13, -1.0e-13, 1.0e-13, 1.0e-13);
        let mut opposite = tiny.clone();
        opposite.reverse();
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(1).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        assert_eq!(
            exact_contours_cancel(&tiny, &opposite, FillRule::NonZero, &mut work)
                .unwrap_err()
                .path(),
            "raster.limits.flattened_edges"
        );
        let cancelled = || true;
        let mut work = RasterWork::new(
            RasterizationLimits::new(100).unwrap(),
            RasterAntialiasing::On,
            &cancelled,
        );
        assert_eq!(
            exact_contours_cancel(&tiny, &opposite, FillRule::NonZero, &mut work)
                .unwrap_err()
                .path(),
            "evaluation.cancelled"
        );
    }
    /// Proves split-mutation certificates share the layer budget before retained paint can change pixels.
    ///
    /// # Panics
    /// Panics if nondegenerate rounded intersections are uncharged, cumulative error is ignored,
    /// or precision failure paints any local surface.
    #[test]
    fn checked_split_certificate_budget_precedes_retained_paint() {
        let cancelled = || false;
        let limits = RasterizationLimits::new(100_000).unwrap();
        let raw_shape = vec![
            rectangle(0.0, 0.0, 0.9, 0.9),
            vec![[0.05, 0.1], [0.95, 0.3], [0.2, 0.97]],
        ];
        let raw = || RawAreaPrimitive {
            shape: raw_shape.clone(),
            fill_rule: FillRule::EvenOdd,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        };
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &cancelled);
        let mut observed = AreaOmissionBudget::default();
        let shapes = normalize_and_union(&[raw()], None, &mut work, &mut observed, None).unwrap();
        assert!(!shapes.is_empty());
        let bound = observed.0.value();
        assert!(bound > 0.0 && bound < MAX_OMITTED_PIXEL_AREA);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &cancelled);
        let mut omissions = AreaOmissionBudget::default();
        omissions
            .record(MAX_OMITTED_PIXEL_AREA - bound * 0.5)
            .unwrap();
        let mut pixels =
            allocate_linear_pixels(1, 1, background_pixel(RasterBackground::Transparent)).unwrap();
        let color = ColorValue {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        };
        let error = paint_ordered_primitive(
            &mut pixels,
            raw(),
            1,
            1,
            None,
            &color,
            1.0,
            &mut work,
            &mut omissions,
        )
        .unwrap_err();
        assert_eq!(error.path, "raster.area.precision");
        assert_eq!(pixels[0].alpha, 0.0);
        assert!(work.remaining_boolean_operations < limits.max_boolean_operations());
    }

    /// Proves the separate zero Boolean allowance rejects a healthy fill without consuming edge admission.
    ///
    /// # Panics
    /// Panics if Boolean exhaustion is mislabeled or shares the flattened-edge admission counter.
    #[test]
    fn boolean_work_limit_is_separate_from_flattened_edges() {
        let cancelled = || false;
        let limits = RasterizationLimits::new(100)
            .unwrap()
            .with_max_boolean_operations(0);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &cancelled);
        let raw = RawAreaPrimitive {
            shape: vec![rectangle(0.0, 0.0, 1.0, 1.0)],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        };
        let error = normalize_and_union(
            &[raw],
            None,
            &mut work,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap_err();
        assert_eq!(error.path, "raster.limits.boolean_operations");
        assert!(work.remaining_edges > 0);
        assert_eq!(work.remaining_boolean_operations, 0);
        assert_eq!(
            RasterizationLimits::new(usize::MAX)
                .unwrap()
                .max_boolean_operations(),
            usize::MAX
        );
    }
    /// Retains the exact pre-P1 operation solely as a numerical/output test oracle.
    ///
    /// Independent normalization, fixed-grid roundtrips and actual-operation charges stay
    /// unchanged from the captured baseline; this function is never a production route.
    ///
    /// # Errors
    /// Returns the baseline cancellation, precision, allocation or checked-work diagnostic.
    fn p1_two_pass_reference(
        raw: &[RawAreaPrimitive],
        clip: Option<[f64; 4]>,
        work: &mut RasterWork<'_>,
        omissions: &mut AreaOmissionBudget,
    ) -> Result<AreaShapes, RenderError> {
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        let mut omitted = AreaSum::default();
        for primitive in raw.iter().filter(|primitive| primitive.shape.is_empty()) {
            omitted.add(primitive.omitted_area_bound);
        }
        if !raw.iter().any(|primitive| !primitive.shape.is_empty()) {
            omissions.record(omitted.value())?;
            return Ok(Vec::new());
        }
        let rect = area_adapter(raw, clip, work)?;
        let mut positive = Vec::new();
        for primitive in raw.iter().filter(|primitive| !primitive.shape.is_empty()) {
            work.check()?;
            let mut bound =
                area_collapsed_contour_bound(&primitive.shape, primitive.fill_rule, rect, work)?;
            let normalized = area_overlay(
                std::slice::from_ref(&primitive.shape),
                rect,
                primitive.fill_rule,
                work,
                omissions,
                None,
            )?;
            let exact_empty = normalized.is_empty()
                && primitive.shape.len() == 2
                && exact_contours_cancel(
                    &primitive.shape[0],
                    &primitive.shape[1],
                    primitive.fill_rule,
                    work,
                )?;
            if normalized.is_empty() && !exact_empty {
                bound = bound
                    .max(primitive.omitted_area_bound)
                    .max(area_perturbation_bound(&primitive.shape, work)?);
            }
            omitted.add(bound);
            positive.try_reserve(normalized.len()).map_err(|_| {
                area_error(
                    "raster.allocation",
                    "normalized area shape allocation failed",
                )
            })?;
            positive.extend(normalized);
        }
        omissions.record(omitted.value())?;
        work.check()?;
        let mut unioned = area_overlay(&positive, rect, FillRule::NonZero, work, omissions, None)?;
        if let Some([left, top, right, bottom]) = clip {
            work.check()?;
            let rectangle = vec![vec![vec![
                [left, top],
                [right, top],
                [right, bottom],
                [left, bottom],
            ]]];
            let adapter = FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(
                rect,
                AREA_BOOLEAN_SCALE,
            )
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "clip grid cannot represent area bounds",
                )
            })?;
            let mut options = OverlayOptions::<f64, i64>::default();
            options.min_output_area = 0.0;
            options.clean_result = false;
            let overlay = FloatOverlay::<AreaPoint, i64>::new_custom(
                adapter,
                options,
                Solver {
                    precision: Precision::ABSOLUTE,
                    ..Solver::AUTO
                },
                4,
            )
            .unsafe_add_source(&unioned, ShapeType::Subject)
            .unsafe_add_source(&rectangle, ShapeType::Clip);
            unioned = area_checked_overlay(
                overlay,
                OverlayRule::Intersect,
                FillRule::NonZero,
                work,
                omissions,
                AreaOverlayPurpose::Final,
                None,
            )?;
        }
        Ok(unioned)
    }

    /// Converts old/new clipped fills through unchanged model composition and final RGBA.
    ///
    /// Opaque runs remain grouped; translucent paints remain ordered separate terms.
    ///
    /// # Errors
    /// Returns checked geometry, allocation, composition or cancellation diagnostics.
    fn p1_pixels(
        raw: &[RawAreaPrimitive],
        clip: [f64; 4],
        size: (u32, u32),
        model: HalftoneChannelModel,
        ordered: bool,
        background: RasterBackground,
        old: bool,
    ) -> Result<RasterSurface, RenderError> {
        let cancelled = || false;
        let mut work = RasterWork::new(
            RasterizationLimits::new(1_000_000)?,
            RasterAntialiasing::On,
            &cancelled,
        );
        let mut omissions = AreaOmissionBudget::default();
        let (width, height) = size;
        let mut pixels = begin_model_composition(model, width, height)?;
        let colors: &[[f64; 3]] = match model {
            HalftoneChannelModel::Rgb => &[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            HalftoneChannelModel::Cmyk => &[
                [0.0, 1.0, 1.0],
                [1.0, 0.0, 1.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 0.0],
            ],
            HalftoneChannelModel::SourceColorAlpha => &[[0.17, 0.71, 0.43]],
        };
        for rgb in colors {
            let mut layer = allocate_linear_pixels(
                width,
                height,
                background_pixel(RasterBackground::Transparent),
            )?;
            for group in 0..if ordered { raw.len() } else { 1 } {
                let selected = if ordered { &raw[group..group + 1] } else { raw };
                let shapes = if old {
                    p1_two_pass_reference(selected, Some(clip), &mut work, &mut omissions)
                } else {
                    normalize_and_union(selected, Some(clip), &mut work, &mut omissions, None)
                }?;
                let color = ColorValue {
                    red: rgb[0],
                    green: rgb[1],
                    blue: rgb[2],
                    alpha: if ordered {
                        0.23 + 0.17 * (group % 4) as f64
                    } else {
                        1.0
                    },
                };
                for_each_area_pixel(&shapes, width, height, &mut work, |i, q| {
                    layer.paint_shape(i, q, &color, if ordered { 0.73 } else { 1.0 })
                })?;
            }
            compose_model_layer(model, &mut pixels, &layer, &cancelled)?;
        }
        finish_model_composition(model, &mut pixels, &cancelled)?;
        apply_background(&mut pixels, background, &cancelled)?;
        pixels_from_linear(width, height, pixels, &cancelled)
    }

    /// Checks exact final bytes including hidden transparent RGB for each model/paint/backing.
    ///
    /// # Panics
    /// Panics on any changed byte or old/new checked diagnostic; no tolerance masks differences.
    fn p1_assert_rgba(raw: &[RawAreaPrimitive], clip: [f64; 4], size: (u32, u32)) {
        for model in [
            HalftoneChannelModel::Rgb,
            HalftoneChannelModel::Cmyk,
            HalftoneChannelModel::SourceColorAlpha,
        ] {
            for ordered in [false, true] {
                for background in [
                    RasterBackground::Transparent,
                    RasterBackground::OpaqueBlack,
                    RasterBackground::OpaqueWhite,
                ] {
                    let old = p1_pixels(raw, clip, size, model, ordered, background, true).unwrap();
                    let new =
                        p1_pixels(raw, clip, size, model, ordered, background, false).unwrap();
                    assert_eq!(
                        old.pixels(),
                        new.pixels(),
                        "model={model:?} ordered={ordered} background={background:?} clip={clip:?}"
                    );
                }
            }
        }
    }

    /// Preserves reversed winding, holes, even-odd crossings and retained slivers under clipping.
    ///
    /// # Panics
    /// Panics on unexpected diagnostics or any changed RGBA byte in a model/paint policy.
    #[test]
    fn p1_union_clip_typed_fills_match_two_pass_rgba() {
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let mut hole = rectangle(1.125, 1.375, 4.875, 5.625);
            hole.reverse();
            let mut opposite = rectangle(2.75, 0.125, 6.875, 6.625);
            opposite.reverse();
            let raw = [
                RawAreaPrimitive {
                    shape: vec![rectangle(-0.5, -0.25, 7.5, 7.25), hole],
                    fill_rule: rule,
                    omitted_area_bound: 0.0,
                    incurred_area_error_bound: 0.0,
                },
                RawAreaPrimitive {
                    shape: vec![opposite],
                    fill_rule: rule,
                    omitted_area_bound: 0.0,
                    incurred_area_error_bound: 0.0,
                },
                RawAreaPrimitive {
                    shape: vec![vec![
                        [0.375, 1.25],
                        [5.75, 7.125],
                        [0.375, 7.125],
                        [5.75, 1.25],
                    ]],
                    fill_rule: FillRule::EvenOdd,
                    omitted_area_bound: 0.0,
                    incurred_area_error_bound: 0.0,
                },
                RawAreaPrimitive {
                    shape: vec![rectangle(0.5, 0.875, 6.5, 0.875 + 1.0e-7)],
                    fill_rule: FillRule::NonZero,
                    omitted_area_bound: 0.0,
                    incurred_area_error_bound: 0.0,
                },
            ];
            for clip in [[0.25, 0.375, 6.75, 6.625], [-0.125, -0.25, 7.125, 7.75]] {
                p1_assert_rgba(&raw, clip, (8, 8));
            }
        }
    }

    /// Checks slanted cross-primitive intersections one through four grid units from clip corners.
    ///
    /// Large/offset adapters exercise the baseline's intermediate float-grid roundtrip.
    ///
    /// # Panics
    /// Panics on changed exact RGBA or an unexpected precision/certificate diagnostic.
    #[test]
    fn p1_union_clip_near_grid_crossings_match_two_pass_rgba() {
        for offset in [0.0, 8192.0, 16380.0] {
            for delta in [-4.0, -3.0, -2.0, -1.0, 1.0, 2.0, 3.0, 4.0] {
                let x = offset + 0.25 + delta / AREA_BOOLEAN_SCALE;
                let y = 0.375 - delta / AREA_BOOLEAN_SCALE;
                let reach = if offset == 0.0 { 8.0 } else { 16384.0 };
                let raw = [
                    RawAreaPrimitive {
                        shape: vec![vec![
                            [0.0, y - x],
                            [reach, y + reach - x],
                            [reach, 4.0],
                            [0.0, 4.0],
                        ]],
                        fill_rule: FillRule::NonZero,
                        omitted_area_bound: 0.0,
                        incurred_area_error_bound: 0.0,
                    },
                    RawAreaPrimitive {
                        shape: vec![vec![
                            [0.0, y + x],
                            [reach, y + x - reach],
                            [reach, 4.0],
                            [0.0, 4.0],
                        ]],
                        fill_rule: FillRule::NonZero,
                        omitted_area_bound: 0.0,
                        incurred_area_error_bound: 0.0,
                    },
                ];
                p1_assert_rgba(
                    &raw,
                    [offset + 0.25, 0.375, offset + 2.75, 2.625],
                    ((offset + 4.0) as u32, 4),
                );
            }
        }
    }

    /// Retains standalone sub-byte slivers and charges the combined clip's own split certificate.
    ///
    /// # Panics
    /// Panics if a clipped sliver disappears, clipping is uncharged, or precision failure paints.
    #[test]
    fn p1_union_clip_retains_sliver_and_charges_clip_certificate_before_paint() {
        let never = || false;
        let limits = RasterizationLimits::new(100_000).unwrap();
        let sliver = [RawAreaPrimitive {
            shape: vec![rectangle(-0.25, 0.5, 1.75, 0.5 + 1.0e-7)],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        }];
        let clip = [0.25, 0.125, 0.875, 0.875];
        for old in [true, false] {
            let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
            let result = if old {
                p1_two_pass_reference(
                    &sliver,
                    Some(clip),
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                )
            } else {
                normalize_and_union(
                    &sliver,
                    Some(clip),
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                    None,
                )
            }
            .unwrap();
            assert!(
                pixel_area(&result, 0, 0) > 0.0,
                "a retained positive sliver must survive before byte quantization"
            );
        }
        p1_assert_rgba(&sliver, clip, (1, 1));
        let raw = || RawAreaPrimitive {
            shape: vec![vec![[0.05, 0.1], [0.95, 0.3], [0.2, 0.97]]],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        };
        let mut observed = AreaOmissionBudget::default();
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        normalize_and_union(&[raw()], None, &mut work, &mut observed, None).unwrap();
        assert_eq!(
            observed.0.value(),
            0.0,
            "the simple unclipped input has no split mutation"
        );
        let clip = Some([0.317, 0.293, 0.731, 0.809]);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        normalize_and_union(&[raw()], clip, &mut work, &mut observed, None).unwrap();
        let bound = observed.0.value();
        assert!(bound > 0.0 && bound < MAX_OMITTED_PIXEL_AREA);
        let mut omissions = AreaOmissionBudget::default();
        omissions
            .record(MAX_OMITTED_PIXEL_AREA - bound * 0.5)
            .unwrap();
        let mut pixels =
            allocate_linear_pixels(1, 1, background_pixel(RasterBackground::Transparent)).unwrap();
        let color = ColorValue {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        };
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let error = paint_ordered_primitive(
            &mut pixels,
            raw(),
            1,
            1,
            clip,
            &color,
            1.0,
            &mut work,
            &mut omissions,
        )
        .unwrap_err();
        assert_eq!(error.path(), "raster.area.precision");
        assert_eq!(pixels[0].alpha, 0.0);
    }

    /// Keeps actual-operation charges, cancellation and cumulative omission failures bounded.
    ///
    /// # Panics
    /// Panics if removed work raises allowances, shared diagnostics differ or a fresh request fails.
    #[test]
    fn p1_union_clip_preserves_limits_cancel_and_omission_errors() {
        let raw = [RawAreaPrimitive {
            shape: vec![rectangle(-1.0, -1.0, 3.0, 3.0)],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.0,
            incurred_area_error_bound: 0.0,
        }];
        let clip_rect = [0.25, 0.375, 1.75, 1.625];
        let clip = Some(clip_rect);
        let never = || false;
        let limits = RasterizationLimits::new(1_000).unwrap();
        let mut old = RasterWork::new(limits, RasterAntialiasing::On, &never);
        let mut new = RasterWork::new(limits, RasterAntialiasing::On, &never);
        p1_two_pass_reference(&raw, clip, &mut old, &mut AreaOmissionBudget::default()).unwrap();
        normalize_and_union(
            &raw,
            clip,
            &mut new,
            &mut AreaOmissionBudget::default(),
            None,
        )
        .unwrap();
        assert!(new.remaining_boolean_operations > old.remaining_boolean_operations);
        for reference in [true, false] {
            let mut work = RasterWork::new(
                limits.with_max_boolean_operations(0),
                RasterAntialiasing::On,
                &never,
            );
            let result = if reference {
                p1_two_pass_reference(&raw, clip, &mut work, &mut AreaOmissionBudget::default())
            } else {
                normalize_and_union(
                    &raw,
                    clip,
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                    None,
                )
            };
            assert_eq!(
                result.unwrap_err().path(),
                "raster.limits.boolean_operations"
            );
            let cancelled = || true;
            let mut work = RasterWork::new(limits, RasterAntialiasing::On, &cancelled);
            let result = if reference {
                p1_two_pass_reference(&raw, clip, &mut work, &mut AreaOmissionBudget::default())
            } else {
                normalize_and_union(
                    &raw,
                    clip,
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                    None,
                )
            };
            assert_eq!(result.unwrap_err().path(), "evaluation.cancelled");
            let empty = [RawAreaPrimitive {
                shape: Vec::new(),
                fill_rule: FillRule::NonZero,
                omitted_area_bound: MAX_OMITTED_PIXEL_AREA * 2.0,
                incurred_area_error_bound: 0.0,
            }];
            let mut work = RasterWork::new(limits, RasterAntialiasing::On, &never);
            let result = if reference {
                p1_two_pass_reference(&empty, clip, &mut work, &mut AreaOmissionBudget::default())
            } else {
                normalize_and_union(
                    &empty,
                    clip,
                    &mut work,
                    &mut AreaOmissionBudget::default(),
                    None,
                )
            };
            assert_eq!(result.unwrap_err().path(), "raster.area.precision");
        }
        p1_assert_rgba(&raw, clip_rect, (2, 2));
    }
}

#[cfg(test)]
pub(crate) mod restricted_retry_tests {
    use super::*;
    use std::cell::Cell;
    use toniator_domain::{GuideDimensionId, PathStrokeStyle, PatternMechanismId};
    use toniator_geometry::*;

    /// Builds a genuine restricted prepared stroke beside an earlier sampled circle output.
    /// # Panics
    /// Panics if deterministic finite fixture geometry does not produce restricted materialization.
    pub(crate) fn layer() -> RenderLayer {
        let canvas = Bounds::new(Point2::new(0., 0.), Point2::new(32., 24.)).unwrap();
        let mut points = vec![Point2::new(4., 5.), Point2::new(-20., 5.)];
        points.extend((0..24).map(|i| Point2::new(-40. - i as f64, 6. + (i % 3) as f64)));
        points.extend([Point2::new(-20., 16.), Point2::new(27., 16.)]);
        let path = CurvePath::polyline(points, PathClosure::Open).unwrap();
        let mut profile = Vec::new();
        for (i, segment) in path.segments().iter().enumerate() {
            for parameter in [0., 1.] {
                profile.push(StrokeProfileSample {
                    location: PathLocation::new(i, parameter).unwrap(),
                    center: segment.point_at(parameter).unwrap(),
                    normalized_thickness: 0.5,
                    width: 2.,
                });
            }
        }
        let samples = profile
            .iter()
            .map(|p| VariableWidthPathSample {
                location: p.location,
                width: p.width,
            })
            .collect::<Vec<_>>();
        let outline = ConstructionContext::new(ConstructionMode::Canvas, Some(canvas), false)
            .run(|| {
                build_variable_width_outline_cancellable(
                    &path,
                    &samples,
                    PathStrokeStyle::default(),
                    0.,
                    0.125,
                    VariableWidthOutlineLimits::new(100_000).unwrap(),
                    &|| false,
                )
            })
            .unwrap();
        assert!(matches!(
            outline.coverage,
            MaterializationCoverage::Canvas { .. }
        ));
        let stroke = CanonicalStroke::new(
            StructuralPathInstanceId::guide_dimension(GuideDimensionId(1), 0, 0),
            None,
            path,
            4.,
            PathStrokeStyle::default(),
            profile,
            outline,
        )
        .unwrap();
        let circle = CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal: 0,
            },
            center: Point2::new(10., 10.),
            radius: 2.,
            scope: SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: 0,
                accepted_ordinal: 0,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::NonZero,
        };
        RenderLayer::new_outputs(
            ChannelId(1),
            true,
            ColorValue {
                red: 0.2,
                green: 0.4,
                blue: 0.8,
                alpha: 1.,
            },
            0.5,
            vec![
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(1),
                    GeometryOutput::CanonicalMarks(vec![circle.clone()]),
                    Some(vec![ColorValue {
                        red: 0.8,
                        green: 0.2,
                        blue: 0.1,
                        alpha: 1.0,
                    }]),
                ),
                RenderOutputLayer::new(
                    toniator_domain::PatternOutputLayerId(2),
                    GeometryOutput::CanonicalConnections(CanonicalConnections {
                        strokes: vec![stroke],
                        isolated_points: vec![circle],
                    }),
                    None,
                ),
            ],
        )
        .unwrap()
    }

    /// Discards previously painted private pixels and counts logical progress once across restoration.
    /// # Panics
    /// Panics on changed complete pixels, duplicated progress, refunded work or altered mixed slots.
    #[test]
    fn split_retry_drops_painted_attempt_and_preserves_work_progress_and_slots() {
        for opaque in [false, true] {
            let mut layer = layer();
            if opaque {
                layer.opacity = 1.;
                layer.outputs[0].primitive_paints = None;
            }
            let restored = materialization::complete_restricted_stroke_layer(&layer, &|| false)
                .unwrap()
                .unwrap();
            assert!(Arc::ptr_eq(
                &layer.outputs[0].geometry,
                &restored.outputs[0].geometry
            ));
            if !opaque {
                assert!(Arc::ptr_eq(
                    layer.outputs[0].primitive_paints.as_ref().unwrap(),
                    restored.outputs[0].primitive_paints.as_ref().unwrap()
                ));
            }
            let GeometryOutput::CanonicalConnections(a) = layer.outputs[1].geometry() else {
                unreachable!()
            };
            let GeometryOutput::CanonicalConnections(b) = restored.outputs[1].geometry() else {
                unreachable!()
            };
            assert_eq!(a.isolated_points, b.isolated_points);
            let limits = RasterizationLimits::default();
            let mut reference = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
            let expected = rasterize_area_layer(
                &restored,
                32,
                24,
                CanonicalRasterTransform::native(),
                None,
                &mut reference,
            )
            .unwrap();
            let progress = std::sync::Mutex::new(Vec::new());
            let report = |done, total| progress.lock().unwrap().push((done, total));
            let mut work =
                RasterWork::with_progress(limits, RasterAntialiasing::On, &|| false, 3, &report);
            let attempts = Cell::new(0);
            let first_remaining = Cell::new((0, 0));
            let actual = with_complete_stroke_retry(&layer, &mut work, |layer, work, omissions| {
                attempts.set(attempts.get() + 1);
                let pixels = rasterize_area_layer_once(
                    layer,
                    32,
                    24,
                    CanonicalRasterTransform::native(),
                    None,
                    work,
                    omissions,
                )?;
                if attempts.get() == 1 {
                    first_remaining.set((work.remaining_edges, work.remaining_boolean_operations));
                    omissions.record_split_certificate(MAX_OMITTED_PIXEL_AREA * 2.)?;
                }
                Ok(pixels)
            })
            .unwrap();
            assert_eq!(
                actual
                    .iter()
                    .map(|p| [
                        p.red.to_bits(),
                        p.green.to_bits(),
                        p.blue.to_bits(),
                        p.alpha.to_bits()
                    ])
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|p| [
                        p.red.to_bits(),
                        p.green.to_bits(),
                        p.blue.to_bits(),
                        p.alpha.to_bits()
                    ])
                    .collect::<Vec<_>>()
            );
            assert_eq!(attempts.get(), 2);
            assert_eq!(work.completed_units, 3);
            assert_eq!(*progress.lock().unwrap(), vec![(1, 3), (2, 3), (3, 3)]);
            assert!(work.remaining_edges < first_remaining.get().0);
            assert!(work.remaining_boolean_operations < first_remaining.get().1);
            assert_eq!(work.suppressed_retry_units, 0);
        }
    }

    /// Rejects ordinary precision/resource failures without restoration and retries typed failures once.
    /// # Panics
    /// Panics if unrelated failures gain retries, passing geometry restores, or a second failure recurses.
    #[test]
    fn retry_origin_is_private_typed_and_second_failure_is_final() {
        let layer = layer();
        for kind in 0..8 {
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            let calls = Cell::new(0);
            let result = with_complete_stroke_retry::<()>(&layer, &mut work, |_, _, omissions| {
                calls.set(calls.get() + 1);
                match kind {
                    0 => omissions.record(MAX_OMITTED_PIXEL_AREA * 2.),
                    1 => omissions.record_incurred(MAX_OMITTED_PIXEL_AREA * 2.),
                    2 => omissions.record_split_certificate(f64::INFINITY),
                    3 => Err(area_error(
                        "raster.area.precision",
                        "Boolean splitting did not converge within bounded precision attempts",
                    )),
                    4 => Err(area_error(
                        "raster.area.precision",
                        "Boolean output cleanup has no split certificate",
                    )),
                    5 => Err(area_error(
                        "raster.area.precision",
                        "Boolean split certificate exceeds checked integer bounds",
                    )),
                    6 => Err(area_error(
                        "raster.limits.boolean_operations",
                        "Boolean operation limit exceeded",
                    )),
                    _ => Err(area_error(
                        "evaluation.cancelled",
                        "rasterization was cancelled",
                    )),
                }
            });
            assert!(result.is_err());
            assert_eq!(calls.get(), 1, "kind={kind}");
        }
        let context = ConstructionContext::new(ConstructionMode::Complete, None, true);
        context.run(|| {
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            assert_eq!(
                with_complete_stroke_retry(&layer, &mut work, |_, _, _| Ok(7)).unwrap(),
                7
            );
            assert_eq!(
                context
                    .measurements
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .full_rematerializations,
                0
            );
            let calls = Cell::new(0);
            assert!(
                with_complete_stroke_retry::<()>(&layer, &mut work, |_, _, omissions| {
                    calls.set(calls.get() + 1);
                    omissions.record_split_certificate(MAX_OMITTED_PIXEL_AREA * 2.)
                })
                .is_err()
            );
            assert_eq!(calls.get(), 2);
            assert_eq!(
                context
                    .measurements
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .full_rematerializations,
                1
            );
        });
        let complete = materialization::complete_restricted_stroke_layer(&layer, &|| false)
            .unwrap()
            .unwrap();
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let calls = Cell::new(0);
        assert!(
            with_complete_stroke_retry::<()>(&complete, &mut work, |_, _, omissions| {
                calls.set(calls.get() + 1);
                omissions.record_split_certificate(MAX_OMITTED_PIXEL_AREA * 2.)
            })
            .is_err()
        );
        assert_eq!(calls.get(), 1);
    }

    /// Preserves cancellation between stages and does not reset exhausted request-wide work on retry.
    /// # Panics
    /// Panics if cancellation restores geometry or either consumed work allowance is refunded.
    #[test]
    fn retry_keeps_cancel_and_consumed_resource_authority() {
        let layer = layer();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let cancel = || cancelled.load(std::sync::atomic::Ordering::Relaxed);
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &cancel,
        );
        let error = with_complete_stroke_retry::<()>(&layer, &mut work, |_, _, omissions| {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            omissions.record_split_certificate(MAX_OMITTED_PIXEL_AREA * 2.)
        })
        .unwrap_err();
        assert_eq!(error.path(), "evaluation.cancelled");
        for boolean in [false, true] {
            let mut work = RasterWork::new(
                RasterizationLimits::new(1).unwrap(),
                RasterAntialiasing::On,
                &|| false,
            );
            let calls = Cell::new(0);
            let error =
                with_complete_stroke_retry::<()>(&layer, &mut work, |_, work, omissions| {
                    calls.set(calls.get() + 1);
                    if calls.get() == 1 {
                        if boolean {
                            work.remaining_boolean_operations = 0;
                        } else {
                            work.edge()?;
                        }
                        return omissions.record_split_certificate(MAX_OMITTED_PIXEL_AREA * 2.);
                    }
                    if boolean {
                        assert_eq!(work.remaining_boolean_operations, 0);
                        Err(area_error(
                            "raster.limits.boolean_operations",
                            "Boolean operation limit exceeded",
                        ))
                    } else {
                        work.edge()
                    }
                })
                .unwrap_err();
            assert_eq!(calls.get(), 2);
            assert_eq!(
                error.path(),
                if boolean {
                    "raster.limits.boolean_operations"
                } else {
                    "raster.limits.flattened_edges"
                }
            );
        }
    }

    /// Refuses exhausted streaming preparation before any PNG header reaches the staging sink.
    /// # Panics
    /// Panics if shared resource errors publish bytes or are converted into an unbounded retry.
    #[test]
    fn streaming_resource_failure_precedes_header() {
        let mut layer = layer();
        layer.outputs[0].primitive_paints = None;
        let scene = RenderScene::new(
            toniator_domain::CanvasSpec {
                width: 32.,
                height: 24.,
            },
            "retry-family".into(),
            "retry-realization".into(),
            vec![layer],
        )
        .unwrap();
        let mut bytes = Vec::new();
        let error = write_png_streaming(
            &scene,
            StreamingRasterTarget::new(32, 24).unwrap(),
            PngStreamOptions::default(),
            RasterizationLimits::new(1).unwrap(),
            &mut bytes,
            &|| false,
            &|_, _| {},
        )
        .unwrap_err();
        assert_eq!(error.path(), "raster.limits.flattened_edges");
        assert!(bytes.is_empty());
    }
}

#[cfg(test)]
mod final_refinement_tests {
    use super::*;
    use std::cell::Cell;
    /// Enables refinement only after ordinary and complete-stroke failures, sharing all consumed work.
    /// # Panics
    /// Panics on reordered successful routes, repeated refinement, state leaks or refunded resources.
    #[test]
    fn final_refinement_preserves_prior_success_and_retry_state() {
        let layer = restricted_retry_tests::layer();
        for accepted_attempt in [1, 2, 3] {
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            let initial = work.remaining_edges;
            let calls = Cell::new(0);
            let value = with_complete_stroke_retry(&layer, &mut work, |_, work, budget| {
                calls.set(calls.get() + 1);
                work.edge()?;
                assert_eq!(work.refine_final_overlay, calls.get() == 3);
                if calls.get() == accepted_attempt {
                    return Ok(7);
                }
                budget.record_final_split_certificate(2e-6)?;
                Ok(0)
            })
            .unwrap();
            assert_eq!(value, 7);
            assert_eq!(calls.get(), accepted_attempt);
            assert_eq!(work.remaining_edges, initial - accepted_attempt);
            assert!(!work.refine_final_overlay);
            assert_eq!(work.suppressed_retry_units, 0);
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &cancelled,
        );
        let calls = Cell::new(0);
        let error = with_complete_stroke_retry::<()>(&layer, &mut work, |_, _, budget| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            budget.record_final_split_certificate(2e-6)
        })
        .unwrap_err();
        assert_eq!(error.path(), "evaluation.cancelled");
        assert_eq!(calls.get(), 2);
        assert!(!work.refine_final_overlay);
        assert_eq!(work.suppressed_retry_units, 0);
    }

    /// Retains earlier layer debt and denies refinement to normalization or cumulative-only failures.
    /// # Panics
    /// Panics if an unrelated budget class gains final-overlay authority or the accepted-grid units drift.
    #[test]
    fn final_refinement_keeps_debt_classification_and_grid_units() {
        let mut budget = AreaOmissionBudget::default();
        budget.record(8e-7).unwrap();
        assert!(budget.record_final_split_certificate(4e-7).is_err());
        assert_eq!(budget.2, Some(AreaFailureKind::SplitCertificateBudget));
        assert!(budget.total_bound() > MAX_OMITTED_PIXEL_AREA);
        let work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let ledger = AreaDebtLedger {
            events: vec![AreaDebt::Normalization {
                bound: 2e-6,
                boxes: None,
            }],
        };
        assert!(
            !ledger
                .certify([0., 0., 1., 1.], &work)
                .err()
                .unwrap()
                .final_split_budget
        );
        let area = 1_234_567_890_123_456_u128;
        assert_eq!(
            area_split_bound(area),
            area_split_bound_at_scale(area * 16, AREA_BOOLEAN_SCALE * 4.0)
        );
        let region = AreaSplitRegion {
            doubled_area: area * 16,
            bounds: [0., 0., 1., 1.],
            scale: AREA_BOOLEAN_SCALE * 4.0,
        };
        assert_eq!(
            area_spatial_split_bound(1.0, &[region], [0., 0., 1., 1.], [0., 0., 2., 2.], &work)
                .unwrap(),
            area_split_bound(area)
        );
        let raw = vec![vec![vec![
            [0., 0.],
            [1., 1.],
            [0., 1.],
            [1., 0.333333333333],
        ]]];
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        work.refine_final_overlay = true;
        let mut deferred = AreaOmissionBudget {
            3: Some(AreaDebtLedger::default()),
            ..Default::default()
        };
        area_overlay(
            &raw,
            FloatRect::new(0., 1., 0., 1.).unwrap(),
            FillRule::NonZero,
            &mut work,
            &mut deferred,
            None,
        )
        .unwrap();
        assert!(
            deferred
                .3
                .unwrap()
                .events
                .iter()
                .any(|e| matches!(e, AreaDebt::Normalization { .. }))
        );
    }
}

#[cfg(test)]
mod retained_debt_tests {
    use super::*;
    /// Checks ordered replay, strict boundary/unknown behavior and debt independent of paints.
    /// # Panics
    /// Panics when replay weakens global bounds or changes first-failure retry authority.
    #[test]
    fn ordered_region_debts_keep_global_and_first_failure_authority() {
        let work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let mut ledger = AreaDebtLedger::default();
        ledger
            .push(AreaDebt::Normalization {
                bound: 2e-6,
                boxes: Some([[10., 10., 20., 20.]; 2]),
            })
            .unwrap();
        assert_eq!(
            ledger
                .certify([0., 0., 9., 9.], &work)
                .unwrap_or_else(|_| panic!("outside proof")),
            0.
        );
        for region in [[0., 0., 10., 10.], [12., 12., 13., 13.]] {
            assert!(ledger.certify(region, &work).err().unwrap().split_budget);
        }
        let combined = AreaDebtLedger {
            events: vec![
                AreaDebt::Normalization {
                    bound: 6e-7,
                    boxes: Some([[0., 0., 2., 2.]; 2]),
                },
                AreaDebt::Normalization {
                    bound: 6e-7,
                    boxes: Some([[8., 0., 10., 2.]; 2]),
                },
            ],
        };
        assert!(combined.certify([0., 0., 2., 2.], &work).is_ok());
        assert!(combined.certify([8., 0., 10., 2.], &work).is_ok());
        assert!(combined.certify([0., 0., 10., 2.], &work).is_err());
        ledger.events[0] = AreaDebt::Normalization {
            bound: 2e-6,
            boxes: None,
        };
        assert!(ledger.certify([0., 0., 1., 1.], &work).is_err());
        ledger.events = vec![
            AreaDebt::Regular(8e-7),
            AreaDebt::Incurred(4e-7),
            AreaDebt::Split(1e-8),
        ];
        assert!(
            !ledger
                .certify([0., 0., 1., 1.], &work)
                .err()
                .unwrap()
                .split_budget
        );
        ledger.events = vec![
            AreaDebt::Regular(8e-7),
            AreaDebt::Split(4e-7),
            AreaDebt::Incurred(1e-8),
        ];
        assert!(
            ledger
                .certify([0., 0., 1., 1.], &work)
                .err()
                .unwrap()
                .split_budget
        );
        assert!(
            ledger
                .certify(
                    [0., 0., 1., 1.],
                    &RasterWork::new(
                        RasterizationLimits::default(),
                        RasterAntialiasing::On,
                        &|| true
                    )
                )
                .is_err()
        );
    }
}

#[cfg(test)]
mod retained_empty_tests {
    use super::*;
    /// Keeps actual collapsed/empty normalization debt after PreparedAreaLayer drops empty paints.
    /// # Panics
    /// Panics if empty accepted geometry drops charges or changes global failure origin.
    #[test]
    fn empty_prepared_paint_retains_global_debt() {
        let mut budget = AreaOmissionBudget {
            3: Some(AreaDebtLedger::default()),
            ..Default::default()
        };
        let mut work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let mut prepared = PreparedAreaLayer {
            paints: Vec::new(),
            sampled: None,
            opacity: 1.0,
        };
        for bound in [8e-7, 4e-7] {
            let raw = [RawAreaPrimitive {
                shape: Vec::new(),
                fill_rule: FillRule::NonZero,
                omitted_area_bound: bound,
                incurred_area_error_bound: 0.,
            }];
            let shapes = normalize_and_union(&raw, None, &mut work, &mut budget, None).unwrap();
            prepared
                .push(
                    shapes,
                    &ColorValue {
                        red: 1.,
                        green: 0.,
                        blue: 0.,
                        alpha: 1.,
                    },
                    0.5,
                )
                .unwrap();
        }
        assert!(prepared.paints.is_empty());
        let failure = budget
            .3
            .unwrap()
            .certify([0., 0., 1., 1.], &work)
            .err()
            .unwrap();
        assert_eq!(failure.error.path(), "raster.area.precision");
        assert!(!failure.split_budget);
    }
}

#[cfg(test)]
mod spatial_split_tests {
    use super::*;

    /// Retains visible pixels and exact global solved contours while excluding only distant final split debt.
    /// # Panics
    /// Panics if the deterministic final-clip certificate is absent, a full-layer failure is waived,
    /// or viewport proof changes geometry, consumed work, collapsed debt, or cancellation authority.
    #[test]
    fn final_clip_spatial_proof_repairs_only_proven_invisible_debt() {
        let raw = || {
            vec![
                RawAreaPrimitive {
                    shape: vec![vec![[10.05, 10.1], [10.95, 10.3], [10.2, 10.97]]],
                    fill_rule: FillRule::NonZero,
                    omitted_area_bound: 0.,
                    incurred_area_error_bound: 0.,
                },
                RawAreaPrimitive {
                    shape: vec![vec![[10., 10.], [10.9, 10.], [10.9, 10.9], [10., 10.9]]],
                    fill_rule: FillRule::NonZero,
                    omitted_area_bound: 0.,
                    incurred_area_error_bound: 0.,
                },
                RawAreaPrimitive {
                    shape: vec![vec![[0., 0.], [0.8, 0.], [0.8, 0.8], [0., 0.8]]],
                    fill_rule: FillRule::NonZero,
                    omitted_area_bound: 0.,
                    incurred_area_error_bound: 0.,
                },
            ]
        };
        let limits = RasterizationLimits::new(100_000).unwrap();
        let clip = Some([0., 0., 20., 20.]);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut global = AreaOmissionBudget::default();
        let expected =
            normalize_owned_and_union(raw(), clip, &mut work, &mut global, None).unwrap();
        let debt = global.total_bound();
        assert!(debt > 0. && debt < MAX_OMITTED_PIXEL_AREA);
        let consumed = work.remaining_boolean_operations;
        let mut local_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut local = AreaOmissionBudget::default();
        local.record(MAX_OMITTED_PIXEL_AREA - debt * 0.5).unwrap();
        let actual = normalize_owned_and_union(
            raw(),
            clip,
            &mut local_work,
            &mut local,
            Some([0., 0., 1., 1.]),
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(local_work.remaining_boolean_operations, consumed);
        let mut visible_area = 0.;
        for_each_area_pixel(&actual, 1, 1, &mut local_work, |_, q| visible_area += q).unwrap();
        assert!(visible_area > 0.6);
        let mut whole = AreaOmissionBudget::default();
        whole.record(MAX_OMITTED_PIXEL_AREA - debt * 0.5).unwrap();
        let error = normalize_owned_and_union(
            raw(),
            clip,
            &mut RasterWork::new(limits, RasterAntialiasing::On, &|| false),
            &mut whole,
            Some([0., 0., 20., 20.]),
        )
        .unwrap_err();
        assert_eq!(error.path(), "raster.area.precision");
        let mut ledger = AreaOmissionBudget {
            3: Some(AreaDebtLedger::default()),
            ..Default::default()
        };
        ledger.record(MAX_OMITTED_PIXEL_AREA - debt * 0.5).unwrap();
        let mut retained_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        normalize_owned_and_union(
            raw(),
            clip,
            &mut retained_work,
            &mut ledger,
            Some([0., 0., 20., 20.]),
        )
        .unwrap();
        let ledger = ledger.3.unwrap();
        assert!(
            ledger
                .events
                .iter()
                .any(|e| matches!(e, AreaDebt::SpatialSplit { .. }))
        );
        for _ in 0..2 {
            assert!(ledger.certify([0., 0., 1., 1.], &retained_work).is_ok());
            assert!(ledger.certify([0., 0., 20., 20.], &retained_work).is_err());
        }
        assert!(
            ledger
                .certify(
                    [0., 0., 1., 1.],
                    &RasterWork::new(limits, RasterAntialiasing::On, &|| true)
                )
                .is_err()
        );
        let mut capped = AreaOmissionBudget {
            3: Some(AreaDebtLedger::default()),
            ..Default::default()
        };
        capped.record(MAX_OMITTED_PIXEL_AREA - debt * 0.5).unwrap();
        retained_work.remaining_spatial_certificate_bytes = 0;
        normalize_owned_and_union(
            raw(),
            clip,
            &mut retained_work,
            &mut capped,
            Some([0., 0., 1., 1.]),
        )
        .unwrap();
        let capped = capped.3.unwrap();
        assert!(
            !capped
                .events
                .iter()
                .any(|e| matches!(e, AreaDebt::SpatialSplit { .. }))
        );
        assert!(capped.certify([0., 0., 1., 1.], &retained_work).is_err());
    }

    /// Checks exact whole-view accumulation, strict support boundaries and global non-split debt.
    /// # Panics
    /// Panics if two independently admitted crops can reset the undivided union budget or if
    /// touching/unknown support, incurred debt or ordinary omission loses authority.
    #[test]
    fn spatial_split_replay_keeps_whole_layer_budget_and_conservative_fallback() {
        let work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let part = 1_200_000_000_000_000_000_u128;
        let global = area_split_bound(part * 2);
        let regions = vec![
            AreaSplitRegion {
                scale: AREA_BOOLEAN_SCALE,
                doubled_area: part,
                bounds: [0., 0., 2., 2.],
            },
            AreaSplitRegion {
                scale: AREA_BOOLEAN_SCALE,
                doubled_area: part,
                bounds: [8., 0., 10., 2.],
            },
        ];
        let mut ledger = AreaDebtLedger::default();
        ledger
            .push(AreaDebt::SpatialSplit {
                bound: global,
                regions: regions.clone(),
                full_clip: [0., 0., 20., 20.],
            })
            .unwrap();
        assert!(ledger.certify([0., 0., 2., 2.], &work).is_ok());
        assert!(ledger.certify([8., 0., 10., 2.], &work).is_ok());
        assert!(ledger.certify([0., 0., 10., 2.], &work).is_err());
        assert_eq!(
            area_spatial_split_bound(
                global,
                &regions,
                [-1., -1., 11., 3.],
                [0., 0., 20., 20.],
                &work
            )
            .unwrap(),
            global
        );
        assert!(
            area_spatial_split_bound(
                global,
                &regions,
                [2., 0., 8., 2.],
                [0., 0., 20., 20.],
                &work
            )
            .unwrap()
                > MAX_OMITTED_PIXEL_AREA
        );
        assert_eq!(
            area_spatial_split_bound(
                global,
                &regions,
                [f64::NAN, 0., 1., 1.],
                [0., 0., 20., 20.],
                &work
            )
            .unwrap(),
            global
        );
        // Even wholly off-canvas guards retain their scalar debt for a complete-canvas query.
        let guards = vec![AreaSplitRegion {
            scale: AREA_BOOLEAN_SCALE,
            doubled_area: part * 2,
            bounds: [30., 30., 31., 31.],
        }];
        assert_eq!(
            area_spatial_split_bound(
                global,
                &guards,
                [0., 0., 20., 20.],
                [0., 0., 20., 20.],
                &work
            )
            .unwrap(),
            global
        );
        assert_eq!(
            area_spatial_split_bound(global, &guards, [0., 0., 1., 1.], [0., 0., 20., 20.], &work)
                .unwrap(),
            0.
        );
        let unknown = vec![AreaSplitRegion {
            scale: AREA_BOOLEAN_SCALE,
            doubled_area: part,
            bounds: [f64::NAN; 4],
        }];
        assert_eq!(
            area_spatial_split_bound(
                global,
                &unknown,
                [0., 0., 1., 1.],
                [0., 0., 20., 20.],
                &work
            )
            .unwrap(),
            global
        );
        let bytes = ledger.storage_bytes().unwrap();
        assert!(
            bytes
                >= ledger.events.capacity() * std::mem::size_of::<AreaDebt>()
                    + regions.len() * std::mem::size_of::<AreaSplitRegion>()
        );
        ledger.push(AreaDebt::Regular(8e-7)).unwrap();
        ledger.push(AreaDebt::Incurred(4e-7)).unwrap();
        assert!(ledger.certify([20., 20., 21., 21.], &work).is_err());
    }

    /// Encloses complete long-triangle readbacks near wide integer casts and rejects incomplete metadata.
    /// # Panics
    /// Panics if any adapter-mapped endpoint escapes its support or missing area can acquire a waiver.
    #[test]
    fn spatial_split_support_encloses_actual_adapter_readbacks() {
        let work = RasterWork::new(
            RasterizationLimits::default(),
            RasterAntialiasing::On,
            &|| false,
        );
        let rect = FloatRect::new(-10_000., 20_000., -12_000., 18_000.).unwrap();
        let adapter = FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(
            rect,
            AREA_BOOLEAN_SCALE,
        )
        .unwrap();
        let endpoints = [
            [-9_999.123456789, 17_999.2],
            [19_999.4, -11_999.1],
            [20.1, 20.3],
        ]
        .map(|p| adapter.try_float_to_int(&p).unwrap());
        let bounds = [
            endpoints.iter().map(|p| p.x).min().unwrap(),
            endpoints.iter().map(|p| p.y).min().unwrap(),
            endpoints.iter().map(|p| p.x).max().unwrap(),
            endpoints.iter().map(|p| p.y).max().unwrap(),
        ];
        let regions = vec![CheckedSplitRegion {
            bounds,
            doubled_area: 11,
        }];
        let mapped = area_split_regions(Some(regions.clone()), 11, &adapter, &work)
            .unwrap()
            .unwrap();
        for p in endpoints {
            let actual = adapter.int_to_float(&p);
            for axis in 0..2 {
                assert!(
                    mapped[0].bounds[axis] <= actual[axis]
                        && actual[axis] <= mapped[0].bounds[axis + 2]
                );
            }
        }
        assert!(
            area_split_regions(Some(regions), 12, &adapter, &work)
                .unwrap()
                .is_none()
        );
        assert!(
            area_split_regions(None, 11, &adapter, &work)
                .unwrap()
                .is_none()
        );
    }
}
