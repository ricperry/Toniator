use std::fs;

use toniator_domain::{
    ArtworkWeightResponse, CanvasSpec, CoveragePolicy, PatternDefinition, PatternDefinitionId,
    PatternMechanism, PatternMechanismId, PatternOutputLayerId, RandomSiteCharacter,
    ResolvedDensityMetric2D, SiteDensityModulation, SiteExclusionPolicy, SourceMapping,
    SourceMappingComponent, SourcePlacement, SourceWeighting, validate_pattern_definition,
};
use toniator_patterns::{
    GridInspectRequest, MarkResponse, RandomSiteDiagnostics, StructuralProductCapability,
    TypedFamilyOutput, evaluate_typed_family_product_cancellable,
    evaluate_typed_family_product_with_source_cancellable, realize_typed_mapped_outputs,
    realize_typed_source_color_outputs, resolve_pattern_pipeline,
    resolve_pattern_pipeline_for_channel,
};
use toniator_sampling::{SourceFormatHint, decode_source};

/// Builds a bounded Feature-size-one Scatter fixture from current canonical density intent.
/// # Panics
/// Panics if the fixed positive fixture cannot resolve its canonical density.
fn request() -> GridInspectRequest {
    GridInspectRequest {
        canvas: CanvasSpec {
            width: 120.0,
            height: 80.0,
        },
        // Current physical Scatter lengths use Feature size 1 (Density 100),
        // rather than the historical ten-across accepted-count interpretation.
        density: toniator_domain::DensityMetric2D::default_for_canvas(&CanvasSpec {
            width: 120.0,
            height: 80.0,
        })
        .unwrap()
        .resolve(&CanvasSpec {
            width: 120.0,
            height: 80.0,
        })
        .unwrap(),
        rotation_degrees: 17.0,
        translation_x: 3.25,
        translation_y: -4.5,
        guard_steps: 2,
        support_radius: 4.0,
        max_family_candidates: 20_000,
    }
}

fn natural_request() -> GridInspectRequest {
    GridInspectRequest {
        canvas: CanvasSpec {
            width: 1024.0,
            height: 1024.0,
        },
        density: ResolvedDensityMetric2D {
            across_x: 102.0,
            across_y: 102.0,
        },
        rotation_degrees: 0.0,
        translation_x: 0.0,
        translation_y: 0.0,
        guard_steps: 2,
        support_radius: 4.5,
        max_family_candidates: 1_048_576,
    }
}

fn definition(
    character: RandomSiteCharacter,
    modulation: SiteDensityModulation,
    exclusion: SiteExclusionPolicy,
    maximum_attempts: u32,
) -> PatternDefinition {
    PatternDefinition::random_sites(
        PatternDefinitionId(41),
        "site mechanisms",
        PatternMechanismId(101),
        PatternMechanismId(102),
        PatternMechanismId(103),
        PatternMechanismId(104),
        PatternOutputLayerId(105),
        character,
        0x1234_5678,
        modulation,
        exclusion,
        maximum_attempts,
        16_000_000,
        CoveragePolicy {
            guard_steps: 2,
            additional_margin: 4.0,
        },
    )
}

/// Binds structural artwork weighting through its receiving channel, never preset payload fields.
/// # Panics
/// Panics if the bounded current weighting fixture or pattern pipeline is invalid.
fn weighted_plan(
    definition: &PatternDefinition,
    mapping: SourceMapping,
    strength: f64,
    response: ArtworkWeightResponse,
) -> toniator_patterns::PatternPipelinePlan {
    resolve_pattern_pipeline_for_channel(
        definition,
        SourceWeighting {
            mapping,
            strength,
            response,
        },
    )
    .unwrap()
}

fn output(definition: &PatternDefinition) -> TypedFamilyOutput {
    let plan = resolve_pattern_pipeline(definition).unwrap();
    assert_eq!(
        plan.family.product,
        StructuralProductCapability::RandomSites
    );
    evaluate_typed_family_product_cancellable(&plan.family, &request(), &|| false).unwrap()
}

fn output_with_seed(mut definition: PatternDefinition, seed: u32) -> TypedFamilyOutput {
    let PatternMechanism::RandomSiteProcess { seed: stored, .. } = &mut definition.mechanisms[0]
    else {
        panic!("expected random process");
    };
    *stored = seed;
    output(&definition)
}

/// Computes the observed lower pair distance from truthful evaluator sites.
fn pairwise_minimum(output: &TypedFamilyOutput) -> f64 {
    let sites = output.site_set().sites();
    sites
        .iter()
        .enumerate()
        .flat_map(|(index, first)| sites[index + 1..].iter().map(move |second| (first, second)))
        .map(|(first, second)| {
            let dx = first.position.x - second.position.x;
            let dy = first.position.y - second.position.y;
            (dx * dx + dy * dy).sqrt()
        })
        .fold(f64::INFINITY, f64::min)
}

/// Distinguishes seeded Scatter processes using physical spacing and exclusion at Feature size one.
/// # Panics
/// Panics if repeated geometry changes or the three processes lose their spacing distinction.
#[test]
fn raw_even_and_clustered_are_seeded_distinct_and_even_is_not_an_alias() {
    let raw = output(&definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    ));
    let raw_repeat = output(&definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    ));
    let even = output(&definition(
        RandomSiteCharacter::Even {
            minimum_center_distance: 8.0,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    ));
    let clustered = output(&definition(
        RandomSiteCharacter::Clustered {
            cluster_density: 0.15,
            cluster_spread: 5.0,
            cluster_strength: 0.9,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    ));
    assert_eq!(raw, raw_repeat);
    assert_ne!(raw.family_fingerprint(), even.family_fingerprint());
    assert_ne!(raw.family_fingerprint(), clustered.family_fingerprint());
    assert!(pairwise_minimum(&even) >= 8.0);
    assert!(pairwise_minimum(&raw) < 8.0);
}

/// Pins current Feature-size-one random coordinates independently of reserved-policy comparisons.
/// The 120×80, seed 0x12345678 fixture retains its authored rotation/translation and full guard field;
/// a future centered-guide origin correction must not silently move these Scatter sites.
/// # Panics
/// Panics if the fixed current spatial-density fixture changes identity or its first three positions.
#[test]
fn current_random_coordinates_ignore_unrelated_centered_guide_origin_changes() {
    let raw = output(&definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    ));
    assert_eq!(
        raw.family_fingerprint(),
        "fnv1a64:77bffeffbf8005ff:nominal-cell-basis:fnv1a64:8c7c01d6887ad277"
    );
    assert_eq!(
        raw.site_set()
            .sites()
            .iter()
            .take(3)
            .map(|site| site.position)
            .collect::<Vec<_>>(),
        vec![
            toniator_patterns::Point2::new(14.263281239082335, 27.343284472559468),
            toniator_patterns::Point2::new(-12.239276232959103, 25.544652038545944),
            toniator_patterns::Point2::new(142.87851255134677, 11.321135434880738),
        ]
    );
}

/// Keeps inactive recipe effort fields outside random-site geometry and identity.
/// # Panics
/// Panics if changing reserved attempt or neighbor counters changes an ordinary completed field.
#[test]
fn random_family_geometry_and_identity_ignore_reserved_recipe_effort_fields() {
    let original = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    );
    let raw = output(&original);
    let mut reserved = original;
    let PatternMechanism::RandomSiteProduct {
        maximum_attempts,
        maximum_neighbor_checks,
        ..
    } = &mut reserved.mechanisms[3]
    else {
        panic!("expected random site product");
    };
    *maximum_attempts = 1;
    *maximum_neighbor_checks = 1;
    assert!(!raw.site_set().is_empty());
    let changed_policy = output(&reserved);
    assert_eq!(
        raw.family_fingerprint(),
        changed_policy.family_fingerprint()
    );
    assert_eq!(raw.site_set(), changed_policy.site_set());
    assert_eq!(
        raw.random_diagnostics(),
        changed_policy.random_diagnostics()
    );
}

/// Proves zero-seed normalization and process metrics remain deterministic.
/// # Panics
/// Panics if seed identity or physical clustering/exclusion distinctions change.
#[test]
fn zero_seed_is_repeatable_distinct_and_quality_metrics_separate_processes() {
    let raw_definition = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        64,
    );
    let raw_zero = output_with_seed(raw_definition.clone(), 0);
    assert_eq!(raw_zero, output_with_seed(raw_definition.clone(), 0));
    assert_ne!(
        raw_zero.family_fingerprint(),
        output_with_seed(raw_definition.clone(), 1).family_fingerprint()
    );
    let even = output_with_seed(
        definition(
            RandomSiteCharacter::Even {
                minimum_center_distance: 7.0,
            },
            SiteDensityModulation::Uniform,
            SiteExclusionPolicy::None,
            64,
        ),
        0,
    );
    let clustered = output_with_seed(
        definition(
            RandomSiteCharacter::Clustered {
                cluster_density: 0.1,
                cluster_spread: 4.0,
                cluster_strength: 0.95,
            },
            SiteDensityModulation::Uniform,
            SiteExclusionPolicy::None,
            64,
        ),
        0,
    );
    let occupancy = |value: &TypedFamilyOutput| {
        let mut cells = std::collections::BTreeSet::new();
        for site in value
            .site_set()
            .sites()
            .iter()
            .filter(|site| site.scope == toniator_geometry::SiteScope::Canvas)
        {
            cells.insert((
                (site.position.x / 20.0).floor() as i32,
                (site.position.y / 20.0).floor() as i32,
            ));
        }
        cells.len()
    };
    assert!(pairwise_minimum(&even) > pairwise_minimum(&raw_zero));
    assert!(occupancy(&clustered) < occupancy(&raw_zero));
    assert!(pairwise_minimum(&even) >= 7.0);
}

/// Proves exclusion preserves minimum distance and reports the spatially offered population.
/// # Panics
/// Panics if current fixture construction or the asserted structural/source contract fails.
#[test]
fn minimum_center_exclusion_preserves_spacing_and_reports_unsatisfiable_density() {
    let center = output(&definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 9.0 },
        64,
    ));
    assert!(pairwise_minimum(&center) >= 9.0);
    let constrained = output(&definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 40.0 },
        1,
    ));
    let diagnostics = constrained
        .random_diagnostics()
        .expect("random diagnostics");
    assert!(diagnostics.achieved_sites < diagnostics.offered_candidates);
    assert_eq!(diagnostics.achieved_sites, constrained.site_set().len());
    assert_eq!(
        diagnostics.canvas_sites + diagnostics.guard_sites,
        diagnostics.achieved_sites
    );
    assert!(diagnostics.rejected_by_exclusion > 0);
}

/// Proves natural random sites remain the authority before both circle realizers.
///
/// # Panics
///
/// Panics when either realizer no longer projects the evaluated random site set.
#[test]
/// Checks current structural diagnostics and both mapped/native source-painted realization.
/// # Panics
/// Panics if current fixture construction or the asserted structural/source contract fails.
fn natural_random_product_publishes_sites_before_mapped_and_source_color_realization() {
    let constrained_definition = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 8.0 },
        32,
    );
    let plan = resolve_pattern_pipeline(&constrained_definition).unwrap();
    let mut family_request = natural_request();
    family_request.support_radius = 10.0;
    let family =
        evaluate_typed_family_product_cancellable(&plan.family, &family_request, &|| false)
            .unwrap();
    let diagnostics = family.random_diagnostics().expect("random diagnostics");
    assert!(diagnostics.offered_candidates >= 10_404);
    assert!(diagnostics.achieved_sites > 0);
    assert!(diagnostics.canvas_sites > 0);
    assert_eq!(diagnostics.achieved_sites, family.site_set().len());
    assert!(
        diagnostics.rejected_by_density
            + diagnostics.rejected_by_exclusion
            + diagnostics.rejected_outside_envelope
            <= diagnostics.candidates_considered
    );
    let assets = format!("{}/../../assets", env!("CARGO_MANIFEST_DIR"));
    let source = decode_source(
        &fs::read(format!("{assets}/raster-sample.png")).unwrap(),
        SourceFormatHint::Png,
    )
    .unwrap();
    let mapping = SourceMapping {
        component: SourceMappingComponent::Luminance,
        placement: SourcePlacement::StretchToCanvas,
        inverted: false,
        gain: 1.0,
        bias: 0.0,
        tone: Default::default(),
    };
    let response = MarkResponse {
        minimum_fill: 0.2,
        maximum_fill: 0.9,
        rotation_offset_degrees: 0.0,
    };
    let mapped = realize_typed_mapped_outputs(
        &family,
        &plan,
        &source,
        &family_request.canvas,
        mapping,
        response,
    )
    .unwrap();
    assert_eq!(mapped.output.marks.len(), family.site_set().len());
    assert!(mapped.output.marks.iter().any(|mark| mark.radius > 0.0));
    let source_color = realize_typed_source_color_outputs(
        &family,
        &plan,
        &source,
        &family_request.canvas,
        mapping,
        response,
    )
    .unwrap();
    assert!(!source_color.output.marks.is_empty());
    assert!(source_color.output.marks.len() <= family.site_set().len());
    assert!(
        source_color
            .output
            .marks
            .iter()
            .any(|mark| mark.mark.radius > 0.0)
    );
}

/// Measures bounded natural distributions from truthful site sets without adapters.
///
/// # Panics
///
/// Panics when deterministic random distribution bounds no longer hold.
#[test]
fn natural_random_distribution_metrics_are_bounded_and_structurally_distinct() {
    let source_path = format!(
        "{}/../../assets/raster-sample.png",
        env!("CARGO_MANIFEST_DIR")
    );
    let source = decode_source(&fs::read(source_path).unwrap(), SourceFormatHint::Png).unwrap();
    let mapping = SourceMapping {
        component: SourceMappingComponent::Luminance,
        placement: SourcePlacement::StretchToCanvas,
        inverted: false,
        gain: 1.0,
        bias: 0.0,
        tone: Default::default(),
    };
    let raw_definition = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    );
    let even_definition = definition(
        RandomSiteCharacter::Even {
            minimum_center_distance: 8.0,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        32,
    );
    let clustered_definition = definition(
        RandomSiteCharacter::Clustered {
            cluster_density: 0.001,
            cluster_spread: 18.0,
            cluster_strength: 1.0,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 8.0 },
        32,
    );
    let weighted_definition = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::ArtworkWeighted,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 8.0 },
        32,
    );
    let evaluate = |definition: &PatternDefinition, weighted: bool| {
        let plan = if weighted {
            weighted_plan(definition, mapping, 0.85, ArtworkWeightResponse::Linear)
        } else {
            resolve_pattern_pipeline(definition).unwrap()
        };
        evaluate_typed_family_product_with_source_cancellable(
            &plan.family,
            &natural_request(),
            weighted.then_some(&source),
            &|| false,
        )
        .unwrap()
    };
    let raw = evaluate(&raw_definition, false);
    let even = evaluate(&even_definition, false);
    let clustered = evaluate(&clustered_definition, false);
    let weighted = evaluate(&weighted_definition, true);
    let occupancy = |value: &TypedFamilyOutput| {
        let mut bins = std::collections::BTreeMap::<(i32, i32), usize>::new();
        for site in value.site_set().sites() {
            if !(0.0..=1024.0).contains(&site.position.x)
                || !(0.0..=1024.0).contains(&site.position.y)
            {
                continue;
            }
            let cell = (
                (site.position.x / 32.0).floor() as i32,
                (site.position.y / 32.0).floor() as i32,
            );
            *bins.entry(cell).or_default() += 1;
        }
        (bins.len(), bins.values().copied().max().unwrap_or(0))
    };
    let response_mean = |value: &TypedFamilyOutput| {
        value
            .site_set()
            .sites()
            .iter()
            .map(|site| {
                source
                    .sample_density_weight(site.position, &natural_request().canvas, mapping)
                    .unwrap()
            })
            .sum::<f64>()
            / value.site_set().len() as f64
    };
    fn random(value: &TypedFamilyOutput) -> &RandomSiteDiagnostics {
        value.random_diagnostics().expect("random diagnostics")
    }
    for value in [&raw, &even, &clustered, &weighted] {
        assert!(random(value).canvas_sites > 0);
        assert!(random(value).achieved_sites > 0);
        assert_eq!(random(value).achieved_sites, value.site_set().len());
    }
    let (raw_bins, _raw_peak) = occupancy(&raw);
    let (even_bins, _even_peak) = occupancy(&even);
    let (clustered_bins, _clustered_peak) = occupancy(&clustered);
    assert!(even_bins >= raw_bins.saturating_sub(8));
    assert!(clustered_bins * 2 < raw_bins);
    assert!(response_mean(&weighted) > response_mean(&raw));
}

#[test]
/// Binds channel-owned weighting and verifies only weighted placement consumes decoded pixel identity.
/// # Panics
/// Panics if current fixture construction or the asserted structural/source contract fails.
fn artwork_weighting_uses_decoded_pixel_identity_only_for_weighted_structure() {
    let mapping = SourceMapping {
        component: SourceMappingComponent::Luminance,
        placement: SourcePlacement::StretchToCanvas,
        inverted: false,
        gain: 1.0,
        bias: 0.0,
        tone: Default::default(),
    };
    let weighted = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::ArtworkWeighted,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 4.0 },
        64,
    );
    let plan = weighted_plan(&weighted, mapping, 1.0, ArtworkWeightResponse::Linear);
    let assets = format!("{}/../../assets", env!("CARGO_MANIFEST_DIR"));
    let raster = decode_source(
        &fs::read(format!("{assets}/raster-sample.png")).unwrap(),
        SourceFormatHint::Png,
    )
    .unwrap();
    let vector = decode_source(
        &fs::read(format!("{assets}/vector-sample.svg")).unwrap(),
        SourceFormatHint::Svg,
    )
    .unwrap();
    let raster_output = evaluate_typed_family_product_with_source_cancellable(
        &plan.family,
        &request(),
        Some(&raster),
        &|| false,
    )
    .unwrap();
    let vector_output = evaluate_typed_family_product_with_source_cancellable(
        &plan.family,
        &request(),
        Some(&vector),
        &|| false,
    )
    .unwrap();
    assert_ne!(
        raster_output.family_fingerprint(),
        vector_output.family_fingerprint()
    );
    let error = evaluate_typed_family_product_with_source_cancellable(
        &plan.family,
        &request(),
        None,
        &|| false,
    )
    .unwrap_err();
    assert_eq!(error.path(), "pattern.family.random_sites.source");
}

/// Binds channel-owned response on both immutable artworks while keeping decoded-source identity explicit.
/// # Panics
/// Panics if weighting fails to prefer source density or response identity is lost.
#[test]
fn artwork_weight_response_binds_both_project_fields() {
    let mapping = SourceMapping {
        component: SourceMappingComponent::Luminance,
        placement: SourcePlacement::StretchToCanvas,
        inverted: false,
        gain: 1.0,
        bias: 0.0,
        tone: Default::default(),
    };
    let assets = format!("{}/../../assets", env!("CARGO_MANIFEST_DIR"));
    for (path, format) in [
        (format!("{assets}/raster-sample.png"), SourceFormatHint::Png),
        (format!("{assets}/vector-sample.svg"), SourceFormatHint::Svg),
    ] {
        let field = decode_source(&fs::read(path).unwrap(), format).unwrap();
        let raw = definition(
            RandomSiteCharacter::RawUniform,
            SiteDensityModulation::Uniform,
            SiteExclusionPolicy::None,
            64,
        );
        let linear = definition(
            RandomSiteCharacter::RawUniform,
            SiteDensityModulation::ArtworkWeighted,
            SiteExclusionPolicy::None,
            64,
        );
        let smoothstep = definition(
            RandomSiteCharacter::RawUniform,
            SiteDensityModulation::ArtworkWeighted,
            SiteExclusionPolicy::None,
            64,
        );
        let raw_plan = resolve_pattern_pipeline(&raw).unwrap();
        let linear_plan = weighted_plan(&linear, mapping, 1.0, ArtworkWeightResponse::Linear);
        let smoothstep_plan =
            weighted_plan(&smoothstep, mapping, 1.0, ArtworkWeightResponse::Smoothstep);
        let raw = evaluate_typed_family_product_with_source_cancellable(
            &raw_plan.family,
            &request(),
            Some(&field),
            &|| false,
        )
        .unwrap();
        let linear = evaluate_typed_family_product_with_source_cancellable(
            &linear_plan.family,
            &request(),
            Some(&field),
            &|| false,
        )
        .unwrap();
        let smoothstep = evaluate_typed_family_product_with_source_cancellable(
            &smoothstep_plan.family,
            &request(),
            Some(&field),
            &|| false,
        )
        .unwrap();
        let mean = |value: &TypedFamilyOutput| {
            value
                .site_set()
                .sites()
                .iter()
                .map(|site| {
                    field
                        .sample_density_weight(site.position, &request().canvas, mapping)
                        .unwrap()
                })
                .sum::<f64>()
                / value.site_set().len() as f64
        };
        assert!(mean(&linear) > mean(&raw));
        assert_ne!(linear.family_fingerprint(), smoothstep.family_fingerprint());
    }
}

/// Measures structural source weighting on a controlled midtone, independently of artwork content.
/// Equal seeded offered candidates survive in a strict subset under Smoothstep below one half;
/// candidate ordinals remain the source authority even when accepted-site ordinals change.
/// # Panics
/// Panics if response binding loses its identity, subset relation or witnessed density difference.
#[test]
fn midtone_weight_response_preserves_candidate_survival_order() {
    let field = decode_source(br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="#888888"/></svg>"##,
        SourceFormatHint::Svg).unwrap();
    let mapping = SourceMapping::canonical(SourceMappingComponent::Luminance);
    let pattern = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::ArtworkWeighted,
        SiteExclusionPolicy::None,
        64,
    );
    let evaluate = |response| {
        let plan = weighted_plan(&pattern, mapping, 1.0, response);
        evaluate_typed_family_product_with_source_cancellable(
            &plan.family,
            &request(),
            Some(&field),
            &|| false,
        )
        .unwrap()
    };
    let linear = evaluate(ArtworkWeightResponse::Linear);
    let smooth = evaluate(ArtworkWeightResponse::Smoothstep);
    let candidates = |output: &TypedFamilyOutput| {
        output
            .site_set()
            .iter()
            .filter(|site| site.scope == toniator_geometry::SiteScope::Canvas)
            .map(|site| match site.provenance {
                toniator_geometry::FamilySiteProvenance::Random {
                    candidate_ordinal, ..
                } => candidate_ordinal,
                _ => panic!("random candidate provenance"),
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let linear_candidates = candidates(&linear);
    let smooth_candidates = candidates(&smooth);
    assert!(!smooth_candidates.is_empty());
    assert!(smooth_candidates.is_subset(&linear_candidates));
    assert!(smooth_candidates.len() < linear_candidates.len());
    assert_ne!(linear.family_fingerprint(), smooth.family_fingerprint());
}

#[test]
fn validation_rejects_random_chain_order_nonfinite_and_bad_limits_before_evaluation() {
    let mut invalid = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        16,
    );
    invalid.mechanisms.swap(0, 1);
    assert_eq!(
        validate_pattern_definition(&invalid).unwrap_err().path(),
        "pattern_definitions.family"
    );
    let invalid = definition(
        RandomSiteCharacter::Even {
            minimum_center_distance: f64::NAN,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        16,
    );
    assert_eq!(
        validate_pattern_definition(&invalid).unwrap_err().path(),
        "pattern_definitions.mechanisms.random_sites.minimum_center_distance"
    );
    let mut zero_attempts = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        16,
    );
    let PatternMechanism::RandomSiteProduct {
        maximum_attempts, ..
    } = &mut zero_attempts.mechanisms[3]
    else {
        panic!("expected site product");
    };
    *maximum_attempts = 0;
    assert_eq!(
        validate_pattern_definition(&zero_attempts)
            .unwrap_err()
            .path(),
        "pattern_definitions.mechanisms.random_sites.maximum_attempts"
    );
    let mut zero_neighbors = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::None,
        16,
    );
    let PatternMechanism::RandomSiteProduct {
        maximum_neighbor_checks,
        ..
    } = &mut zero_neighbors.mechanisms[3]
    else {
        panic!("expected site product");
    };
    *maximum_neighbor_checks = 0;
    assert_eq!(
        validate_pattern_definition(&zero_neighbors)
            .unwrap_err()
            .path(),
        "pattern_definitions.mechanisms.random_sites.maximum_neighbor_checks"
    );
}

/// Proves cancellation, fallible extreme-density handling, deterministic
/// progress, and explicit evaluator limits remain while recipe caps are inactive.
/// # Panics
/// Panics if bounded cancellation, representability, limits or deterministic progress contracts fail.
#[test]
fn random_work_obeys_cancellation_and_explicit_evaluator_limits_only() {
    let constrained_definition = definition(
        RandomSiteCharacter::Even {
            minimum_center_distance: 4.0,
        },
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 4.0 },
        64,
    );
    let plan = resolve_pattern_pipeline(&constrained_definition).unwrap();
    let polls = std::cell::Cell::new(0_u32);
    let cancelled = evaluate_typed_family_product_cancellable(&plan.family, &request(), &|| {
        let next = polls.get() + 1;
        polls.set(next);
        next > 12
    })
    .unwrap_err();
    assert_eq!(cancelled.path(), "evaluation.cancelled");
    let mut limited = request();
    limited.max_family_candidates = 1;
    let error =
        evaluate_typed_family_product_cancellable(&plan.family, &limited, &|| false).unwrap_err();
    assert_eq!(error.path(), "coverage.candidate_limit");
    let mut extreme = request();
    // This is deliberately beyond addressable population, rather than a near-limit
    // but representable request that could legitimately start allocating.
    let extreme_axis = usize::MAX as f64;
    assert!(extreme_axis * extreme_axis > usize::MAX as f64);
    extreme.density = ResolvedDensityMetric2D {
        across_x: extreme_axis,
        across_y: extreme_axis,
    };
    extreme.max_family_candidates = usize::MAX;
    let error = evaluate_typed_family_product_cancellable(&plan.family, &extreme, &|| false)
        .expect_err("machine-unrepresentable padded work fails before allocation");
    assert_eq!(error.path(), "pattern.family.random_sites.nominal_spacing");
    let mut neighbor_limited = definition(
        RandomSiteCharacter::RawUniform,
        SiteDensityModulation::Uniform,
        SiteExclusionPolicy::MinimumCenterDistance { minimum: 4.0 },
        64,
    );
    let PatternMechanism::RandomSiteProduct {
        maximum_neighbor_checks,
        ..
    } = &mut neighbor_limited.mechanisms[3]
    else {
        panic!("expected site product");
    };
    *maximum_neighbor_checks = 1;
    let plan = resolve_pattern_pipeline(&neighbor_limited).unwrap();
    let progress = std::sync::Mutex::new(Vec::new());
    let output = toniator_patterns::evaluate_typed_family_product_with_source_progress_cancellable(
        &plan.family,
        &request(),
        None,
        &|| false,
        &|completed, total| progress.lock().unwrap().push((completed, total)),
    )
    .expect("recipe neighbor caps do not limit normal creative evaluation");
    assert!(!output.site_set().is_empty());
    let progress = progress.into_inner().unwrap();
    assert!(
        progress.len() > 1,
        "candidate work reports intermediate progress"
    );
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let &(completed, total) = progress.last().expect("progress completes");
    assert_eq!(completed, total);
    let repeated_progress = std::sync::Mutex::new(Vec::new());
    let repeated =
        toniator_patterns::evaluate_typed_family_product_with_source_progress_cancellable(
            &plan.family,
            &request(),
            None,
            &|| false,
            &|completed, total| {
                repeated_progress.lock().unwrap().push((completed, total));
            },
        )
        .expect("repeated random evaluation succeeds");
    assert_eq!(repeated.site_set(), output.site_set());
    assert_eq!(repeated_progress.into_inner().unwrap(), progress);
}
