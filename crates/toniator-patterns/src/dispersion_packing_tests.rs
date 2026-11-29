//! Qualifies local ribbon packing against geometry, area and cancellation contracts.
use super::*;
use std::cell::Cell;

/// Builds paired-site overdraw with nearby empty space under continuous radial guidance.
/// # Panics
/// Panics if bounded guide-field preparation fails.
fn fixture() -> (Bounds, f64, RibbonField, Vec<Point2>) {
    let bounds = Bounds {
        min: Point2::new(0.0, 0.0),
        max: Point2::new(192.0, 192.0),
    };
    let pitch = 12.0;
    let field = RibbonField::new(
        bounds,
        pitch,
        &|p| Ok(((p.x - 96.0).hypot(p.y - 96.0) / 136.0).min(1.0)),
        &|| false,
    )
    .unwrap();
    let mut sites = Vec::new();
    for y in 0..16 {
        for x in 0..16 {
            sites.push(Point2::new(
                (x as f64 + 0.5) * pitch
                    + if x % 2 == 0 {
                        pitch * 0.3
                    } else {
                        -pitch * 0.3
                    },
                (y as f64 + 0.5) * pitch,
            ));
        }
    }
    (bounds, pitch, field, sites)
}

/// Measures the actual fixed-circle union on a separate fine grid, independent of centroid ownership.
fn coverage(sites: &[Point2], radius: f64) -> f64 {
    let mut covered = 0;
    let mut total = 0;
    for y in (8..184).step_by(2) {
        for x in (8..184).step_by(2) {
            total += 1;
            if sites
                .iter()
                .any(|p| (p.x - x as f64).powi(2) + (p.y - y as f64).powi(2) < radius * radius)
            {
                covered += 1;
            }
        }
    }
    covered as f64 / total as f64
}

/// Preserves count/order, caps movement and improves real coverage without increasing circle radii.
/// # Panics
/// Panics if local packing changes its population, displacement bound, bounds or coverage contract.
#[test]
fn curved_packing_moves_overlap_into_holes_without_more_ink() {
    let (bounds, pitch, field, mut sites) = fixture();
    let before = sites.clone();
    let area = coverage(&before, pitch * 0.56);
    relax_ribbon_sites(
        &mut sites,
        bounds,
        pitch,
        &field,
        0.0,
        &|_| Ok(1.0),
        None,
        &|| false,
    )
    .unwrap();
    assert_eq!(sites.len(), before.len());
    for (old, new) in before.iter().zip(&sites) {
        assert!(bounds.contains(*new));
        assert!((old.x - new.x).hypot(old.y - new.y) <= pitch * 0.5 + 1e-10);
    }
    assert!(
        coverage(&sites, pitch * 0.56) > area + 0.05,
        "{} → {}",
        area,
        coverage(&sites, pitch * 0.56)
    );
}

/// Keeps uniform and straight-gradient guide placement exact, including the accepted flat reference.
/// Zero-mass Blend catchments also keep their previous centers.
/// # Panics
/// Panics if a reference-preserving or zero-mass fast path moves a site.
#[test]
fn straight_and_empty_catchments_keep_exact_sites() {
    let (bounds, pitch, radial, sites) = fixture();
    let guides: [fn(Point2) -> Result<f64, PatternPipelineError>; 2] =
        [|_| Ok(0.9), |p| Ok(p.x / 192.0)];
    for guide in guides {
        let field = RibbonField::new(bounds, pitch, &guide, &|| false).unwrap();
        let mut actual = sites.clone();
        relax_ribbon_sites(
            &mut actual,
            bounds,
            pitch,
            &field,
            0.0,
            &|_| Ok(1.0),
            None,
            &|| false,
        )
        .unwrap();
        assert_eq!(actual, sites);
    }
    let mut actual = sites.clone();
    relax_ribbon_sites(
        &mut actual,
        bounds,
        pitch,
        &radial,
        0.5,
        &|_| Ok(0.0),
        None,
        &|| false,
    )
    .unwrap();
    assert_eq!(actual, sites);
}

/// Polls inside redistribution and propagates source failure before any first-step positions change.
/// The caller publishes only the complete ribbon vector; canceled work remains private.
/// # Panics
/// Panics if a canceled/failing local iteration publishes positions or loses its diagnostic.
#[test]
fn packing_cancellation_and_source_failure_stay_private() {
    let (bounds, pitch, field, sites) = fixture();
    let calls = Cell::new(0);
    let mut actual = sites.clone();
    let error = relax_ribbon_sites(
        &mut actual,
        bounds,
        pitch,
        &field,
        0.0,
        &|_| Ok(1.0),
        None,
        &|| {
            calls.set(calls.get() + 1);
            calls.get() > 10
        },
    )
    .unwrap_err();
    assert_eq!(error.path(), "evaluation.cancelled");
    assert_eq!(actual, sites);
    let error = relax_ribbon_sites(
        &mut actual,
        bounds,
        pitch,
        &field,
        0.5,
        &|_| Err(PatternPipelineError::new("test.source", "source failed")),
        None,
        &|| false,
    )
    .unwrap_err();
    assert_eq!(error.path(), "test.source");
    assert_eq!(actual, sites);
}

/// Retains the approved hash-bucket packing as an independent exact position/control-flow oracle.
/// # Errors
/// Returns the original source/allocation/cancellation diagnostics without publishing partial sites.
fn reference_relax_ribbon_sites(
    sites: &mut [Point2],
    bounds: Bounds,
    pitch: f64,
    field: &RibbonField,
    fraction: f64,
    sample: &dyn Fn(Point2) -> Result<f64, PatternPipelineError>,
    cancel: &dyn Fn() -> bool,
) -> Result<(), PatternPipelineError> {
    let first = field.normals.first().copied().unwrap_or((0.0, 0.0));
    let mut curved = false;
    for chunk in field.normals.chunks(1024) {
        if cancel() {
            return Err(PatternPipelineError::new(
                "evaluation.cancelled",
                "ribbon redistribution was cancelled",
            ));
        }
        if chunk
            .iter()
            .any(|n| (n.0 - first.0).abs() + (n.1 - first.1).abs() >= 1e-12)
        {
            curved = true;
            break;
        }
    }
    if sites.is_empty() || !curved {
        return Ok(());
    }
    let step = pitch * 0.5;
    validate_grid_coordinates(bounds, step)?;
    let (x0, x1) = (
        (bounds.min.x / step).floor() as i64,
        (bounds.max.x / step).ceil() as i64,
    );
    let (y0, y1) = (
        (bounds.min.y / step).floor() as i64,
        (bounds.max.y / step).ceil() as i64,
    );
    let mut sums = Vec::new();
    sums.try_reserve_exact(sites.len()).map_err(|_| {
        PatternPipelineError::new(
            "coverage.dispersion.allocation",
            "ribbon catchment allocation failed",
        )
    })?;
    sums.resize(sites.len(), (0.0, 0.0, 0.0));
    for _ in 0..2 {
        let mut owners = RibbonIndex {
            pitch,
            points: Vec::new(),
            cells: HashMap::new(),
        };
        for (ordinal, point) in sites.iter().enumerate() {
            if ordinal.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon redistribution was cancelled",
                ));
            }
            owners.insert(*point, ordinal, 0)?;
        }
        sums.fill((0.0, 0.0, 0.0));
        for y in y0..y1 {
            if cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon redistribution was cancelled",
                ));
            }
            for x in x0..x1 {
                if ((x - x0) as u64).is_multiple_of(1024) && cancel() {
                    return Err(PatternPipelineError::new(
                        "evaluation.cancelled",
                        "ribbon redistribution was cancelled",
                    ));
                }
                let point = Point2::new((x as f64 + 0.5) * step, (y as f64 + 0.5) * step);
                if !bounds.contains(point) {
                    continue;
                }
                if let Some(owner) = owners.nearest(point) {
                    let mass = if fraction == 0.0 {
                        1.0
                    } else {
                        sample(point)?.clamp(0.0, 1.0).powf(fraction)
                    };
                    sums[owner].0 += mass;
                    sums[owner].1 += mass * point.x;
                    sums[owner].2 += mass * point.y;
                }
            }
        }
        for (ordinal, point) in sites.iter_mut().enumerate() {
            if ordinal.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon redistribution was cancelled",
                ));
            }
            let (mass, x, y) = sums[ordinal];
            if mass == 0.0 {
                continue;
            }
            let tangent = field.tangent(*point);
            let mut variation = 0.0_f64;
            for (dx, dy) in [(-0.5, 0.0), (0.5, 0.0), (0.0, -0.5), (0.0, 0.5)] {
                let local = field.tangent(Point2::new(point.x + dx * pitch, point.y + dy * pitch));
                variation = variation.max((tangent.0 * local.1 - tangent.1 * local.0).abs());
            }
            if variation < 1e-12 {
                continue;
            }
            let influence = (variation / 0.05).min(1.0);
            let dx = x / mass - point.x;
            let dy = y / mass - point.y;
            let scale = (pitch * 0.25 / dx.hypot(dy).max(f64::MIN_POSITIVE)).min(1.0) * influence;
            point.x = (point.x + dx * scale).clamp(bounds.min.x, bounds.max.x);
            point.y = (point.y + dy * scale).clamp(bounds.min.y, bounds.max.y);
        }
    }
    Ok(())
}

/// Keeps the approved revised texture exact after changing only nearest-query storage.
/// The frozen HashMap producer remains an independent full-step position/ordering oracle.
/// # Panics
/// Panics if either Size or varying-source Blend changes any final coordinate bit.
#[test]
fn compact_lookup_preserves_approved_packing_position_bits() {
    let (bounds, pitch, field, sites) = fixture();
    for fraction in [0.0, 0.5] {
        let sample = |p: Point2| Ok((0.15 + 0.7 * (p.x / 192.0) * (p.y / 192.0)).clamp(0.0, 1.0));
        let mut expected = sites.clone();
        reference_relax_ribbon_sites(
            &mut expected,
            bounds,
            pitch,
            &field,
            fraction,
            &sample,
            &|| false,
        )
        .unwrap();
        let mut actual = sites.clone();
        relax_ribbon_sites(
            &mut actual,
            bounds,
            pitch,
            &field,
            fraction,
            &sample,
            None,
            &|| false,
        )
        .unwrap();
        for (a, b) in actual.iter().zip(&expected) {
            assert_eq!(
                [a.x.to_bits(), a.y.to_bits()],
                [b.x.to_bits(), b.y.to_bits()]
            );
        }
    }
}

/// Reuses accepted immutable mesh weights without changing approved Blend position bits.
/// A complete cache avoids repeated source sampling; a missing entry takes the direct fallback.
/// # Panics
/// Panics if either cache route changes the frozen packing's coordinates or requests changed source data.
#[test]
fn immutable_weight_cache_keeps_approved_blend_position_bits() {
    let (bounds, pitch, field, sites) = fixture();
    let fraction = 0.5;
    let sample = |p: Point2| Ok(((p.x - 96.0) / 96.0 * (0.15 + 0.7 * p.y / 192.0)).clamp(0.0, 1.0));
    let mut expected = sites.clone();
    reference_relax_ribbon_sites(
        &mut expected,
        bounds,
        pitch,
        &field,
        fraction,
        &sample,
        &|| false,
    )
    .unwrap();
    let step = pitch * 0.5;
    let mut weights = Vec::new();
    for y in 0..32 {
        for x in 0..32 {
            weights.push(
                sample(Point2::new(
                    (x as f64 + 0.5) * step,
                    (y as f64 + 0.5) * step,
                ))
                .unwrap()
                .powf(fraction),
            );
        }
    }
    let mut actual = sites.clone();
    relax_ribbon_sites(
        &mut actual,
        bounds,
        pitch,
        &field,
        fraction,
        &|_| panic!("complete immutable mesh must be reused"),
        Some(&weights),
        &|| false,
    )
    .unwrap();
    for (a, b) in actual.iter().zip(&expected) {
        assert_eq!(
            [a.x.to_bits(), a.y.to_bits()],
            [b.x.to_bits(), b.y.to_bits()]
        );
    }
    let mut fallback = sites.clone();
    relax_ribbon_sites(
        &mut fallback,
        bounds,
        pitch,
        &field,
        fraction,
        &sample,
        Some(&weights[..16]),
        &|| false,
    )
    .unwrap();
    for (a, b) in fallback.iter().zip(&expected) {
        assert_eq!(
            [a.x.to_bits(), a.y.to_bits()],
            [b.x.to_bits(), b.y.to_bits()]
        );
    }
}
