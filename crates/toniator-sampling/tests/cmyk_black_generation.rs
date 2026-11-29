//! Document black generation shares every mapped sampling boundary without changing source color.
use toniator_domain::{CanvasSpec, CmykBlackGeneration, CmykBlackGenerationMode};
use toniator_geometry::{CurvePath, PathClosure, Point2};
use toniator_sampling::{
    RegionSamplingLimits, SourceField, SourceMapping, SourceMappingComponent as Component,
    sample_region_area_average,
};

/// Builds a uniform RGBA field for exact separation and area-average witnesses.
/// # Panics
/// Panics if a small valid decoded frame is rejected.
fn field(rgba: [u8; 4]) -> SourceField {
    SourceField::from_straight_rgba8(2, 2, rgba.repeat(4)).unwrap()
}

/// Samples a validated uniform field with the ordinary canonical mapping.
/// # Panics
/// Panics if finite mapping fails validation or sampling.
fn sample(field: &SourceField, c: Component) -> f64 {
    field
        .sample_mapping_response(
            Point2::new(1.0, 1.0),
            &CanvasSpec {
                width: 2.0,
                height: 2.0,
            },
            SourceMapping::canonical(c),
        )
        .unwrap()
}

/// Proves full strength preserves exact output and lower strength rebalances CMY without RGB drift.
/// # Panics
/// Panics if K is not monotone, neutral black is reduced, or process transmittance changes color.
#[test]
fn rgb_policy_preserves_default_bits_and_reconstructs_neutral_and_colored_sources() {
    for rgba in [
        [12, 18, 40, 128],
        [80, 80, 79, 255],
        [40, 40, 40, 128],
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [0, 255, 255, 128],
        [23, 45, 67, 0],
    ] {
        let original = field(rgba);
        let alpha = f64::from(rgba[3]) / 255.0;
        let mut previous = -1.0;
        for amount in [0.0, 0.25, 0.5, 1.0] {
            let settings = CmykBlackGeneration {
                mode: CmykBlackGenerationMode::ColoredShadows,
                colored_shadow_amount: amount,
            };
            let adjusted = original
                .clone()
                .with_cmyk_black_generation(settings)
                .unwrap();
            let values = [
                Component::Cyan,
                Component::Magenta,
                Component::Yellow,
                Component::Black,
            ]
            .map(|c| sample(&adjusted, c));
            assert!(values[3] >= previous);
            previous = values[3];
            for c in [
                Component::Red,
                Component::Green,
                Component::Blue,
                Component::Luminance,
                Component::Alpha,
            ] {
                assert_eq!(sample(&original, c), sample(&adjusted, c));
            }
            assert_eq!(original.pixel(0, 0), adjusted.pixel(0, 0));
            let source = original
                .sample_source_color(
                    Point2::new(1.0, 1.0),
                    &CanvasSpec {
                        width: 2.0,
                        height: 2.0,
                    },
                    SourceMapping::canonical(Component::Alpha),
                )
                .unwrap();
            assert_eq!(
                source,
                adjusted
                    .sample_source_color(
                        Point2::new(1.0, 1.0),
                        &CanvasSpec {
                            width: 2.0,
                            height: 2.0
                        },
                        SourceMapping::canonical(Component::Alpha)
                    )
                    .unwrap()
            );
            if alpha > 0.0 {
                let black = values[3] / alpha;
                for (ink, byte) in values[..3].iter().zip(rgba[..3].iter()) {
                    let reconstructed = (1.0 - ink / alpha) * (1.0 - black);
                    assert!(
                        (reconstructed
                            - toniator_sampling::srgb_to_linear(f64::from(*byte) / 255.0))
                        .abs()
                            < 1e-12
                    );
                }
            }
            if amount == 1.0 {
                for c in [
                    Component::Cyan,
                    Component::Magenta,
                    Component::Yellow,
                    Component::Black,
                ] {
                    assert_eq!(
                        sample(&original, c).to_bits(),
                        sample(&adjusted, c).to_bits()
                    );
                }
            }
            if rgba[0] == rgba[1] && rgba[1] == rgba[2] {
                assert_eq!(sample(&original, Component::Black), values[3]);
            }
            assert_eq!(
                adjusted
                    .with_cmyk_black_generation(CmykBlackGeneration::default())
                    .unwrap(),
                original
            );
        }
    }
}

/// Proves nondefault policy reaches prepared, direct, density-weighted and literal area sampling.
/// # Panics
/// Panics if a consumer bypasses policy, mapping transformations or one-time alpha association.
#[test]
fn policy_mappings_weights_prepared_and_area_are_identical() {
    let original = field([12, 18, 40, 128]);
    let neutral = original
        .clone()
        .with_cmyk_black_generation(CmykBlackGeneration {
            mode: CmykBlackGenerationMode::NeutralOnly,
            colored_shadow_amount: 0.8,
        })
        .unwrap();
    assert_eq!(sample(&neutral, Component::Black), 0.0);
    assert!(sample(&original, Component::Black) > 0.4);
    let canvas = CanvasSpec {
        width: 2.0,
        height: 2.0,
    };
    let point = Point2::new(1.0, 1.0);
    let region = CurvePath::polyline(
        vec![
            Point2::new(0.0, 0.0),
            Point2::new(2.0, 0.0),
            Point2::new(2.0, 2.0),
            Point2::new(0.0, 2.0),
        ],
        PathClosure::Closed,
    )
    .unwrap();
    for c in [
        Component::Cyan,
        Component::Magenta,
        Component::Yellow,
        Component::Black,
    ] {
        let mapping = SourceMapping {
            gain: 0.7,
            bias: 0.1,
            inverted: true,
            ..SourceMapping::canonical(c)
        };
        let direct = neutral
            .sample_mapping_response(point, &canvas, mapping)
            .unwrap();
        for budget in [0, 1024] {
            assert_eq!(
                direct,
                neutral
                    .prepare_mapping_response(&canvas, mapping, budget, &|| false)
                    .unwrap()
                    .sample(point)
                    .unwrap()
            );
        }
        assert_eq!(
            direct,
            neutral
                .sample_density_weight(point, &canvas, mapping)
                .unwrap()
        );
        assert_eq!(
            direct,
            sample_region_area_average(
                &neutral,
                &region,
                &canvas,
                mapping,
                RegionSamplingLimits::default(),
                &|| false
            )
            .unwrap()
            .response
        );
    }
    assert_ne!(
        original.identity().decoded_pixel_hash,
        neutral.identity().decoded_pixel_hash
    );
}

/// Proves every exact neutral byte gray retains bit-identical zero CMY at every policy amount.
/// # Panics
/// Panics if rounding produces a tiny positive plate that could activate a minimum response.
#[test]
fn all_neutral_grays_preserve_exact_plates_across_modes_and_amounts() {
    for gray in 0..=255u8 {
        let original = field([gray, gray, gray, 255]);
        for mode in [
            CmykBlackGenerationMode::NeutralOnly,
            CmykBlackGenerationMode::ColoredShadows,
        ] {
            for amount in [0.0, 0.25, 0.5, 0.75, 1.0] {
                let adjusted = original
                    .clone()
                    .with_cmyk_black_generation(CmykBlackGeneration {
                        mode,
                        colored_shadow_amount: amount,
                    })
                    .unwrap();
                for c in [
                    Component::Cyan,
                    Component::Magenta,
                    Component::Yellow,
                    Component::Black,
                ] {
                    assert_eq!(
                        sample(&original, c).to_bits(),
                        sample(&adjusted, c).to_bits(),
                        "gray={gray} mode={mode:?} amount={amount} component={c:?}"
                    );
                }
            }
        }
    }
}
