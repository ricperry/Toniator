//! Analytic first/second circle depths avoid flattening isolated disks and large sparse screens.
use super::*;

/// Bounds this optional graph optimization before the ordinary checked geometry fallback takes over.
const MAX_PAIRS: usize = 65_536;
const MAX_TRIANGLE_TESTS: usize = 262_144;

/// Builds an exact analytic C2 union and limits C3+ Boolean work to possible triple participants.
/// A point covered by three disks induces a graph triangle, so omitting all other disks from C3+
/// cannot change any higher-depth footprint. Uncertain arc arithmetic declines the optimization.
/// All proofs, optional failed attempts and final geometry retain the same request work allowance.
/// # Errors
/// Returns shared cancellation, allocation, work-limit, geometry or precision diagnostics.
pub(super) fn prepare(
    join: &mut SvgJoin<'_>,
    outputs: &[&super::super::RenderOutputLayer],
) -> Result<Option<Vec<DepthBand>>, RenderError> {
    let mut circles: Vec<(Point2, f64)> = Vec::new();
    for output in outputs {
        for part in output.geometry().parts() {
            let mut append = |center: Point2, radius: f64| -> Result<(), RenderError> {
                join.check()?;
                if radius == 0.0 || !join.circle_intersects_canvas(center, radius) {
                    return Ok(());
                }
                circles
                    .try_reserve(1)
                    .map_err(|_| err("svg.allocation", "circle graph allocation failed"))?;
                circles.push((center, radius));
                Ok(())
            };
            match part {
                GeometryOutputPart::CircularMarks(marks) => {
                    for mark in marks {
                        append(mark.center, mark.radius)?;
                    }
                }
                GeometryOutputPart::CanonicalMarks(marks) => {
                    for mark in marks {
                        if let CanonicalMark::Circle { center, radius, .. } = mark {
                            append(*center, *radius)?;
                        } else {
                            return Ok(None);
                        }
                    }
                }
                _ => return Ok(None),
            }
        }
    }
    if circles.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if circles.iter().all(|circle| *circle == circles[0]) {
        return Ok(Some(vec![DepthBand {
            geometry: DepthGeometry::Canonical,
            first: 0,
            end: circles.len(),
        }]));
    }
    let mut order = Vec::new();
    order
        .try_reserve_exact(circles.len())
        .map_err(|_| err("svg.allocation", "circle graph order allocation failed"))?;
    order.extend(0..circles.len());
    order.sort_unstable_by(|&a, &b| {
        (circles[a].0.x - circles[a].1).total_cmp(&(circles[b].0.x - circles[b].1))
    });
    let mut adjacency: Vec<Vec<usize>> = Vec::new();
    adjacency
        .try_reserve_exact(circles.len())
        .map_err(|_| err("svg.allocation", "circle graph neighbor allocation failed"))?;
    adjacency.resize_with(circles.len(), Vec::new);
    let mut active: Vec<usize> = Vec::new();
    let mut pairs = 0usize;
    let mut lenses = String::new();
    for index in order {
        join.check()?;
        let (center, radius) = circles[index];
        let left = (center.x - radius).next_down();
        active.retain(|&previous| (circles[previous].0.x + circles[previous].1).next_up() >= left);
        for &previous in &active {
            charge(join)?;
            if circles_are_disjoint(circles[index], circles[previous]) {
                continue;
            }
            if pairs == MAX_PAIRS {
                return Ok(None);
            }
            if !append_lens(join, &mut lenses, circles[index], circles[previous])? {
                return Ok(None);
            }
            pairs += 1;
            adjacency[index]
                .try_reserve(1)
                .map_err(|_| err("svg.allocation", "circle graph edge allocation failed"))?;
            adjacency[previous]
                .try_reserve(1)
                .map_err(|_| err("svg.allocation", "circle graph edge allocation failed"))?;
            adjacency[index].push(previous);
            adjacency[previous].push(index);
        }
        active
            .try_reserve(1)
            .map_err(|_| err("svg.allocation", "circle graph sweep allocation failed"))?;
        active.push(index);
    }
    if pairs == 0 {
        return Ok(None);
    }
    for neighbors in &mut adjacency {
        join.check()?;
        neighbors.sort_unstable();
    }
    let mut triple = Vec::new();
    triple
        .try_reserve_exact(circles.len())
        .map_err(|_| err("svg.allocation", "circle triangle allocation failed"))?;
    triple.resize(circles.len(), false);
    let mut triangle_tests = 0usize;
    for (i, neighbors) in adjacency.iter().enumerate() {
        join.check()?;
        for &j in neighbors.iter().filter(|&&j| j > i) {
            for &k in adjacency[j].iter().filter(|&&k| k > j) {
                charge(join)?;
                triangle_tests += 1;
                if triangle_tests > MAX_TRIANGLE_TESTS {
                    return Ok(None);
                }
                if neighbors.binary_search(&k).is_ok() {
                    triple[i] = true;
                    triple[j] = true;
                    triple[k] = true;
                }
            }
        }
    }
    let mut selected = Vec::new();
    for (index, needed) in triple.into_iter().enumerate() {
        if needed {
            selected.try_reserve(1).map_err(|_| {
                err(
                    "svg.allocation",
                    "higher circle selection allocation failed",
                )
            })?;
            selected.push(circles[index]);
        }
    }
    let mut bands = Vec::new();
    bands
        .try_reserve(2)
        .map_err(|_| err("svg.allocation", "circle depth band allocation failed"))?;
    bands.push(DepthBand {
        geometry: DepthGeometry::Canonical,
        first: 0,
        end: 1,
    });
    bands.push(DepthBand {
        geometry: DepthGeometry::Data(lenses),
        first: 1,
        end: 2,
    });
    if !selected.is_empty() {
        let canvas = CanvasSpec {
            width: join.width,
            height: join.height,
        };
        let previous_edges = join.coverage_work.remaining_edges;
        let higher = super::super::area_raster::svg_circle_levels(
            &selected,
            &canvas,
            &mut join.coverage_work,
            &mut join.coverage_omissions,
        )
        .map_err(coverage_error)?;
        join.edges(previous_edges - join.coverage_work.remaining_edges)?;
        for (index, shapes) in higher.into_iter().enumerate() {
            bands.try_reserve(1).map_err(|_| {
                err(
                    "svg.allocation",
                    "higher circle depth band allocation failed",
                )
            })?;
            bands.push(DepthBand {
                geometry: DepthGeometry::Polygons(shapes),
                first: index + 2,
                end: index + 3,
            });
        }
    }
    Ok(Some(bands))
}

/// Charges one optional geometric graph test to the unchanged request-wide Boolean work budget.
/// # Errors
/// Returns cancellation or finite Boolean work exhaustion without refunding previous proof work.
fn charge(join: &mut SvgJoin<'_>) -> Result<(), RenderError> {
    join.check()?;
    join.coverage_work.remaining_boolean_operations = join
        .coverage_work
        .remaining_boolean_operations
        .checked_sub(1)
        .ok_or_else(|| {
            err(
                "svg.limits.boolean_operations",
                "SVG circle graph work limit exceeded",
            )
        })?;
    Ok(())
}

/// Emits one consistently positive two-arc lens, or the complete smaller disk on clear containment.
/// Shared intersection endpoints are computed once and serialized with roundtrip precision.
/// Coincident centers are exact; near tangency, unstable subtraction, collapsed endpoints or
/// nonfinite arithmetic decline the shortcut so the checked Boolean fallback keeps authority.
/// # Errors
/// Returns shared cancellation, allocation, edge-limit or formatting diagnostics.
fn append_lens(
    join: &mut SvgJoin<'_>,
    data: &mut String,
    a: (Point2, f64),
    b: (Point2, f64),
) -> Result<bool, RenderError> {
    let (p, r) = a;
    let (q, s) = b;
    if p == q {
        join.circle(data, p, r.min(s))?;
        return Ok(true);
    }
    let dx = q.x - p.x;
    let dy = q.y - p.y;
    let distance = dx.hypot(dy);
    let scale = r.max(s).max(distance);
    let error_scale = scale
        .max(p.x.abs())
        .max(p.y.abs())
        .max(q.x.abs())
        .max(q.y.abs());
    let tolerance = error_scale * f64::EPSILON * 128.0;
    if !distance.is_finite() || !scale.is_finite() || distance <= tolerance {
        return Ok(false);
    }
    let difference = (r - s).abs();
    if distance < difference - tolerance {
        let (center, radius) = if r < s { a } else { b };
        join.circle(data, center, radius)?;
        return Ok(true);
    }
    if distance <= difference + tolerance || distance >= r + s - tolerance {
        return Ok(false);
    }
    let d = distance / scale;
    let rr = r / scale;
    let ss = s / scale;
    let along = 0.5 * (d + (rr - ss) * (rr + ss) / d);
    let product = (-d + rr + ss) * (d + rr - ss) * (d - rr + ss) * (d + rr + ss);
    if !along.is_finite() || !product.is_finite() || product <= 0.0 {
        return Ok(false);
    }
    let height = product.sqrt() / (2.0 * d) * scale;
    let along = along * scale;
    if !height.is_finite() || height <= tolerance {
        return Ok(false);
    }
    let ux = dx / distance;
    let uy = dy / distance;
    let base_x = p.x + along * ux;
    let base_y = p.y + along * uy;
    let minus = [base_x + height * uy, base_y - height * ux];
    let plus = [base_x - height * uy, base_y + height * ux];
    if minus == plus
        || minus
            .iter()
            .chain(plus.iter())
            .any(|value| !value.is_finite())
    {
        return Ok(false);
    }
    join.edges(2)?;
    data.try_reserve(384)
        .map_err(|_| err("svg.allocation", "circle lens path allocation failed"))?;
    write!(
        data,
        "M{} {}A{r} {r} 0 {} 1 {} {}A{s} {s} 0 {} 1 {} {}Z",
        minus[0],
        minus[1],
        u8::from(along < 0.0),
        plus[0],
        plus[1],
        u8::from(along > distance),
        minus[0],
        minus[1]
    )
    .map_err(|_| err("svg.format", "circle lens path formatting failed"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies analytic lens joins, positive winding, containment and conservative numeric refusal.
    /// # Panics
    /// Panics if clear circle geometry is rejected, shared endpoints drift, or uncertainty is hidden.
    #[test]
    fn analytic_lens_keeps_shared_endpoints_and_numeric_fallback() {
        let mut join = SvgJoin::new(
            &CanvasSpec {
                width: 10.0,
                height: 10.0,
            },
            10_000,
            &|| false,
        )
        .unwrap();
        for (a, b) in [
            ((Point2::new(3.0, 3.0), 1.0), (Point2::new(4.0, 3.0), 1.0)),
            ((Point2::new(3.0, 3.0), 2.0), (Point2::new(4.0, 3.0), 1.5)),
        ] {
            let mut data = String::new();
            assert!(append_lens(&mut join, &mut data, a, b).unwrap());
            assert_eq!(data.matches('A').count(), 2);
            let first = data.strip_prefix('M').unwrap().split('A').next().unwrap();
            let point: Vec<f64> = first
                .split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect();
            assert!(((point[0] - a.0.x).hypot(point[1] - a.0.y) - a.1).abs() < 1.0e-12);
            assert!(((point[0] - b.0.x).hypot(point[1] - b.0.y) - b.1).abs() < 1.0e-12);
        }
        for (a, b) in [
            ((Point2::new(3.0, 3.0), 2.0), (Point2::new(3.0, 3.0), 1.0)),
            ((Point2::new(3.0, 3.0), 2.0), (Point2::new(3.25, 3.0), 1.0)),
        ] {
            let mut data = String::new();
            assert!(append_lens(&mut join, &mut data, a, b).unwrap());
            assert_eq!(data.matches('a').count(), 4);
        }
        for x in [5.0, 5.0_f64.next_down(), 3.0_f64.next_up()] {
            assert!(
                !append_lens(
                    &mut join,
                    &mut String::new(),
                    (Point2::new(3.0, 3.0), 1.0),
                    (Point2::new(x, 3.0), 1.0)
                )
                .unwrap()
            );
        }
    }
}
