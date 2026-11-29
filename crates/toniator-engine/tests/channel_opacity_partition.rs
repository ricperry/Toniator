//! Adaptive cell coverage survives canonical evaluation, rotation and presentation-cache reuse.

use std::sync::Arc;
use toniator_domain::*;
use toniator_engine::*;
use toniator_patterns::PresetRegistry;
use toniator_render::{RasterAntialiasing, RasterBackground, RenderScene, rasterize_output};

/// Builds a bounded current Adaptive Shape Marks history using the immutable raster baseline.
/// Calibration comes from the ordinary bundled preset; rotation is a normal channel command.
/// # Panics
/// Panics if the preset, fixed source identifier, density or supported rotation is rejected.
fn history(rotation: f64) -> DocumentHistory {
    let document = Document::new_default_document(
        CanvasSpec {
            width: 48.0,
            height: 32.0,
        },
        SourceReference::Assigned(SourceReferenceId::new("opacity-partition").unwrap()),
    )
    .unwrap();
    let mut history = DocumentHistory::new(DocumentSession::new(document).unwrap());
    PresetRegistry::bundled()
        .apply_to_document_base(&mut history, "adaptive-shape-marks")
        .unwrap();
    let command = history
        .document()
        .set_document_density_field(DensityEditedField::Density, 24.0)
        .unwrap();
    history.apply(&command).unwrap();
    let command = history
        .document()
        .set_channel_pattern_rotation_for_effective(ChannelId(1), rotation)
        .unwrap();
    history.apply(&command).unwrap();
    history
}

/// Captures the current history while sharing the exact immutable source bytes.
/// # Panics
/// Panics if the trusted source or fixed one-pixel scene consumer fails admission.
fn request(history: &DocumentHistory) -> EvaluationRequest {
    EvaluationRequest::new(
        history.session().document_evaluation_snapshot(),
        ResolvedSource::new(
            SourceReferenceId::new("opacity-partition").unwrap(),
            include_bytes!("../../../assets/raster-sample.png").as_slice(),
            SourceFormatHint::Png,
        )
        .unwrap(),
    )
    .for_scene()
    .unwrap()
}

/// Requires mixed adaptive cells to retain one coverage field through a channel-opacity cache hit.
/// Rotated cells use their producer invariant rather than overlapping axis-aligned bounding boxes.
/// # Panics
/// Panics on evaluation failure, lost geometry reuse, changed coverage, or split SVG serialization.
#[test]
fn adaptive_partition_survives_rotation_and_opacity_cache_reuse() {
    for rotation in [0.0, 23.0] {
        let mut history = history(rotation);
        let mut cache = EvaluationProfileCache::default();
        let full = evaluate_profiled_cached_with_limits(
            request(&history),
            EvaluationLimits::default(),
            &mut cache,
        )
        .unwrap();
        history
            .apply(&DocumentCommand::SetOpacity {
                channel_id: ChannelId(1),
                opacity: 0.5,
            })
            .unwrap();
        let half = evaluate_profiled_cached_with_limits(
            request(&history),
            EvaluationLimits::default(),
            &mut cache,
        )
        .unwrap();
        assert_eq!(
            half.diagnostics.channels[0].realization,
            CacheDisposition::Hit
        );
        assert!(Arc::ptr_eq(
            &full.result.scene().layers()[0].outputs()[0].geometry,
            &half.result.scene().layers()[0].outputs()[0].geometry,
        ));
        let single = |result: &EvaluationResult| {
            RenderScene::new_modeled(
                result.scene().canvas().clone(),
                "partition".into(),
                "shared-marks".into(),
                HalftoneChannelModel::Rgb,
                vec![result.scene().layers()[0].clone()],
            )
            .unwrap()
        };
        let full_scene = single(&full.result);
        let half_scene = single(&half.result);
        let full_pixels = rasterize_output(
            &full_scene,
            RasterBackground::Transparent,
            None,
            RasterAntialiasing::On,
        )
        .unwrap();
        let half_pixels = rasterize_output(
            &half_scene,
            RasterBackground::Transparent,
            None,
            RasterAntialiasing::On,
        )
        .unwrap();
        for (full, half) in full_pixels
            .pixels()
            .chunks_exact(4)
            .zip(half_pixels.pixels().chunks_exact(4))
        {
            assert!(
                (i16::from(half[3]) - (f64::from(full[3]) * 0.5).round() as i16).abs() <= 1,
                "rotation={rotation}"
            );
        }
        let svg = write_svg(&half_scene).unwrap();
        assert_eq!(svg.matches("<path ").count(), 1);
        assert!(svg.contains("id=\"channel-1\" opacity=\"0.5\""));
    }
}
