//! One checked arrangement and one winding certificate for all clipped positive depth thresholds.
use super::*;
use crate::segm::boolean::ShapeCountBoolean;

impl Overlay<i64> {
    /// Splits normalized positive footprints and their clip once, then extracts every occupied depth.
    /// For each directed mutation of multiplicities (s,c), its swept triangle is charged |s|+M|c|.
    /// Thus the certificate bounds the SUM of symmetric differences of thresholds 1..=M, since
    /// threshold indicators are an L1-isometric embedding of integer counts clamped to 0..=M,
    /// and changing the clip indicator affects at most M thresholds. M must bound original depth.
    /// Ordinary Boolean callers retain their original unweighted certificates and algorithms.
    /// # Errors
    /// Rejects invalid count bounds, filtered output, checked work/cancellation/convergence,
    /// integer certificate overflow or unavailable explicit depth storage before publication.
    pub fn into_overlay_checked_depths(
        mut self,
        maximum_depth: usize,
        control: &mut CheckedOverlayControl<'_>,
    ) -> Result<(Vec<IntShapes<i64>>, u128), CheckedOverlayError> {
        let maximum = i32::try_from(maximum_depth)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(CheckedOverlayError::CertificateOverflow)?;
        if self.options.min_output_area != 0 {
            return Err(CheckedOverlayError::UncertifiedCleanup);
        }
        let previous = control.depth_limit.replace(maximum as u32);
        let result = self.checked_depths(maximum, control);
        control.depth_limit = previous;
        result
    }

    /// Retains immutable input through bounded splitting, then shares the accepted winding graph.
    /// Every threshold scan and extracted point consumes the same request work allowance.
    /// # Errors
    /// Returns the public depth operation's unchanged checked or allocation failure.
    fn checked_depths(
        &mut self,
        maximum: i32,
        control: &mut CheckedOverlayControl<'_>,
    ) -> Result<(Vec<IntShapes<i64>>, u128), CheckedOverlayError> {
        for exponent in [0, 2, 4] {
            control.begin_attempt();
            if !control.charge_work(self.segments.len()) {
                return Err(control.error.unwrap());
            }
            let mut segments = Vec::new();
            segments
                .try_reserve_exact(self.segments.len())
                .map_err(|_| CheckedOverlayError::Allocation)?;
            segments.extend_from_slice(&self.segments);
            let solver = crate::core::solver::Solver {
                precision: Precision {
                    start: exponent,
                    progression: 0,
                },
                multithreading: None,
                ..self.solver
            };
            let mut split_solver = crate::split::solver::SplitSolver::new();
            split_solver.split_segments_with_control(&mut segments, &solver, &mut (), control);
            if let Some(error) = control.error {
                if error == CheckedOverlayError::NonConvergent {
                    continue;
                }
                return Err(error);
            }
            if !control.sort(segments.len()) {
                return Err(control.error.unwrap());
            }
            drop(split_solver);
            self.segments = Vec::new();
            let mut counts = Vec::new();
            counts
                .try_reserve_exact(segments.len())
                .map_err(|_| CheckedOverlayError::Allocation)?;
            counts.resize(segments.len(), [ShapeCountBoolean { subj: 0, clip: 0 }; 2]);
            if !control.charge_work(segments.len()) {
                return Err(control.error.unwrap());
            }
            self.graph_builder
                .depth_counts(&solver, &segments, &mut counts);
            let mut occupied = 0;
            for sides in &counts {
                if !control.charge_work(1) {
                    return Err(control.error.unwrap());
                }
                for side in sides {
                    if side.clip > 0 {
                        occupied = occupied.max(side.subj);
                    }
                }
            }
            if occupied > maximum {
                return Err(CheckedOverlayError::CertificateOverflow);
            }
            let mut levels = Vec::new();
            levels
                .try_reserve_exact(occupied as usize)
                .map_err(|_| CheckedOverlayError::Allocation)?;
            let mut buffer = self.boolean_buffer.take().unwrap_or_default();
            for depth in 1..=occupied {
                if !control.charge_work(segments.len()) {
                    return Err(control.error.unwrap());
                }
                let graph = self.graph_builder.depth_graph(
                    depth,
                    &counts,
                    &segments,
                    self.options,
                    &solver,
                );
                let shapes = graph.extract_shapes(OverlayRule::Intersect, &mut buffer);
                let points = shapes
                    .iter()
                    .flatten()
                    .map(|contour| contour.len())
                    .try_fold(0usize, |sum, n| sum.checked_add(n))
                    .ok_or(CheckedOverlayError::WorkLimit)?;
                if !control.charge_work(points) || (control.cancelled)() {
                    return Err(control.error.unwrap_or(CheckedOverlayError::Cancelled));
                }
                levels.push(shapes);
            }
            self.boolean_buffer = Some(buffer);
            if !control.charge_work(0) || (control.cancelled)() {
                return Err(control.error.unwrap_or(CheckedOverlayError::Cancelled));
            }
            return Ok((levels, control.doubled_area));
        }
        Err(CheckedOverlayError::NonConvergent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::overlay::ShapeType;
    use alloc::vec;

    /// Builds repeated crossing triangles clipped by an axis-aligned rectangle.
    /// Repeats merge into multiplicity-bearing edges before their nonintegral intersections split.
    fn crossing(repeats: usize) -> Overlay<i64> {
        let a = vec![
            IntPoint::new(0, 0),
            IntPoint::new(100, 31),
            IntPoint::new(0, 100),
        ];
        let b = vec![
            IntPoint::new(0, 31),
            IntPoint::new(100, 0),
            IntPoint::new(100, 100),
        ];
        let clip = vec![
            IntPoint::new(10, 10),
            IntPoint::new(90, 10),
            IntPoint::new(90, 90),
            IntPoint::new(10, 90),
        ];
        let mut overlay = Overlay::new(0);
        for _ in 0..repeats {
            overlay.add_contour(&a, ShapeType::Subject);
            overlay.add_contour(&b, ShapeType::Subject);
        }
        overlay.add_contour(&clip, ShapeType::Clip);
        overlay
    }

    /// Preserves exact repeated thresholds while charging merged multiplicities once spatially.
    /// # Panics
    /// Panics if duplicate winding, clipped thresholds or weighted support lose their count authority.
    #[test]
    fn shared_depth_arrangement_weights_merged_winding_and_spatial_support() {
        let mut single_control = CheckedOverlayControl::new(1_000_000, &|| false);
        let (single, area) = crossing(1)
            .into_overlay_checked_depths(2, &mut single_control)
            .unwrap();
        assert_eq!(single.len(), 2);
        assert!(area > 0);
        let mut repeated_control = CheckedOverlayControl::new(1_000_000, &|| false)
            .with_spatial_certificate([0, 0, 100, 100]);
        let (repeated, repeated_area) = crossing(3)
            .into_overlay_checked_depths(6, &mut repeated_control)
            .unwrap();
        assert_eq!(repeated_area, area * 3);
        assert_eq!(repeated.len(), 6);
        for (depth, shapes) in repeated.iter().enumerate() {
            assert_eq!(shapes, &single[depth / 3]);
        }
        let spatial = repeated_control.take_spatial_certificate().unwrap();
        assert_eq!(
            spatial.iter().map(|r| r.doubled_area).sum::<u128>(),
            repeated_area
        );
        assert_eq!(repeated_control.depth_limit, None);
    }

    /// Keeps exact hole and disconnected-footprint winding through all positive thresholds.
    /// # Panics
    /// Panics if holes fill, distant depth changes local geometry, or grid-exact edges acquire debt.
    #[test]
    fn shared_depth_arrangement_preserves_holes_and_unrelated_high_depth() {
        let outer = vec![
            IntPoint::new(0, 0),
            IntPoint::new(40, 0),
            IntPoint::new(40, 40),
            IntPoint::new(0, 40),
        ];
        let hole = vec![
            IntPoint::new(10, 10),
            IntPoint::new(10, 30),
            IntPoint::new(30, 30),
            IntPoint::new(30, 10),
        ];
        let pile = vec![
            IntPoint::new(50, 0),
            IntPoint::new(60, 0),
            IntPoint::new(60, 10),
            IntPoint::new(50, 10),
        ];
        let clip = vec![
            IntPoint::new(-5, -5),
            IntPoint::new(65, -5),
            IntPoint::new(65, 45),
            IntPoint::new(-5, 45),
        ];
        let mut overlay = Overlay::new(0);
        overlay.add_contour(&outer, ShapeType::Subject);
        overlay.add_contour(&hole, ShapeType::Subject);
        for _ in 0..32 {
            overlay.add_contour(&pile, ShapeType::Subject);
        }
        overlay.add_contour(&clip, ShapeType::Clip);
        let mut control = CheckedOverlayControl::new(1_000_000, &|| false);
        let (levels, area) = overlay
            .into_overlay_checked_depths(33, &mut control)
            .unwrap();
        assert_eq!(area, 0);
        assert_eq!(levels.len(), 32);
        assert_eq!(levels[0].len(), 2);
        assert!(levels[0].iter().any(|shape| shape.len() == 2));
        for depth in 1..32 {
            assert_eq!(levels[depth], levels[1]);
            assert_eq!(levels[depth].len(), 1);
        }
    }

    /// Rejects canceled, exhausted, underbounded and overflowing count-field attempts atomically.
    /// # Panics
    /// Panics if checked failures publish levels or leak the opt-in multiplicity policy.
    #[test]
    fn shared_depth_arrangement_keeps_failure_and_exact_weight_authority() {
        for (limit, cancelled, expected) in [
            (0, false, CheckedOverlayError::WorkLimit),
            (1_000_000, true, CheckedOverlayError::Cancelled),
        ] {
            let cancel = || cancelled;
            let mut control = CheckedOverlayControl::new(limit, &cancel);
            assert_eq!(
                crossing(1)
                    .into_overlay_checked_depths(2, &mut control)
                    .err(),
                Some(expected)
            );
            assert_eq!(control.depth_limit, None);
        }
        let mut control = CheckedOverlayControl::new(1_000_000, &|| false);
        assert_eq!(
            crossing(3)
                .into_overlay_checked_depths(1, &mut control)
                .err(),
            Some(CheckedOverlayError::CertificateOverflow)
        );
        let mut control = CheckedOverlayControl::new(1_000_000, &|| false);
        control.depth_limit = Some(5);
        assert!(control.certify_count(
            IntPoint::new(0, 0),
            IntPoint::new(0, 2),
            IntPoint::new(10, 0),
            ShapeCountBoolean { subj: -3, clip: -2 }
        ));
        assert_eq!(control.doubled_area, 20 * (3 + 5 * 2));
        control.doubled_area = u128::MAX;
        assert!(!control.certify_count(
            IntPoint::new(0, 0),
            IntPoint::new(0, 2),
            IntPoint::new(10, 0),
            ShapeCountBoolean {
                subj: i32::MIN,
                clip: 0
            }
        ));
        assert_eq!(
            control.error,
            Some(CheckedOverlayError::CertificateOverflow)
        );
    }
    /// Polls between float depth readbacks and refuses cancellation before publishing any level.
    /// # Panics
    /// Panics if a late cancellation is hidden by the shared readback loop or refunds solver work.
    #[test]
    fn shared_depth_arrangement_polls_between_float_readbacks() {
        use crate::core::solver::Solver;
        use crate::float::overlay::{FloatOverlay, OverlayOptions};
        use core::cell::Cell;
        use i_float::{adapter::FloatPointAdapter, float::rect::FloatRect};
        let make = || {
            let adapter = FloatPointAdapter::<[f64; 2], i64>::try_with_scale_conservative(
                FloatRect::new(0., 10., 0., 10.).unwrap(),
                1e12,
            )
            .unwrap();
            let mut options = OverlayOptions::<f64, i64>::default();
            options.clean_result = false;
            let contour = vec![[1., 1.], [9., 1.], [9., 9.], [1., 9.]];
            let mut overlay = FloatOverlay::new_custom(adapter, options, Solver::AUTO, 20);
            for _ in 0..4 {
                overlay = overlay.unsafe_add_source(&contour, ShapeType::Subject);
            }
            overlay.unsafe_add_source(&contour, ShapeType::Clip)
        };
        let calls = Cell::new(0);
        let cancelled = || {
            calls.set(calls.get() + 1);
            false
        };
        let mut control = CheckedOverlayControl::new(1_000_000, &cancelled);
        let (levels, _) = make().into_overlay_checked_depths(4, &mut control).unwrap();
        assert_eq!(levels.len(), 4);
        let total = calls.get();
        let operations = control.operations();
        assert!(total >= 5);
        for cancel_at in total - 4..=total {
            let calls = Cell::new(0);
            let cancelled = || {
                calls.set(calls.get() + 1);
                calls.get() >= cancel_at
            };
            let mut control = CheckedOverlayControl::new(1_000_000, &cancelled);
            assert_eq!(
                make().into_overlay_checked_depths(4, &mut control).err(),
                Some(CheckedOverlayError::Cancelled)
            );
            assert_eq!(control.operations(), operations);
        }
    }
}
