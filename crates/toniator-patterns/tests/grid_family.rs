use std::collections::BTreeSet;

use toniator_domain::{
    CanvasSpec, CoveragePolicy, DensityMetric2D, GeneralizedSiteProduct, GuideDimensionId,
    MarkOrientation, PatternDefinition, PatternDefinitionId, PatternMechanismId,
    PatternOutputLayerId, RandomSiteCharacter, ResolvedDensityMetric2D, SiteDensityModulation,
    SiteExclusionPolicy, StraightGuideDimension, StraightGuideRepetition,
};
use toniator_geometry::{FamilySiteProvenance, SiteId, Vector2};
use toniator_patterns::{
    ANTIALIAS_MARGIN, GridInspectRequest, MarkResponse, StructuralProductCapability,
    directional_spacing, evaluate_straight_grid, evaluate_typed_family,
    evaluate_typed_family_product_cancellable,
    evaluate_typed_family_product_with_source_cancellable,
    evaluate_typed_family_product_with_source_progress_cancellable, realize_typed_mapped_outputs,
    resolve_pattern_pipeline,
};
use toniator_sampling::{SourceFormatHint, decode_source};

fn request(rotation_degrees: f64, translation_x: f64, translation_y: f64) -> GridInspectRequest {
    GridInspectRequest {
        canvas: CanvasSpec {
            width: 900.0,
            height: 600.0,
        },
        density: ResolvedDensityMetric2D {
            across_x: 90.0,
            across_y: 60.0,
        },
        rotation_degrees,
        translation_x,
        translation_y,
        guard_steps: 2,
        support_radius: 4.5,
        max_family_candidates: 1_048_576,
    }
}

/// Proves the centered-local straight-grid adapter reports exact spacing and inclusive ranges.
#[test]
fn resolves_reference_spacing_and_inclusive_guide_ranges() {
    let output = evaluate_straight_grid(&request(0.0, 0.0, 0.0)).expect("valid family");

    assert_eq!(output.coverage[0].spacing, 10.0);
    assert_eq!(output.coverage[1].spacing, 10.0);
    assert_eq!(output.coverage[0].first_index, -48);
    assert_eq!(output.coverage[0].last_index, 48);
    assert_eq!(output.coverage[1].first_index, -33);
    assert_eq!(output.coverage[1].last_index, 33);
    assert_eq!(output.guides.len(), 164);
    assert_eq!(output.antialias_margin, ANTIALIAS_MARGIN);
}

#[test]
fn directional_frequency_uses_the_authored_axis_density() {
    let mut anisotropic = request(0.0, 0.0, 0.0);
    anisotropic.density = ResolvedDensityMetric2D {
        across_x: 180.0,
        across_y: 60.0,
    };
    let output = evaluate_straight_grid(&anisotropic).expect("valid family");

    assert_eq!(output.coverage[0].spacing, 5.0);
    assert_eq!(output.coverage[1].spacing, 10.0);
    let diagonal = directional_spacing(
        &anisotropic.canvas,
        &anisotropic.density,
        Vector2::new(2_f64.sqrt().recip(), 2_f64.sqrt().recip()),
    )
    .expect("valid diagonal frequency");
    assert!((diagonal - 6.324_555_320_336_759).abs() < 1e-12);
}

/// Proves current density aspect stretches baseline spacing and emitted sites without storing axes.
#[test]
fn density_aspect_stretches_grid_sites_at_one_to_one_two_to_one_and_one_to_two() {
    let canvas = CanvasSpec {
        width: 600.0,
        height: 600.0,
    };
    let mut observed = Vec::new();
    for aspect in [1.0, 2.0, 0.5] {
        let mut input = request(0.0, 0.0, 0.0);
        input.canvas = canvas.clone();
        input.density = DensityMetric2D {
            density: 60.0,
            aspect,
        }
        .resolve(&canvas)
        .expect("positive density/aspect resolves for the evaluator");
        let output = evaluate_straight_grid(&input).expect("resolved layout emits grid sites");
        let ratio = output.coverage[0].spacing / output.coverage[1].spacing;
        assert!((ratio - aspect).abs() < 1e-12);
        assert!(output.sites.iter().all(|site| site.position.is_finite()));
        observed.push(
            output
                .sites
                .iter()
                .map(|site| site.position)
                .collect::<Vec<_>>(),
        );
    }
    assert_ne!(observed[0], observed[1]);
    assert_ne!(observed[0], observed[2]);
    assert_ne!(observed[1], observed[2]);
}

#[test]
fn rotations_translations_and_phase_are_deterministic() {
    for rotation in [0.0, 17.0, 45.0, 89.5, 137.0] {
        for (x, y) in [(0.0, 0.0), (3.25, -4.5), (-6.75, 8.25), (23.25, -24.5)] {
            let first = evaluate_straight_grid(&request(rotation, x, y)).expect("valid family");
            let second = evaluate_straight_grid(&request(rotation, x, y)).expect("valid family");
            assert_eq!(first, second, "rotation={rotation}, translation=({x}, {y})");
            assert!(first.has_only_finite_geometry());
            assert!(first.coverage.iter().all(|coverage| {
                coverage.normalized_phase >= 0.0 && coverage.normalized_phase < coverage.spacing
            }));
        }
    }

    let zero = evaluate_straight_grid(&request(0.0, 0.0, 0.0)).expect("valid family");
    let multi_period = evaluate_straight_grid(&request(0.0, 20.0, -30.0)).expect("valid family");
    assert_eq!(
        zero.coverage[0].normalized_phase,
        multi_period.coverage[0].normalized_phase
    );
    assert_eq!(
        zero.coverage[1].normalized_phase,
        multi_period.coverage[1].normalized_phase
    );
    assert_ne!(zero.family_fingerprint, multi_period.family_fingerprint);
}

#[test]
fn sites_have_stable_ids_ordering_provenance_and_fingerprint() {
    let output = evaluate_straight_grid(&request(17.0, 3.25, -4.5)).expect("valid family");
    let ids: Vec<_> = output.sites.iter().map(|site| site.id).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
    assert!(output.sites.iter().all(|site| {
        site.id.first_dimension_id == site.provenance.contributors[0].dimension_id
            && site.id.first_index == site.provenance.contributors[0].index
            && site.id.second_dimension_id == site.provenance.contributors[1].dimension_id
            && site.id.second_index == site.provenance.contributors[1].index
    }));
    assert!(output.family_fingerprint.starts_with("fnv1a64:"));
}

/// Proves centered-local enumeration publishes every site in the exact world-space envelope.
#[test]
fn support_envelope_is_complete_and_bounded_across_rotation_translation_and_anisotropy() {
    let mut anisotropic = request(45.0, -6.75, 8.25);
    anisotropic.density = ResolvedDensityMetric2D {
        across_x: 180.0,
        across_y: 40.0,
    };
    for input in [
        request(0.0, 0.0, 0.0),
        request(17.0, 3.25, -4.5),
        request(45.0, 23.25, -24.5),
        request(89.5, -6.75, 8.25),
        anisotropic,
    ] {
        let output = evaluate_straight_grid(&input).expect("valid family");
        let emitted: BTreeSet<_> = output.sites.iter().map(|site| site.id).collect();
        let spacing_x = input.canvas.width / input.density.across_x;
        let spacing_y = input.canvas.height / input.density.across_y;
        let envelope = planning_envelope(&input, spacing_x, spacing_y);

        assert!(output.sites.iter().all(|site| {
            distance_to_canvas(
                site.position.x,
                site.position.y,
                input.canvas.width,
                input.canvas.height,
            ) <= envelope + 1e-10
        }));
        for first_index in -220_i64..=220 {
            for second_index in -220_i64..=220 {
                let (x, y) =
                    candidate_position(&input, spacing_x, spacing_y, first_index, second_index);
                if distance_to_canvas(x, y, input.canvas.width, input.canvas.height)
                    <= envelope + 1e-10
                {
                    assert!(
                        emitted.contains(&SiteId {
                            first_dimension_id: 1,
                            first_index,
                            second_dimension_id: 2,
                            second_index,
                        }),
                        "missing envelope site ({first_index}, {second_index})"
                    );
                }
            }
        }
    }
}

/// Proves conservative centered-local guide ranges do not publish dead Cartesian corners.
#[test]
fn rotated_coverage_rectangle_omits_all_four_dead_cartesian_corners() {
    let input = request(17.0, 3.25, -4.5);
    let output = evaluate_straight_grid(&input).unwrap();
    let ids: BTreeSet<_> = output.sites.iter().map(|site| site.id).collect();
    let spacing_x = output.coverage[0].spacing;
    let spacing_y = output.coverage[1].spacing;
    let envelope = planning_envelope(&input, spacing_x, spacing_y);
    for first_index in [
        output.coverage[0].first_index,
        output.coverage[0].last_index,
    ] {
        for second_index in [
            output.coverage[1].first_index,
            output.coverage[1].last_index,
        ] {
            let (x, y) =
                candidate_position(&input, spacing_x, spacing_y, first_index, second_index);
            assert!(
                distance_to_canvas(x, y, input.canvas.width, input.canvas.height) > envelope,
                "coverage corner ({first_index}, {second_index}) must lie outside the rounded envelope"
            );
            assert!(
                !ids.contains(&SiteId {
                    first_dimension_id: 1,
                    first_index,
                    second_dimension_id: 2,
                    second_index,
                }),
                "coverage corner ({first_index}, {second_index}) must not be published"
            );
        }
    }
}

/// Proves the centered-local envelope retains its outer required ring with truthful scope.
#[test]
fn support_envelope_retains_required_edge_sites_and_scopes_them_as_guards() {
    let output = evaluate_straight_grid(&request(0.0, 0.0, 0.0)).unwrap();
    let retained = output
        .sites
        .iter()
        .find(|site| {
            site.id
                == SiteId {
                    first_dimension_id: 1,
                    first_index: -47,
                    second_dimension_id: 2,
                    second_index: 0,
                }
        })
        .unwrap();
    assert_eq!(retained.scope, toniator_patterns::SiteScope::Guard);
    assert!(!output.sites.iter().any(|site| site.id
        == SiteId {
            first_dimension_id: 1,
            first_index: -48,
            second_dimension_id: 2,
            second_index: 0,
        }));
}

#[test]
fn rejects_invalid_or_nonfinite_values_before_generation() {
    let mut zero_width = request(0.0, 0.0, 0.0);
    zero_width.canvas.width = 0.0;
    assert_eq!(
        evaluate_straight_grid(&zero_width)
            .expect_err("invalid")
            .path(),
        "canvas.width"
    );

    let mut cases = vec![
        (
            request(0.0, 0.0, 0.0),
            "channel.pattern.layout.density.across_x",
        ),
        (
            request(0.0, 0.0, 0.0),
            "channel.pattern.layout.density.across_y",
        ),
        (
            request(0.0, 0.0, 0.0),
            "channel.pattern.layout.rotation_degrees",
        ),
        (
            request(0.0, 0.0, 0.0),
            "channel.pattern.layout.translation_x",
        ),
        (request(0.0, 0.0, 0.0), "coverage.support_radius"),
    ];
    cases[0].0.density.across_x = f64::NAN;
    cases[1].0.density.across_y = 0.0;
    cases[2].0.rotation_degrees = f64::INFINITY;
    cases[3].0.translation_x = f64::NAN;
    cases[4].0.support_radius = -0.1;
    for (invalid, path) in cases {
        assert_eq!(
            evaluate_straight_grid(&invalid)
                .expect_err("invalid")
                .path(),
            path
        );
    }
}

#[test]
fn candidate_limits_reject_before_family_allocation_and_range_arithmetic_is_checked() {
    let mut default_limited = request(17.0, 3.25, -4.5);
    default_limited.density = ResolvedDensityMetric2D {
        across_x: 5_000.0,
        across_y: 5_000.0,
    };
    assert_eq!(
        evaluate_straight_grid(&default_limited)
            .expect_err("the default policy rejects the multi-million candidate product")
            .path(),
        "coverage.candidate_limit"
    );

    let mut limited = request(17.0, 3.25, -4.5);
    limited.max_family_candidates = 1;
    assert_eq!(
        evaluate_straight_grid(&limited)
            .expect_err("the Cartesian guide range exceeds one candidate")
            .path(),
        "coverage.candidate_limit"
    );

    let mut zero = request(0.0, 0.0, 0.0);
    zero.max_family_candidates = 0;
    assert_eq!(
        evaluate_straight_grid(&zero)
            .expect_err("zero is not a policy")
            .path(),
        "coverage.candidate_limit"
    );
}

fn distance_to_canvas(x: f64, y: f64, width: f64, height: f64) -> f64 {
    let dx = if x < 0.0 {
        -x
    } else if x > width {
        x - width
    } else {
        0.0
    };
    let dy = if y < 0.0 {
        -y
    } else if y > height {
        y - height
    } else {
        0.0
    };
    dx.hypot(dy)
}

fn planning_envelope(input: &GridInspectRequest, spacing_x: f64, spacing_y: f64) -> f64 {
    input.support_radius
        + ANTIALIAS_MARGIN
        + f64::from(input.guard_steps) * spacing_x.max(spacing_y)
}

/// Reconstructs one centered-local candidate under the shared rotation and document placement.
fn candidate_position(
    input: &GridInspectRequest,
    spacing_x: f64,
    spacing_y: f64,
    first_index: i64,
    second_index: i64,
) -> (f64, f64) {
    let radians = input.rotation_degrees.to_radians();
    let (cosine, sine) = (radians.cos(), radians.sin());
    let local_x = first_index as f64 * spacing_x;
    let local_y = second_index as f64 * spacing_y;
    (
        input.canvas.width / 2.0 + cosine * local_x - sine * local_y + input.translation_x,
        input.canvas.height / 2.0 + sine * local_x + cosine * local_y + input.translation_y,
    )
}

/// Builds the independent generalized straight definition used to exercise truthful site forms.
fn generalized_definition(product: GeneralizedSiteProduct) -> PatternDefinition {
    PatternDefinition::generalized_straight_guides(
        PatternDefinitionId(71),
        "truthful generalized sites",
        PatternMechanismId(72),
        PatternMechanismId(73),
        PatternOutputLayerId(74),
        vec![
            StraightGuideDimension {
                id: GuideDimensionId(11),
                baseline_angle_degrees: 17.0,
                phase: 1.25,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 1.0,
                },
            },
            StraightGuideDimension {
                id: GuideDimensionId(12),
                baseline_angle_degrees: 89.5,
                phase: -2.5,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 0.75,
                },
            },
            StraightGuideDimension {
                id: GuideDimensionId(13),
                baseline_angle_degrees: 137.0,
                phase: 0.0,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 1.0,
                },
            },
        ],
        product,
        MarkOrientation::Fixed,
        CoveragePolicy {
            guard_steps: 2,
            additional_margin: 4.5,
        },
    )
}

/// Builds three coincident phase-zero guide dimensions so the evaluator must merge
/// their shared center into one genuine three-contributor intersection site.
fn concurrent_multiway_definition() -> PatternDefinition {
    PatternDefinition::generalized_straight_guides(
        PatternDefinitionId(75),
        "concurrent multiway sites",
        PatternMechanismId(76),
        PatternMechanismId(77),
        PatternOutputLayerId(78),
        vec![
            StraightGuideDimension {
                id: GuideDimensionId(21),
                baseline_angle_degrees: 0.0,
                phase: 0.0,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 1.0,
                },
            },
            StraightGuideDimension {
                id: GuideDimensionId(22),
                baseline_angle_degrees: 60.0,
                phase: 0.0,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 1.0,
                },
            },
            StraightGuideDimension {
                id: GuideDimensionId(23),
                baseline_angle_degrees: 120.0,
                phase: 0.0,
                repetition: StraightGuideRepetition {
                    spacing_multiplier: 1.0,
                },
            },
        ],
        GeneralizedSiteProduct::Intersections {
            dimensions: vec![
                GuideDimensionId(21),
                GuideDimensionId(22),
                GuideDimensionId(23),
            ],
            merge_epsilon: 1e-9,
        },
        MarkOrientation::Fixed,
        CoveragePolicy {
            guard_steps: 2,
            additional_margin: 4.5,
        },
    )
}

/// Builds one random definition while retaining the existing deterministic process IDs.
fn random_definition(
    character: RandomSiteCharacter,
    modulation: SiteDensityModulation,
) -> PatternDefinition {
    PatternDefinition::random_sites(
        PatternDefinitionId(81),
        "truthful random sites",
        PatternMechanismId(82),
        PatternMechanismId(83),
        PatternMechanismId(84),
        PatternMechanismId(85),
        PatternOutputLayerId(86),
        character,
        0x1234_5678,
        modulation,
        SiteExclusionPolicy::None,
        64,
        16_000_000,
        CoveragePolicy {
            guard_steps: 2,
            additional_margin: 4.5,
        },
    )
}

/// Proves every typed family variant exposes one truthful shared site set with bound channel weighting.
/// # Panics
/// Panics if current family evaluation drops sites, misreports achieved population or loses typed provenance.
#[test]
fn typed_family_outputs_publish_truthful_family_site_sets() {
    let grid = PatternDefinition::supported_straight_grid(
        PatternDefinitionId(61),
        "straight",
        PatternMechanismId(62),
        PatternMechanismId(63),
        PatternOutputLayerId(64),
        CoveragePolicy {
            guard_steps: 2,
            additional_margin: 4.5,
        },
    );
    let straight = evaluate_typed_family(&grid, &request(17.0, 3.25, -4.5)).unwrap();
    assert_eq!(
        straight.family().product,
        StructuralProductCapability::GuideIntersections
    );
    assert!(straight.random_diagnostics().is_none());
    assert!(straight.site_set().sites().iter().all(|site| matches!(site.provenance, FamilySiteProvenance::GuideIntersection { ref contributors } if contributors.len() == 2)));

    let multiway =
        evaluate_typed_family(&concurrent_multiway_definition(), &request(0.0, 0.0, 0.0)).unwrap();
    assert!(multiway.site_set().sites().iter().all(|site| matches!(site.provenance, FamilySiteProvenance::GuideIntersection { ref contributors } if contributors.len() >= 2)));
    assert!(multiway.site_set().sites().iter().any(|site| matches!(&site.provenance, FamilySiteProvenance::GuideIntersection { contributors } if contributors.len() >= 3 && contributors.iter().copied().collect::<std::collections::BTreeSet<_>>().len() == contributors.len())));

    let along = generalized_definition(GeneralizedSiteProduct::AlongGuides {
        dimensions: vec![GuideDimensionId(11), GuideDimensionId(13)],
        interval_multiplier: 0.75,
        phase: 0.5,
    });
    let along = evaluate_typed_family(&along, &request(17.0, 3.25, -4.5)).unwrap();
    assert!(
        along
            .site_set()
            .sites()
            .iter()
            .all(|site| matches!(site.provenance, FamilySiteProvenance::AlongGuide { .. }))
    );

    let source = decode_source(
        &std::fs::read("../../assets/raster-sample.png").unwrap(),
        SourceFormatHint::Png,
    )
    .unwrap();
    for (character, modulation) in [
        (
            RandomSiteCharacter::RawUniform,
            SiteDensityModulation::Uniform,
        ),
        (
            RandomSiteCharacter::Even {
                minimum_center_distance: 8.0,
            },
            SiteDensityModulation::Uniform,
        ),
        (
            RandomSiteCharacter::Clustered {
                cluster_density: 0.1,
                cluster_spread: 4.0,
                cluster_strength: 0.9,
            },
            SiteDensityModulation::Uniform,
        ),
        (
            RandomSiteCharacter::RawUniform,
            SiteDensityModulation::ArtworkWeighted,
        ),
    ] {
        let definition = random_definition(character, modulation.clone());
        let plan = toniator_patterns::resolve_pattern_pipeline_for_channel(
            &definition,
            toniator_domain::SourceWeighting {
                mapping: toniator_domain::SourceMapping::canonical(
                    toniator_domain::SourceMappingComponent::Luminance,
                ),
                strength: 0.8,
                response: toniator_domain::ArtworkWeightResponse::Linear,
            },
        )
        .unwrap();
        let output = evaluate_typed_family_product_with_source_cancellable(
            &plan.family,
            &request(17.0, 3.25, -4.5),
            (!matches!(modulation, SiteDensityModulation::Uniform)).then_some(&source),
            &|| false,
        )
        .unwrap();
        assert!(!output.site_set().is_empty());
        assert_eq!(
            output
                .random_diagnostics()
                .expect("random diagnostics")
                .achieved_sites,
            output.site_set().len()
        );
        let expected = if matches!(modulation, SiteDensityModulation::Uniform) {
            toniator_patterns::ResolvedSiteDensityModulation::Uniform
        } else {
            toniator_patterns::ResolvedSiteDensityModulation::ArtworkWeighted {
                mapping: toniator_domain::SourceMapping::canonical(
                    toniator_domain::SourceMappingComponent::Luminance,
                ),
                strength: 0.8,
                response: toniator_domain::ArtworkWeightResponse::Linear,
            }
        };
        assert_eq!(
            plan.family
                .random
                .as_ref()
                .expect("random family")
                .density_modulation,
            expected
        );
        assert!(
            output
                .site_set()
                .sites()
                .iter()
                .all(|site| matches!(site.provenance, FamilySiteProvenance::Random { .. }))
        );
    }
}

/// Proves a normal high-detail three-guide layout reports and completes local merge work.
///
/// This reproduces the Stage 21A Pattern zoom-out regression at density 128 on
/// a 1024-square canvas. The evaluator must recompute the lattice and preserve
/// genuine three-contributor sites without an application-authored normal-work ceiling.
#[test]
fn high_density_three_guide_intersections_use_local_merge_candidates() {
    let mut high_density = request(0.0, 0.0, 0.0);
    high_density.canvas = CanvasSpec {
        width: 1024.0,
        height: 1024.0,
    };
    high_density.density = ResolvedDensityMetric2D {
        across_x: 128.0,
        across_y: 128.0,
    };

    high_density.max_family_candidates = usize::MAX;
    let definition = concurrent_multiway_definition();
    let plan = resolve_pattern_pipeline(&definition).expect("three-guide plan resolves");
    let progress = std::sync::Mutex::new(Vec::new());
    let output = evaluate_typed_family_product_with_source_progress_cancellable(
        &plan.family,
        &high_density,
        None,
        &|| false,
        &|completed, total| progress.lock().unwrap().push((completed, total)),
    )
    .expect("local merging accepts the normal zoom-out density");
    assert!(output.site_set().sites().iter().any(|site| {
        matches!(
            &site.provenance,
            FamilySiteProvenance::GuideIntersection { contributors }
                if contributors.len() >= 3
        )
    }));
    let progress = progress.into_inner().unwrap();
    assert!(
        progress.len() > 2,
        "intersection and merge work report progress"
    );
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let &(completed, total) = progress.last().expect("progress completes");
    assert_eq!(completed, total);
}

/// Proves the private circle seam preserves current site IDs and contributor bytes.
///
/// # Panics
///
/// Panics when current provenance projection or normalized realization changes.
#[test]
fn current_circle_compatibility_adapter_preserves_accepted_site_id_and_contributor_bytes() {
    let source = decode_source(
        &std::fs::read("../../assets/raster-sample.png").unwrap(),
        SourceFormatHint::Png,
    )
    .unwrap();
    let response = MarkResponse {
        minimum_fill: 0.2,
        maximum_fill: 0.9,
        rotation_offset_degrees: 0.0,
    };
    let mapping =
        toniator_domain::SourceMapping::canonical(toniator_domain::SourceMappingComponent::Red);
    let along_definition = generalized_definition(GeneralizedSiteProduct::AlongGuides {
        dimensions: vec![GuideDimensionId(11)],
        interval_multiplier: 0.75,
        phase: 0.5,
    });
    let along_plan = resolve_pattern_pipeline(&along_definition).unwrap();
    let mut along_request = request(17.0, 3.25, -4.5);
    along_request.support_radius = 10.0;
    let along =
        evaluate_typed_family_product_cancellable(&along_plan.family, &along_request, &|| false)
            .unwrap();
    let along_realization = realize_typed_mapped_outputs(
        &along,
        &along_plan,
        &source,
        &along_request.canvas,
        mapping,
        response,
    )
    .unwrap();
    assert!(!along.site_set().is_empty());
    assert_eq!(along.site_set().len(), along_realization.output.marks.len());
    for (site, mark) in along
        .site_set()
        .sites()
        .iter()
        .zip(&along_realization.output.marks)
    {
        let FamilySiteProvenance::AlongGuide {
            guide_id, sequence, ..
        } = site.provenance
        else {
            panic!("along-guide provenance");
        };
        assert_eq!(
            mark.source_site_id.first_dimension_id,
            guide_id.dimension_id
        );
        assert_eq!(mark.source_site_id.first_index, guide_id.index);
        assert_eq!(
            mark.source_site_id.second_dimension_id,
            guide_id.dimension_id
        );
        assert_eq!(mark.source_site_id.second_index, sequence);
        assert_eq!(mark.provenance.contributors, vec![guide_id]);
    }
    let intersection_plan = resolve_pattern_pipeline(&concurrent_multiway_definition()).unwrap();
    let mut intersection_request = request(0.0, 0.0, 0.0);
    intersection_request.support_radius = 10.0;
    let intersections = evaluate_typed_family_product_cancellable(
        &intersection_plan.family,
        &intersection_request,
        &|| false,
    )
    .unwrap();
    let intersection_realization = realize_typed_mapped_outputs(
        &intersections,
        &intersection_plan,
        &source,
        &intersection_request.canvas,
        mapping,
        response,
    )
    .unwrap();
    assert!(!intersections.site_set().is_empty());
    assert_eq!(
        intersections.site_set().len(),
        intersection_realization.output.marks.len()
    );
    for (site, mark) in intersections
        .site_set()
        .sites()
        .iter()
        .zip(&intersection_realization.output.marks)
    {
        let FamilySiteProvenance::GuideIntersection { ref contributors } = site.provenance else {
            panic!("intersection provenance");
        };
        assert!(contributors.len() >= 2);
        assert_eq!(
            mark.source_site_id.first_dimension_id,
            contributors[0].dimension_id
        );
        assert_eq!(mark.source_site_id.first_index, contributors[0].index);
        assert_eq!(
            mark.source_site_id.second_dimension_id,
            contributors[1].dimension_id
        );
        assert_eq!(mark.source_site_id.second_index, contributors[1].index);
        assert_eq!(
            mark.provenance.contributors.as_slice(),
            contributors.as_slice()
        );
    }
    let multiway = intersections
        .site_set()
        .sites()
        .iter()
        .zip(&intersection_realization.output.marks)
        .find(|(site, _)| matches!(&site.provenance, FamilySiteProvenance::GuideIntersection { contributors } if contributors.len() >= 3))
        .expect("concurrent guides produce a multiway intersection");
    let FamilySiteProvenance::GuideIntersection { contributors } = &multiway.0.provenance else {
        panic!("multiway intersection provenance");
    };
    assert_eq!(
        multiway.1.provenance.contributors.as_slice(),
        contributors.as_slice()
    );
    assert_eq!(
        multiway.1.source_site_id.first_dimension_id,
        contributors[0].dimension_id
    );
    assert_eq!(multiway.1.source_site_id.first_index, contributors[0].index);
    assert_eq!(
        multiway.1.source_site_id.second_dimension_id,
        contributors[1].dimension_id
    );
    assert_eq!(
        multiway.1.source_site_id.second_index,
        contributors[1].index
    );
    let random_definition = random_definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
    );
    let random_plan = resolve_pattern_pipeline(&random_definition).unwrap();
    let mut random_request = request(17.0, 3.25, -4.5);
    random_request.support_radius = 10.0;
    let random =
        evaluate_typed_family_product_cancellable(&random_plan.family, &random_request, &|| false)
            .unwrap();
    let random_realization = realize_typed_mapped_outputs(
        &random,
        &random_plan,
        &source,
        &random_request.canvas,
        mapping,
        response,
    )
    .unwrap();
    assert!(!random.site_set().is_empty());
    assert_eq!(
        random.site_set().len(),
        random_realization.output.marks.len()
    );
    for (site, mark) in random
        .site_set()
        .sites()
        .iter()
        .zip(&random_realization.output.marks)
    {
        let FamilySiteProvenance::Random {
            accepted_ordinal, ..
        } = site.provenance
        else {
            panic!("random provenance");
        };
        assert_eq!(mark.source_site_id.first_dimension_id, 85);
        assert_eq!(mark.source_site_id.first_index, accepted_ordinal as i64);
        assert_eq!(mark.source_site_id.second_dimension_id, 82);
        assert_eq!(mark.source_site_id.second_index, 0x1234_5678);
        assert_eq!(
            mark.provenance.contributors[0],
            toniator_geometry::GuideInstanceId {
                dimension_id: 82,
                index: 0x1234_5678,
                component_ordinal: 0,
            }
        );
        assert_eq!(
            mark.provenance.contributors[1],
            toniator_geometry::GuideInstanceId {
                dimension_id: 85,
                index: accepted_ordinal as i64,
                component_ordinal: 0,
            }
        );
    }
}
