//! Large final opaque unions share one integer adapter and one request ledger across pixel cells.
//! Each primitive is normalized once before insertion. Cells contain every potentially intersecting
//! input and are intersected with disjoint pixel rectangles; no geometry, density or proof is reset.
use super::*;

/// Retains one last-owner Boolean builder per occupied output rectangle.
struct CellUnion {
    bounds: [f64; 4],
    overlay: Option<FloatOverlay<AreaPoint, i64>>,
}

/// Bounds only the final global graph size; original normalization and target authority stay shared.
pub(super) struct PartitionedUnion {
    rect: FloatRect<f64>,
    scope: [f64; 4],
    origin: [f64; 2],
    step: f64,
    nx: usize,
    ny: usize,
    cells: Vec<CellUnion>,
}

impl PartitionedUnion {
    /// Prepares at most 32×32 lazily occupied cells on output-pixel boundaries.
    /// The caller passes the complete-target adapter, never an independently recentered cell grid.
    /// # Errors
    /// Returns allocation/cancellation diagnostics without creating an output or spending a new budget.
    pub(super) fn new(
        rect: FloatRect<f64>,
        scope: [f64; 4],
        requested_step: f64,
        work: &RasterWork<'_>,
    ) -> Result<Self, RenderError> {
        work.check()?;
        let span = (scope[2] - scope[0]).max(scope[3] - scope[1]);
        let step = requested_step.max((span / 31.0).ceil()).max(1.0);
        let origin = [
            (scope[0] / step).floor() * step,
            (scope[1] / step).floor() * step,
        ];
        let nx = ((scope[2] - origin[0]) / step).ceil() as usize;
        let ny = ((scope[3] - origin[1]) / step).ceil() as usize;
        let mut cells = Vec::new();
        cells.try_reserve_exact(nx * ny).map_err(|_| {
            area_error(
                "raster.allocation",
                "partitioned union table allocation failed",
            )
        })?;
        for y in 0..ny {
            for x in 0..nx {
                cells.push(CellUnion {
                    bounds: [
                        (origin[0] + x as f64 * step).max(scope[0]),
                        (origin[1] + y as f64 * step).max(scope[1]),
                        (origin[0] + (x + 1) as f64 * step).min(scope[2]),
                        (origin[1] + (y + 1) as f64 * step).min(scope[3]),
                    ],
                    overlay: None,
                });
            }
        }
        Ok(Self {
            rect,
            scope,
            origin,
            step,
            nx,
            ny,
            cells,
        })
    }

    /// Inserts an already normalized positive shape into every intersecting cell in stable order.
    /// Bounds only cull provably disjoint inputs; the original contours and common quantization remain.
    /// # Errors
    /// Returns builder/allocation or cancellation diagnostics before any final geometry is published.
    pub(super) fn add(
        &mut self,
        shapes: &AreaShapes,
        work: &RasterWork<'_>,
    ) -> Result<(), RenderError> {
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for (i, p) in shapes.iter().flatten().flatten().enumerate() {
            if i.is_multiple_of(1024) {
                work.check()?;
            }
            bounds[0] = bounds[0].min(p[0]);
            bounds[1] = bounds[1].min(p[1]);
            bounds[2] = bounds[2].max(p[0]);
            bounds[3] = bounds[3].max(p[1]);
        }
        if bounds[0] > self.scope[2]
            || bounds[1] > self.scope[3]
            || bounds[2] < self.scope[0]
            || bounds[3] < self.scope[1]
        {
            return Ok(());
        }
        let range = |lo: f64, hi: f64, axis: usize, count: usize| {
            let first = ((lo - self.origin[axis]) / self.step)
                .floor()
                .max(0.0)
                .min(count as f64) as usize;
            let end = (((hi - self.origin[axis]) / self.step).floor() + 1.0)
                .max(0.0)
                .min(count as f64) as usize;
            first..end
        };
        for y in range(bounds[1], bounds[3], 1, self.ny) {
            for x in range(bounds[0], bounds[2], 0, self.nx) {
                work.check()?;
                let cell = &mut self.cells[y * self.nx + x];
                let overlay = match cell.overlay.take() {
                    Some(overlay) => overlay,
                    None => clipped_area_overlay(self.rect)?,
                };
                cell.overlay = Some(overlay.unsafe_add_source(shapes, ShapeType::Subject));
            }
        }
        Ok(())
    }

    /// Completes independent final intersections under one cumulative work/error/refinement policy.
    /// Disjoint cell interiors contribute ordinary closed positive shapes; shared boundaries have zero
    /// area and are integrated by the unchanged full-target winding accumulator. A failed cell aborts all.
    /// # Errors
    /// Returns checked Boolean, precision, allocation or cancellation diagnostics without partial paint.
    pub(super) fn finish(
        self,
        work: &mut RasterWork<'_>,
        omissions: &mut AreaOmissionBudget,
        visible: Option<[f64; 4]>,
    ) -> Result<AreaShapes, RenderError> {
        let mut result = Vec::new();
        for cell in self.cells {
            work.check()?;
            let Some(overlay) = cell.overlay else {
                continue;
            };
            let [left, top, right, bottom] = cell.bounds;
            let rectangle = vec![vec![vec![
                [left, top],
                [right, top],
                [right, bottom],
                [left, bottom],
            ]]];
            let overlay = overlay.unsafe_add_source(&rectangle, ShapeType::Clip);
            let shapes = area_checked_overlay(
                overlay,
                OverlayRule::Intersect,
                FillRule::NonZero,
                work,
                omissions,
                AreaOverlayPurpose::Final,
                visible.map(|visible| (self.rect, visible, cell.bounds)),
            )?;
            result.try_reserve(shapes.len()).map_err(|_| {
                area_error(
                    "raster.allocation",
                    "partitioned union readback allocation failed",
                )
            })?;
            result.extend(shapes);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds holes, nonconvex crossings, coincident cell edges and canvas-crossing filled subjects.
    fn primitives() -> Vec<RawAreaPrimitive> {
        let rectangle = |l, t, r, b| vec![[l, t], [r, t], [r, b], [l, b]];
        vec![
            RawAreaPrimitive {
                shape: vec![
                    rectangle(-1.0, -1.0, 13.0, 13.0),
                    rectangle(2.0, 2.0, 6.0, 6.0),
                ],
                fill_rule: FillRule::EvenOdd,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 1e-12,
            },
            RawAreaPrimitive {
                shape: vec![vec![[1.0, 1.0], [14.0, 14.0], [1.0, 14.0], [14.0, 1.0]]],
                fill_rule: FillRule::EvenOdd,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
            RawAreaPrimitive {
                shape: vec![rectangle(4.0, 4.0, 8.0, 16.0)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
            RawAreaPrimitive {
                shape: vec![rectangle(7.5, 3.3, 17.0, 8.2)],
                fill_rule: FillRule::NonZero,
                omitted_area_bound: 0.0,
                incurred_area_error_bound: 0.0,
            },
        ]
    }

    /// Compares actual full-target pixel bytes under the shared adapter, including optional refinement.
    /// This oracle compares filled meaning instead of requiring one topology/extraction order.
    /// # Panics
    /// Panics if pixel seams, holes, cell edges or cumulative precision authority differ.
    #[test]
    fn partitioned_union_matches_global_pixels_holes_edges_and_refinement() {
        for clip in [None, Some([0.3, 0.7, 14.2, 15.8])] {
            for refine in [false, true] {
                let mut facts = Vec::new();
                for step in [None, Some(4.0)] {
                    let mut work = RasterWork::new(
                        RasterizationLimits::default(),
                        RasterAntialiasing::On,
                        &|| false,
                    );
                    work.refine_final_overlay = refine;
                    let mut omissions = AreaOmissionBudget::default();
                    let shapes = normalize_owned_and_union_with_partition(
                        primitives(),
                        clip,
                        &mut work,
                        &mut omissions,
                        Some([0.0, 0.0, 16.0, 16.0]),
                        step,
                    )
                    .unwrap();
                    assert!(
                        omissions.total_bound() >= 1e-12
                            && omissions.total_bound() <= MAX_OMITTED_PIXEL_AREA
                    );
                    let mut pixels = allocate_linear_pixels(
                        16,
                        16,
                        background_pixel(RasterBackground::Transparent),
                    )
                    .unwrap();
                    for_each_area_pixel(&shapes, 16, 16, &mut work, |i, area| {
                        pixels.paint_shape(
                            i,
                            area,
                            &ColorValue {
                                red: 0.2,
                                green: 0.4,
                                blue: 0.8,
                                alpha: 1.0,
                            },
                            1.0,
                        )
                    })
                    .unwrap();
                    facts.push(
                        pixels_from_linear(16, 16, pixels, &|| false)
                            .unwrap()
                            .pixels()
                            .to_vec(),
                    );
                }
                assert_eq!(facts[0], facts[1], "{clip:?}, refine={refine}");
            }
        }
    }

    /// Keeps request-wide work and error limits authoritative across cells and stops before publication.
    /// # Panics
    /// Panics if partitioning resets work/debt or escapes cancellation.
    #[test]
    fn partitioned_union_keeps_cumulative_limits_and_cancellation() {
        for step in [None, Some(4.0)] {
            let mut work = RasterWork::new(
                RasterizationLimits::default().with_max_boolean_operations(0),
                RasterAntialiasing::On,
                &|| false,
            );
            let mut omitted = AreaOmissionBudget::default();
            assert!(
                normalize_owned_and_union_with_partition(
                    primitives(),
                    None,
                    &mut work,
                    &mut omitted,
                    Some([0.0, 0.0, 16.0, 16.0]),
                    step
                )
                .is_err()
            );
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            let mut omitted = AreaOmissionBudget::default();
            let mut raw = primitives();
            raw[0].incurred_area_error_bound = 2e-6;
            assert!(
                normalize_owned_and_union_with_partition(
                    raw,
                    None,
                    &mut work,
                    &mut omitted,
                    Some([0.0, 0.0, 16.0, 16.0]),
                    step
                )
                .is_err()
            );
            let mut work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| true,
            );
            let mut omitted = AreaOmissionBudget::default();
            assert_eq!(
                normalize_owned_and_union_with_partition(
                    primitives(),
                    None,
                    &mut work,
                    &mut omitted,
                    Some([0.0, 0.0, 16.0, 16.0]),
                    step
                )
                .unwrap_err()
                .path(),
                "evaluation.cancelled"
            );
        }
    }
}
