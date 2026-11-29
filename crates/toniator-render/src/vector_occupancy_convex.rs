//! Exact convex normalization on the existing vector-occupancy integer frame.
//! The original ordered contour must prove strict convexity and exactly one turn. No hull,
//! flattened geometry, fill rule, measurement count or calibration result is approximated.

use super::{RenderError, check_cancel};
use i_overlay::{i_float::int::point::IntPoint, i_shape::int::shape::IntShape};

/// Normalizes one strictly convex simple integer boundary to the solver's positive orientation.
/// Strict same-sign turns and exactly one full edge-direction revolution prove a simple convex
/// traversal; self-winding stars and repeated laps refuse. Holes, collinearity, grid collapse,
/// nonconvexity and checked arithmetic overflow retain the ordinary Boolean solver unchanged.
/// Consecutive duplicate grid vertices are ignored read-only, then removed only after a successful
/// proof, just as in the solver. Refusals leave the original input available to the solver.
/// Both admitted canonical fill rules agree on this boundary. All input vertex accounting and
/// coordinate admission occur before this proof; its work is linear in that bounded input.
/// # Errors
/// Returns cancellation while proving the original order, without publishing partial coverage.
pub(super) fn normalize(
    shape: &mut IntShape<i64>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<bool, RenderError> {
    if shape.len() != 1 || shape[0].len() < 3 {
        return Ok(false);
    }
    let contour = &mut shape[0];
    let mut count = contour.len();
    // Kurbo may close with float-distinct points that quantize identically. The ordinary
    // solver discards that redundant closing vertex; budget accounting already includes it.
    while count > 1 && contour[count - 1] == contour[0] {
        if count.is_multiple_of(64) {
            check_cancel(cancelled)?;
        }
        count -= 1;
    }
    if count < 3 {
        return Ok(false);
    }
    let first = contour[0];
    let mut second = None;
    let mut a = first;
    let mut b = first;
    let mut distinct = 1usize;
    let mut positive = None;
    let mut revolutions = 0usize;
    for (index, &c) in contour[..count].iter().enumerate().skip(1) {
        if index.is_multiple_of(64) {
            check_cancel(cancelled)?;
        }
        if c == b {
            continue;
        }
        if second.is_none() {
            second = Some(c);
            b = c;
            distinct += 1;
            continue;
        }
        if !turn(a, b, c, &mut positive, &mut revolutions) {
            return Ok(false);
        }
        a = b;
        b = c;
        distinct += 1;
    }
    if distinct < 3 {
        return Ok(false);
    }
    let Some(second) = second else {
        return Ok(false);
    };
    for c in [first, second] {
        if !turn(a, b, c, &mut positive, &mut revolutions) {
            return Ok(false);
        }
        a = b;
        b = c;
    }
    check_cancel(cancelled)?;
    if revolutions != 1 {
        return Ok(false);
    }
    contour.truncate(count);
    contour.dedup();
    if positive == Some(false) {
        contour.reverse();
    }
    Ok(true)
}

/// Admits one strict integer turn and counts full edge-direction revolutions without rounding.
/// Signed i64 edge products fit i128 exactly; difference or cross overflow refuses the proof.
fn turn(
    a: IntPoint<i64>,
    b: IntPoint<i64>,
    c: IntPoint<i64>,
    positive: &mut Option<bool>,
    revolutions: &mut usize,
) -> bool {
    let (Some(first), Some(second)) = (edge(a, b), edge(b, c)) else {
        return false;
    };
    let Some(cross) = (i128::from(first.0) * i128::from(second.1))
        .checked_sub(i128::from(first.1) * i128::from(second.0))
    else {
        return false;
    };
    if cross == 0 || positive.is_some_and(|sign| sign != (cross > 0)) {
        return false;
    }
    let sign = cross > 0;
    *positive = Some(sign);
    let upper = |edge: (i64, i64)| edge.1 > 0 || (edge.1 == 0 && edge.0 > 0);
    *revolutions += usize::from(if sign {
        !upper(first) && upper(second)
    } else {
        upper(first) && !upper(second)
    });
    *revolutions <= 1
}

/// Forms exact signed edge differences or refuses coordinates outside the existing safe frame.
/// Quantized admitted coordinates fit this representation; arbitrary full-range inputs fall back.
fn edge(a: IntPoint<i64>, b: IntPoint<i64>) -> Option<(i64, i64)> {
    Some((b.x.checked_sub(a.x)?, b.y.checked_sub(a.y)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_overlay::{
        core::{fill_rule::FillRule, overlay::Overlay, overlay_rule::OverlayRule},
        i_float::int::point::IntPoint,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Makes a finite quantized disk in either original traversal direction.
    fn disk(count: usize, reverse: bool) -> IntShape<i64> {
        let mut p = (0..count)
            .map(|i| {
                let angle = i as f64 * std::f64::consts::TAU / count as f64 + 0.17;
                IntPoint::new(
                    (1e9 * angle.cos()).round() as i64,
                    (1e9 * angle.sin()).round() as i64,
                )
            })
            .collect::<Vec<_>>();
        if reverse {
            p.reverse();
        }
        vec![p]
    }

    /// Compares accepted boundaries and positive orientation against independent original normalization.
    #[test]
    fn convex_boundary_matches_original_solver_without_roundtrip() {
        for n in [3, 4, 5, 8, 64, 512] {
            for reverse in [false, true] {
                for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                    let mut candidate = disk(n, reverse);
                    let expected =
                        Overlay::from_subj(&candidate).overlay(OverlayRule::Subject, rule);
                    assert!(normalize(&mut candidate, &|| false).unwrap());
                    assert_eq!(expected.len(), 1);
                    let mut a = candidate[0].clone();
                    let mut b = expected[0][0].clone();
                    a.sort_unstable_by_key(|p| (p.x, p.y));
                    b.sort_unstable_by_key(|p| (p.x, p.y));
                    assert_eq!(a, b);
                    let area = |p: &[IntPoint<i64>]| {
                        p.iter()
                            .zip(p.iter().cycle().skip(1))
                            .map(|(a, b)| {
                                i128::from(a.x) * i128::from(b.y)
                                    - i128::from(b.x) * i128::from(a.y)
                            })
                            .sum::<i128>()
                    };
                    assert_eq!(area(&candidate[0]), area(&expected[0][0]));
                }
            }
        }
    }

    /// Rejects stars, multiple laps, holes, nonconvexity and degenerate grids without mutating input.
    #[test]
    fn unproved_original_traversals_keep_fallback_authority() {
        let base = disk(5, false);
        let star = vec![[0, 2, 4, 1, 3].into_iter().map(|i| base[0][i]).collect()];
        let repeated = vec![base[0].iter().chain(base[0].iter()).copied().collect()];
        let cases = [
            star,
            repeated,
            vec![base[0].clone(), base[0].clone()],
            vec![vec![IntPoint::new(0, 0); 3]],
            vec![vec![
                IntPoint::new(0, 0),
                IntPoint::new(10, 0),
                IntPoint::new(3, 3),
                IntPoint::new(10, 10),
                IntPoint::new(0, 10),
            ]],
            vec![vec![
                IntPoint::new(0, 0),
                IntPoint::new(5, 0),
                IntPoint::new(10, 0),
                IntPoint::new(0, 10),
            ]],
        ];
        for mut shape in cases {
            let before = shape.clone();
            assert!(!normalize(&mut shape, &|| false).unwrap());
            assert_eq!(shape, before);
        }
        let mut extremes = vec![vec![
            IntPoint::new(i64::MIN, 0),
            IntPoint::new(i64::MAX, 0),
            IntPoint::new(0, i64::MAX),
        ]];
        assert!(!normalize(&mut extremes, &|| false).unwrap());
        let mut shape = disk(512, false);
        let calls = AtomicUsize::new(0);
        assert!(normalize(&mut shape, &|| calls.fetch_add(1, Ordering::SeqCst) > 1).is_err());
        assert!(calls.load(Ordering::SeqCst) <= 3);
    }
    /// Exhausts seven-point original traversals against an independent cyclic-boundary oracle.
    #[test]
    fn all_seven_point_orders_match_simple_convex_boundary() {
        /// Visits every ordering; a fixed strictly convex point set has only its two cyclic boundaries.
        fn visit(order: &mut [usize], depth: usize, base: &IntShape<i64>) {
            if depth < order.len() {
                for index in depth..order.len() {
                    order.swap(depth, index);
                    visit(order, depth + 1, base);
                    order.swap(depth, index);
                }
                return;
            }
            let forward = (0..order.len()).all(|i| {
                (order[(i + 1) % order.len()] + order.len() - order[i]) % order.len() == 1
            });
            let backward = (0..order.len()).all(|i| {
                (order[(i + 1) % order.len()] + order.len() - order[i]) % order.len()
                    == order.len() - 1
            });
            let mut shape = vec![order.iter().map(|&i| base[0][i]).collect()];
            assert_eq!(
                normalize(&mut shape, &|| false).unwrap(),
                forward || backward,
                "{order:?}"
            );
        }
        visit(&mut [0, 1, 2, 3, 4, 5, 6], 0, &disk(7, false));
    }
    /// Exercises actual Kurbo circle flattening at both calibration precisions against the solver.
    #[test]
    fn realized_reference_circles_use_exact_convex_normalization() {
        use super::super::{VectorOccupancyPrecision, circle_shape, quantize_contours};
        use i_overlay::i_float::{adapter::FloatPointAdapter, float::rect::FloatRect};
        for precision in [
            VectorOccupancyPrecision::Baseline,
            VectorOccupancyPrecision::Tight,
        ] {
            let (tolerance, scale) = precision.settings();
            let bound = (i64::MAX as f64 / 16.0) / scale;
            let adapter = FloatPointAdapter::<[f64; 2], i64>::try_with_scale_conservative(
                FloatRect::new(-bound, bound, -bound, bound).unwrap(),
                scale,
            )
            .unwrap();
            for center in [-0.3, 0.5, 1.3] {
                for radius in [0.001, 0.01, 0.02, 0.05, 0.2, 1.0] {
                    let (shape, rule) =
                        circle_shape(center, center, radius, 1.0, tolerance, 100_000, &|| false)
                            .unwrap()
                            .unwrap();
                    let mut integer = quantize_contours(&shape, &adapter, &|| false).unwrap();
                    let expected = Overlay::from_subj(&integer).overlay(OverlayRule::Subject, rule);
                    assert!(
                        normalize(&mut integer, &|| false).unwrap(),
                        "{precision:?} {center} {radius}"
                    );
                    let mut a = integer[0].clone();
                    let mut b = expected[0][0].clone();
                    a.sort_unstable_by_key(|p| (p.x, p.y));
                    b.sort_unstable_by_key(|p| (p.x, p.y));
                    assert_eq!(a, b);
                }
            }
        }
    }
}
