//! Uniform channel ink is integrated as geometric coverage depth before pixel alpha composition.
use super::*;

/// Prepares nested footprints C_d={point covered by at least d primitives} on one checked grid.
/// Every primitive is independently normalized before its winding contributes one unit. Existing
/// Boolean, edge, cancellation and absolute-error ledgers bound all work; opacity never discards
/// a positive footprint or permits an approximation with a smaller certificate budget.
/// # Errors
/// Returns the shared allocation, cancellation, geometry, precision or resource diagnostic.
pub(super) fn prepare(
    outputs: &[&RenderOutputLayer],
    width: u32,
    height: u32,
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(Vec<AreaShapes>, usize), RenderError> {
    prepare_visible(
        outputs,
        transform,
        clip,
        area_visible_bounds(width, height, clip),
        work,
        omissions,
    )
}

/// Builds depth levels for an explicit finite final-consumer rectangle with the shared ledgers.
/// # Errors
/// Returns the same checked diagnostics as raster preparation without allocating pixel storage.
fn prepare_visible(
    outputs: &[&RenderOutputLayer],
    transform: CanonicalRasterTransform,
    clip: Option<[f64; 4]>,
    visible: [f64; 4],
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(Vec<AreaShapes>, usize), RenderError> {
    let mut raw = Vec::new();
    let mut units = 0usize;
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
                        area_error("raster.allocation", "coverage primitive allocation failed")
                    })?;
                    raw.push(primitive);
                    Ok(())
                },
            )?)
            .ok_or(area_error(
                "raster.area.work",
                "coverage primitive count overflows",
            ))?;
    }
    prepare_raw(raw, units, clip, visible, work, omissions)
}

/// Normalizes each primitive, then splits one shared arrangement for every geometric depth band.
/// A merged edge's subject multiplicity and maximum-depth-weighted clip multiplicity certify
/// the sum of threshold fill differences once. All normalization/incurred error remains cumulative.
/// The actual canvas scopes spatial proof; every level retains the same sampled clip, grid and
/// request-wide work/cancellation authority. This path never changes authored or channel opacity.
/// # Errors
/// Returns shared checked normalization, Boolean, cancellation, allocation or precision diagnostics.
fn prepare_raw(
    raw: Vec<RawAreaPrimitive>,
    units: usize,
    clip: Option<[f64; 4]>,
    visible: [f64; 4],
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(Vec<AreaShapes>, usize), RenderError> {
    if !raw.iter().any(|p| !p.shape.is_empty()) {
        let empty = normalize_owned_and_union(raw, clip, work, omissions, Some(visible))?;
        return Ok((vec![empty], units));
    }
    let rect = area_adapter(&raw, Some(visible), work)?;
    let maximum_depth = raw.len();
    let mut positive: AreaShapes = Vec::new();
    for primitive in raw {
        work.check()?;
        omissions.record_incurred(primitive.incurred_area_error_bound)?;
        if primitive.shape.is_empty() {
            omissions.record(primitive.omitted_area_bound)?;
            continue;
        }
        let mut bound =
            area_collapsed_contour_bound(&primitive.shape, primitive.fill_rule, rect, work)?;
        let normalized = area_overlay(
            std::slice::from_ref(&primitive.shape),
            rect,
            primitive.fill_rule,
            work,
            omissions,
            Some(visible),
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
        omissions.record(bound)?;
        for mut shape in normalized {
            // Positive winding counts one normalized outer and subtracts each of its holes.
            if let Some(ring) = shape.first()
                && area_signed_contour(ring, work)? < 0.0
            {
                for ring in &mut shape {
                    ring.reverse();
                }
            }
            positive
                .try_reserve(1)
                .map_err(|_| area_error("raster.allocation", "coverage shape allocation failed"))?;
            positive.push(shape);
        }
    }
    if work.refine_final_overlay {
        // Preserve the existing exceptional exact-lift route, including its original range guards.
        let levels = prepare_refined_depths(
            &positive,
            maximum_depth,
            rect,
            clip,
            visible,
            work,
            omissions,
        )?;
        return Ok((levels, units));
    }
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "coverage Boolean grid cannot represent geometry bounds",
                )
            })?;
    let edges = positive
        .iter()
        .flatten()
        .try_fold(0usize, |n, ring| n.checked_add(ring.len()))
        .and_then(|n| n.checked_add(4))
        .ok_or(area_error(
            "raster.area.work",
            "coverage edge count overflows",
        ))?;
    let clip_shape = vec![vec![vec![
        [visible[0], visible[1]],
        [visible[2], visible[1]],
        [visible[2], visible[3]],
        [visible[0], visible[3]],
    ]]];
    let bounds = adapter
        .try_float_to_int(&[rect.min_x, rect.min_y])
        .ok()
        .zip(adapter.try_float_to_int(&[rect.max_x, rect.max_y]).ok())
        .map(|(lo, hi)| [lo.x, lo.y, hi.x, hi.y]);
    let overlay = area_overlay_builder(adapter.clone(), edges)
        .unsafe_add_source(&positive, ShapeType::Subject)
        .unsafe_add_source(&clip_shape, ShapeType::Clip);
    let mut control =
        CheckedOverlayControl::new(work.remaining_boolean_operations, work.is_cancelled);
    if let Some(bounds) = bounds
        && (omissions.3.is_none()
            || work.remaining_spatial_certificate_bytes
                >= 1024 * std::mem::size_of::<AreaSplitRegion>())
    {
        control = control.with_spatial_certificate(bounds);
    }
    let result = overlay.into_overlay_checked_depths(maximum_depth, &mut control);
    work.remaining_boolean_operations -= control.operations();
    let (levels, doubled_area) = result.map_err(checked_overlay_error)?;
    work.check()?;
    // One multiplicity-weighted mutation proof bounds the SUM of all threshold fill errors.
    // Never replace a sum of unrelated operations with a maximum or a per-depth/tile allowance.
    if doubled_area != 0 {
        let bound = area_split_bound_at_scale(doubled_area, AREA_BOOLEAN_SCALE);
        let full_clip = clip.unwrap_or(visible);
        if let Some(regions) = area_split_regions(
            control.take_spatial_certificate(),
            doubled_area,
            &adapter,
            work,
        )? {
            if let Some(ledger) = &mut omissions.3 {
                let bytes = regions.capacity() * std::mem::size_of::<AreaSplitRegion>();
                if bytes <= work.remaining_spatial_certificate_bytes {
                    work.remaining_spatial_certificate_bytes -= bytes;
                    ledger.push(AreaDebt::SpatialSplit {
                        bound,
                        regions,
                        full_clip,
                    })?;
                } else {
                    ledger.push(AreaDebt::Split(bound))?;
                }
            } else {
                omissions.record_final_split_certificate(area_spatial_split_bound(
                    bound, &regions, visible, full_clip, work,
                )?)?;
            }
        } else {
            omissions.record_final_split_certificate(bound)?;
        }
    }
    Ok((levels, units))
}

/// Preserves the former bounded final-grid retry after a typed whole-layer certificate failure.
/// Only the existing retry flag reaches this exceptional route; its exact fourfold integer lift,
/// common origin, representability checks and cumulative per-depth debt remain authoritative.
/// # Errors
/// Returns unchanged precision, work, allocation, cancellation or unavailable-refinement failures.
fn prepare_refined_depths(
    positive: &AreaShapes,
    maximum_depth: usize,
    rect: FloatRect<f64>,
    clip: Option<[f64; 4]>,
    visible: [f64; 4],
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<Vec<AreaShapes>, RenderError> {
    let mut levels = Vec::new();
    let adapter =
        FloatPointAdapter::<AreaPoint, i64>::try_with_scale_conservative(rect, AREA_BOOLEAN_SCALE)
            .map_err(|_| {
                area_error(
                    "raster.area.precision",
                    "coverage Boolean grid cannot represent geometry bounds",
                )
            })?;
    let edges = positive
        .iter()
        .flatten()
        .try_fold(0usize, |n, ring| n.checked_add(ring.len()))
        .ok_or(area_error(
            "raster.area.work",
            "coverage edge count overflows",
        ))?;
    // A reverse-wound enclosing rectangle subtracts one everywhere inside the complete run.
    // Thus Positive on original footprints minus d-1 rectangles extracts exactly C_d without
    // requiring a new fill rule or allowing unnormalized primitive self-overlaps to add depth.
    let offset = vec![vec![vec![
        [rect.min_x, rect.min_y],
        [rect.min_x, rect.max_y],
        [rect.max_x, rect.max_y],
        [rect.max_x, rect.min_y],
    ]]];
    let clip_shape = vec![vec![vec![
        [visible[0], visible[1]],
        [visible[2], visible[1]],
        [visible[2], visible[3]],
        [visible[0], visible[3]],
    ]]];
    for depth in 1..=maximum_depth {
        work.check()?;
        let count = (depth - 1)
            .checked_mul(4)
            .and_then(|n| n.checked_add(edges))
            .and_then(|n| n.checked_add(4))
            .ok_or(area_error(
                "raster.area.work",
                "coverage overlay edge count overflows",
            ))?;
        let mut overlay = area_overlay_builder(adapter.clone(), count)
            .unsafe_add_source(&positive, ShapeType::Subject)
            .unsafe_add_source(&clip_shape, ShapeType::Clip);
        for _ in 1..depth {
            work.check()?;
            overlay = overlay.unsafe_add_source(&offset, ShapeType::Subject);
        }
        let shapes = area_checked_overlay(
            overlay,
            OverlayRule::Intersect,
            FillRule::Positive,
            work,
            omissions,
            AreaOverlayPurpose::Final,
            Some((rect, visible, clip.unwrap_or(visible))),
        )?;
        if shapes.is_empty() {
            break;
        }
        levels
            .try_reserve(1)
            .map_err(|_| area_error("raster.allocation", "coverage depth allocation failed"))?;
        levels.push(shapes);
    }
    Ok(levels)
}

/// Prepares canonical-coordinate SVG depth geometry under an explicit bounded edge allowance.
/// SVG uses a canvas-relative 1e-7 depth sagitta; raster consumers retain their output-pixel tolerance.
/// # Errors
/// Returns checked normalization, Boolean work, allocation, precision or cancellation diagnostics.
pub(crate) fn svg_levels(
    outputs: &[&RenderOutputLayer],
    canvas: &CanvasSpec,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<(Vec<AreaShapes>, usize), RenderError> {
    let previous_edges = work.remaining_edges;
    let visible = [0.0, 0.0, canvas.width, canvas.height];
    let (levels, _) = prepare_visible(
        outputs,
        CanonicalRasterTransform::native(),
        Some(visible),
        visible,
        work,
        omissions,
    )?;
    Ok((levels, previous_edges - work.remaining_edges))
}

/// Extracts higher circle depths only from graph-certified possible triple participants.
/// Every omitted circle is proven unable to cover a point of multiplicity three or greater.
/// # Errors
/// Returns the unchanged request-wide edge/Boolean, precision, cancellation or allocation diagnostic.
pub(crate) fn svg_circle_levels(
    circles: &[(Point2, f64)],
    canvas: &CanvasSpec,
    work: &mut RasterWork<'_>,
    omissions: &mut AreaOmissionBudget,
) -> Result<Vec<AreaShapes>, RenderError> {
    let visible = [0.0, 0.0, canvas.width, canvas.height];
    let mut raw = Vec::new();
    for &(center, radius) in circles {
        work.check()?;
        let (shape, omitted_area_bound) =
            area_circle(center, radius, CanonicalRasterTransform::native(), work)?;
        raw.try_reserve(1).map_err(|_| {
            area_error("raster.allocation", "higher circle depth allocation failed")
        })?;
        raw.push(RawAreaPrimitive {
            shape: shape.unwrap_or_default(),
            fill_rule: FillRule::NonZero,
            omitted_area_bound,
            incurred_area_error_bound: 0.0,
        });
    }
    let (mut levels, _) = prepare_raw(raw, circles.len(), Some(visible), visible, work, omissions)?;
    if levels.len() <= 2 {
        return Ok(Vec::new());
    }
    Ok(levels.split_off(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds three visible coincident footprints and distant intersecting positive footprints.
    /// Every contour keeps its own original fill before contributing one unit of depth.
    fn depth_primitives() -> Vec<RawAreaPrimitive> {
        let visible = vec![[0., 0.], [0.8, 0.], [0.8, 0.8], [0., 0.8]];
        [
            vec![[10.05, 10.1], [10.95, 10.3], [10.2, 10.97]],
            vec![[10., 10.], [10.9, 10.], [10.9, 10.9], [10., 10.9]],
            visible.clone(),
            visible.clone(),
            visible,
        ]
        .into_iter()
        .map(|contour| RawAreaPrimitive {
            shape: vec![contour],
            fill_rule: FillRule::NonZero,
            omitted_area_bound: 0.,
            incurred_area_error_bound: 0.,
        })
        .collect()
    }

    /// Builds one shallow crossing pair plus a spatially separate exact rectangular pile.
    fn shallow_crossings_with_pile(depth: usize) -> Vec<RawAreaPrimitive> {
        let mut primitives = depth_primitives();
        primitives.truncate(2);
        for _ in 0..depth {
            primitives.push(RawAreaPrimitive {
                shape: vec![vec![[0., 0.], [0.8, 0.], [0.8, 0.8], [0., 0.8]]],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.,
                incurred_area_error_bound: 0.,
            });
        }
        primitives
    }

    /// Keeps unrelated high depth from repeating shallow split uncertainty across every threshold.
    /// The former solver sequence fails the same unchanged cumulative allowance; the shared proof
    /// certifies all 64 levels once and still rejects independently accumulated non-split debt.
    /// # Panics
    /// Panics if a shared proof loses geometry, per-primitive debt or the whole-layer error limit.
    #[test]
    fn shared_depth_certificate_does_not_multiply_unrelated_shallow_crossings() {
        let visible = [0., 0., 20., 20.];
        let limits = RasterizationLimits::new(100_000).unwrap();
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut low_budget = AreaOmissionBudget::default();
        let (low, _) = prepare_raw(
            shallow_crossings_with_pile(3),
            5,
            Some(visible),
            visible,
            &mut work,
            &mut low_budget,
        )
        .unwrap();
        let debt = low_budget.total_bound();
        assert!(debt > 0. && debt < MAX_OMITTED_PIXEL_AREA);
        let prior = MAX_OMITTED_PIXEL_AREA - 2. * debt;
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut budget = AreaOmissionBudget::default();
        budget.record(prior).unwrap();
        let (high, _) = prepare_raw(
            shallow_crossings_with_pile(64),
            66,
            Some(visible),
            visible,
            &mut work,
            &mut budget,
        )
        .unwrap();
        assert_eq!(high.len(), 64);
        assert_eq!(&high[..3], &low[..]);
        for level in &high[3..] {
            assert_eq!(level, &high[2]);
        }
        assert_eq!(budget.total_bound(), prior + debt);
        let new_work = work.remaining_boolean_operations;
        let raw = shallow_crossings_with_pile(64);
        let rect = area_adapter(&raw, Some(visible), &work).unwrap();
        let positive: AreaShapes = raw.into_iter().map(|primitive| primitive.shape).collect();
        let mut old_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut old_budget = AreaOmissionBudget::default();
        old_budget.record(prior).unwrap();
        let error = prepare_refined_depths(
            &positive,
            66,
            rect,
            Some(visible),
            visible,
            &mut old_work,
            &mut old_budget,
        )
        .unwrap_err();
        assert_eq!(error.path(), "raster.area.precision");
        assert!(old_budget.total_bound() > MAX_OMITTED_PIXEL_AREA);
        // Completing 64 thresholds costs less work than the old sequence's early rejected prefix.
        assert!(new_work > old_work.remaining_boolean_operations);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut budget = AreaOmissionBudget::default();
        budget.record(MAX_OMITTED_PIXEL_AREA).unwrap();
        assert_eq!(
            prepare_raw(
                shallow_crossings_with_pile(64),
                66,
                Some(visible),
                visible,
                &mut work,
                &mut budget
            )
            .unwrap_err()
            .path(),
            "raster.area.precision"
        );
    }

    /// Localizes one weighted arrangement certificate against the actual canvas.
    /// A partial view excludes only strictly distant split support; retained replay charges the
    /// complete count-field certificate even when some thresholds have no visible geometry.
    /// # Panics
    /// Panics if any depth loses its shared budget, geometry, work, or conservative full-view fallback.
    #[test]
    fn depth_spatial_scope_preserves_canvas_and_cumulative_authority() {
        let visible = [0., 0., 1., 1.];
        let canvas = [0., 0., 20., 20.];
        let limits = RasterizationLimits::new(100_000).unwrap();
        let mut reference_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut reference = AreaOmissionBudget::default();
        // No known larger canvas retains the original conservative scalar certificate.
        let (expected, units) = prepare_raw(
            depth_primitives(),
            5,
            None,
            visible,
            &mut reference_work,
            &mut reference,
        )
        .unwrap();
        let debt = reference.total_bound();
        assert_eq!(units, 5);
        assert_eq!(expected.len(), 3);
        assert!(debt > 0. && debt < MAX_OMITTED_PIXEL_AREA);
        let prior = MAX_OMITTED_PIXEL_AREA - debt * 0.5;
        let mut local_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let mut local = AreaOmissionBudget::default();
        local.record(prior).unwrap();
        let (actual, _) = prepare_raw(
            depth_primitives(),
            5,
            Some(canvas),
            visible,
            &mut local_work,
            &mut local,
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(local.total_bound(), prior);
        assert_eq!(
            local_work.remaining_boolean_operations,
            reference_work.remaining_boolean_operations
        );
        assert_eq!(local_work.remaining_edges, reference_work.remaining_edges);
        let mut retained = AreaOmissionBudget {
            3: Some(AreaDebtLedger::default()),
            ..Default::default()
        };
        retained.record(prior).unwrap();
        let mut retained_work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        let (retained_shapes, _) = prepare_raw(
            depth_primitives(),
            5,
            Some(canvas),
            visible,
            &mut retained_work,
            &mut retained,
        )
        .unwrap();
        assert_eq!(retained_shapes, expected);
        let ledger = retained.3.unwrap();
        let split_events = ledger
            .events
            .iter()
            .filter(|event| matches!(event, AreaDebt::SpatialSplit { .. }))
            .count();
        assert_eq!(
            split_events, 1,
            "one arrangement retains all threshold debt"
        );
        assert_eq!(
            ledger
                .certify(visible, &retained_work)
                .unwrap_or_else(|_| panic!("partial view")),
            prior
        );
        assert_eq!(
            ledger
                .certify(canvas, &retained_work)
                .err()
                .unwrap()
                .error
                .path(),
            "raster.area.precision"
        );
    }
}
