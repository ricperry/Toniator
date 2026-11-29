//! Cached evaluation consumes document black generation without redecoding immutable source data.
use toniator_domain::*;
use toniator_engine::*;
use toniator_patterns::PresetRegistry;

/// Builds a small calibrated CMYK document whose RGB source contains a colored shadow.
/// # Panics
/// Panics if the current topology or bundled circle calibration cannot be installed.
fn history() -> DocumentHistory {
    let document = Document::new_default_document(
        CanvasSpec {
            width: 32.0,
            height: 24.0,
        },
        SourceReference::Assigned(SourceReferenceId::new("black-policy").unwrap()),
    )
    .unwrap();
    let mut history = DocumentHistory::new(DocumentSession::new(document).unwrap());
    let topology = history
        .document()
        .canonical_channel_topology(
            HalftoneChannelModel::Cmyk,
            ChannelTopologyTemplate::document_base(),
        )
        .unwrap();
    history
        .apply(&DocumentCommand::ReplaceChannelTopology {
            model: HalftoneChannelModel::Cmyk,
            topology,
        })
        .unwrap();
    PresetRegistry::bundled()
        .apply_to_document_base(&mut history, "straight-grid-circles")
        .unwrap();
    let command = history
        .document()
        .set_document_density_field(DensityEditedField::Density, 8.0)
        .unwrap();
    history.apply(&command).unwrap();
    history
}

/// Captures the same immutable encoded source against the current document revision.
/// # Panics
/// Panics if source resolution or scene-only request validation fails.
fn request(history: &DocumentHistory) -> EvaluationRequest {
    EvaluationRequest::new(history.session().document_evaluation_snapshot(),ResolvedSource::new(SourceReferenceId::new("black-policy").unwrap(),br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><rect width="32" height="24" fill="#102040"/></svg>"##.as_slice(),SourceFormatHint::Svg).unwrap()).for_scene().unwrap()
}

/// Measures the independently rendered Black layer, including retained zero-radius guard marks.
/// # Panics
/// Panics if a completed canonical layer cannot pass the ordinary raster consumer.
fn layer_alpha(result: &EvaluationResult, index: usize) -> u64 {
    let source = result.scene();
    let scene = toniator_render::RenderScene::new_modeled(
        source.canvas().clone(),
        "black-policy".into(),
        "black-layer".into(),
        HalftoneChannelModel::Cmyk,
        vec![source.layers()[index].clone()],
    )
    .unwrap();
    let raster = toniator_render::rasterize_output(
        &scene,
        toniator_render::RasterBackground::Transparent,
        None,
        toniator_render::RasterAntialiasing::On,
    )
    .unwrap();
    raster
        .pixels()
        .chunks_exact(4)
        .map(|pixel| u64::from(pixel[3]))
        .sum()
}

/// Proves changed separation uses warm decode with fresh realization and matches a cold evaluation.
/// # Panics
/// Panics if cached source color aliases policies, neutral K remains positive, or replay differs.
#[test]
fn black_generation_policy_reuses_decode_and_invalidates_realization() {
    let mut history = history();
    let mut cache = EvaluationProfileCache::default();
    let full = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    let settings = CmykBlackGeneration {
        mode: CmykBlackGenerationMode::NeutralOnly,
        colored_shadow_amount: 0.4,
    };
    history
        .apply(&DocumentCommand::SetCmykBlackGeneration {
            base: history.document().cmyk_black_generation(),
            settings,
        })
        .unwrap();
    let neutral = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    assert_eq!(
        neutral.diagnostics.aggregate.decoded_source,
        CacheDisposition::Hit
    );
    assert!(
        neutral
            .diagnostics
            .channels
            .iter()
            .all(|channel| channel.realization == CacheDisposition::Miss)
    );
    assert_ne!(
        full.result.source_identity().decoded_pixel_hash,
        neutral.result.source_identity().decoded_pixel_hash
    );
    assert!(layer_alpha(&full.result, 3) > 0);
    assert_eq!(layer_alpha(&neutral.result, 3), 0);
    let mut cold = EvaluationProfileCache::default();
    let replay = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cold,
    )
    .unwrap();
    assert_eq!(replay.result.scene(), neutral.result.scene());
    let repeated = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    assert_eq!(
        repeated.diagnostics.aggregate.decoded_source,
        CacheDisposition::Hit
    );
    assert!(
        repeated
            .diagnostics
            .channels
            .iter()
            .all(|channel| channel.realization == CacheDisposition::Hit)
    );
}

/// Proves RGB topologies with custom K mappings use the same document source policy.
/// # Panics
/// Panics if policy is incorrectly gated on CMYK output topology or bypasses cached input.
#[test]
fn black_policy_applies_to_custom_mapping_under_rgb_topology() {
    let mut history = history();
    let topology = history
        .document()
        .canonical_channel_topology(
            HalftoneChannelModel::Rgb,
            ChannelTopologyTemplate::document_base(),
        )
        .unwrap();
    history
        .apply(&DocumentCommand::ReplaceChannelTopology {
            model: HalftoneChannelModel::Rgb,
            topology,
        })
        .unwrap();
    history
        .apply(&DocumentCommand::SetModeledMappingField {
            channel_id: ChannelId(1),
            edit: ModeledMappingFieldEdit::Component(SourceMappingComponent::Black),
        })
        .unwrap();
    let mut cache = EvaluationProfileCache::default();
    let full = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    history
        .apply(&DocumentCommand::SetCmykBlackGeneration {
            base: history.document().cmyk_black_generation(),
            settings: CmykBlackGeneration {
                mode: CmykBlackGenerationMode::NeutralOnly,
                colored_shadow_amount: 1.0,
            },
        })
        .unwrap();
    let neutral = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    assert_eq!(
        neutral.diagnostics.aggregate.decoded_source,
        CacheDisposition::Hit
    );
    assert!(layer_alpha(&full.result, 0) > 0);
    assert_eq!(layer_alpha(&neutral.result, 0), 0);
}

/// Proves artwork-weighted families bind policy-aware source identity as well as realization.
/// # Panics
/// Panics if structural source consumers reuse a family from another ink separation.
#[test]
fn black_policy_invalidates_artwork_weighted_family_without_redecoding() {
    let mut history = history();
    PresetRegistry::bundled()
        .apply_to_document_base(&mut history, "source-weighted-dispersion-voronoi")
        .unwrap();
    let command = history
        .document()
        .set_document_density_field(DensityEditedField::Density, 4.0)
        .unwrap();
    history.apply(&command).unwrap();
    let mut cache = EvaluationProfileCache::default();
    evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    history
        .apply(&DocumentCommand::SetCmykBlackGeneration {
            base: history.document().cmyk_black_generation(),
            settings: CmykBlackGeneration {
                mode: CmykBlackGenerationMode::NeutralOnly,
                colored_shadow_amount: 1.0,
            },
        })
        .unwrap();
    let neutral = evaluate_profiled_cached_with_limits(
        request(&history),
        EvaluationLimits::default(),
        &mut cache,
    )
    .unwrap();
    assert_eq!(
        neutral.diagnostics.aggregate.decoded_source,
        CacheDisposition::Hit
    );
    assert_eq!(
        neutral.diagnostics.channels[3].family,
        CacheDisposition::Miss
    );
}
