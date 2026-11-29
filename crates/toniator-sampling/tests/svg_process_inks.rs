//! Authored process-paint source regressions independent of object IDs and output paint.
use toniator_domain::CanvasSpec;
use toniator_geometry::{CurvePath, PathClosure, Point2};
use toniator_sampling::{
    RegionSamplingLimits, SourceField, SourceFormatHint, SourceMapping,
    SourceMappingComponent as Component, decode_source, sample_region_area_average,
};

/// Decodes a bounded SVG whose process intent comes exclusively from its paints.
/// # Panics
/// Panics if the fixture cannot pass the production source decoder.
fn svg(body: &str) -> SourceField {
    decode_source(
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256">{body}</svg>"#)
            .as_bytes(),
        SourceFormatHint::Svg,
    )
    .unwrap()
}

/// Builds a canonical mapping without replacing its transformation authority.
fn mapping(component: Component) -> SourceMapping {
    SourceMapping::canonical(component)
}

/// Samples a source at its center through the public canonical mapping boundary.
/// # Panics
/// Panics if a finite supported source cannot be sampled.
fn sample(field: &SourceField, component: Component) -> f64 {
    field
        .sample_mapping_response(
            Point2::new(128.0, 128.0),
            &CanvasSpec {
                width: 256.0,
                height: 256.0,
            },
            mapping(component),
        )
        .unwrap()
}

/// Proves overlapping chromatic process objects do not manufacture a black object.
/// # Panics
/// Panics if process identity is lost by the flattened RGB separation.
#[test]
fn multiply_cmy_retains_three_authored_plates_and_independent_black() {
    let body = r##"<g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#00ffff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#ff00ff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#ffff00" opacity=".5"/></g>"##;
    let field = svg(body);
    for c in [Component::Cyan, Component::Magenta, Component::Yellow] {
        assert!((sample(&field, c) - 0.5).abs() < 0.008);
    }
    assert_eq!(sample(&field, Component::Black), 0.0);
    let black = svg(&format!(
        r##"{body}<g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#000000" opacity=".25"/></g>"##
    ));
    assert!((sample(&black, Component::Black) - 0.25).abs() < 0.008);
    for c in [Component::Cyan, Component::Magenta, Component::Yellow] {
        assert!((sample(&black, c) - sample(&field, c)).abs() < 0.008);
    }
}

/// Proves normal alpha paint knocks out prior plates while multiply retains them.
/// # Panics
/// Panics if source-over and multiply are conflated, or opacity is applied twice.
#[test]
fn normal_and_multiply_preserve_knockout_and_partial_ink() {
    for (blend, expected_cyan) in [("normal", 0.5), ("multiply", 1.0)] {
        let field = svg(&format!(
            r##"<rect width="256" height="256" fill="#00ffff"/><g style="mix-blend-mode:{blend}"><rect width="256" height="256" fill="#ff00ff" opacity=".5"/></g>"##
        ));
        assert!((sample(&field, Component::Cyan) - expected_cyan).abs() < 0.008);
        assert!((sample(&field, Component::Magenta) - 0.5).abs() < 0.008);
        assert_eq!(sample(&field, Component::Black), 0.0);
    }
    for (paint, c) in [
        ("#00ffff", Component::Cyan),
        ("#ff00ff", Component::Magenta),
        ("#ffff00", Component::Yellow),
        ("#000000", Component::Black),
    ] {
        let field = svg(&format!(
            r##"<rect width="256" height="256" fill="{paint}" opacity=".25"/>"##
        ));
        assert!((sample(&field, c) - 0.25).abs() < 0.008);
    }
}

/// Proves prepared, direct, placement-weight and area consumers share the same process fields.
/// # Panics
/// Panics if any mapping path re-separates flattened RGB or applies alpha twice.
#[test]
fn process_planes_feed_prepared_weights_and_area_with_mapping_transform() {
    let field = svg(
        r##"<g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#00ffff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#ff00ff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#ffff00" opacity=".5"/></g>"##,
    );
    let canvas = CanvasSpec {
        width: 256.0,
        height: 256.0,
    };
    let region = CurvePath::polyline(
        vec![
            Point2::new(1.0, 1.0),
            Point2::new(255.0, 1.0),
            Point2::new(255.0, 255.0),
            Point2::new(1.0, 255.0),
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
        for (gain, bias, inverted) in [(1.0, 0.0, false), (0.7, 0.1, true)] {
            let map = SourceMapping {
                gain,
                bias,
                inverted,
                ..mapping(c)
            };
            let direct = field
                .sample_mapping_response(Point2::new(128.0, 128.0), &canvas, map)
                .unwrap();
            let alpha = field.pixel(128, 128).unwrap().alpha;
            let expected = map.transform(if c == Component::Black {
                0.0
            } else {
                0.5 / alpha
            }) * alpha;
            assert!((direct - expected).abs() < 0.008);
            for budget in [0, usize::MAX] {
                assert_eq!(
                    direct,
                    field
                        .prepare_mapping_response(&canvas, map, budget, &|| false)
                        .unwrap()
                        .sample(Point2::new(128.0, 128.0))
                        .unwrap()
                );
            }
            assert_eq!(
                direct,
                field
                    .sample_density_weight(Point2::new(128.0, 128.0), &canvas, map)
                    .unwrap()
            );
            let area = sample_region_area_average(
                &field,
                &region,
                &canvas,
                map,
                RegionSamplingLimits::default(),
                &|| false,
            )
            .unwrap();
            assert!((area.response - direct).abs() < 1e-10);
        }
    }
}

/// Proves unsupported color content retains normalized RGB separation for the entire SVG.
/// # Panics
/// Panics if unidentifiable process intent changes the established source contract.
#[test]
fn unsupported_rgb_and_multicolor_gradients_keep_existing_separation() {
    for body in [
        r##"<rect width="256" height="256" fill="#778899"/>"##,
        r##"<defs><linearGradient id="a"><stop stop-color="#00ffff"/><stop offset="1" stop-color="#ff00ff"/></linearGradient></defs><rect width="256" height="256" fill="url(#a)"/>"##,
    ] {
        let field = svg(body);
        let rgba = (0..256)
            .flat_map(|y| {
                (0..256).flat_map({
                    let field = &field;
                    move |x| {
                        let p = field.pixel(x, y).unwrap();
                        [p.red, p.green, p.blue, p.alpha].map(|v| (v * 255.0).round() as u8)
                    }
                })
            })
            .collect();
        let fallback = SourceField::from_straight_rgba8(256, 256, rgba).unwrap();
        for c in [
            Component::Cyan,
            Component::Magenta,
            Component::Yellow,
            Component::Black,
            Component::Red,
            Component::Green,
            Component::Blue,
        ] {
            assert!((sample(&field, c) - sample(&fallback, c)).abs() < 1e-14);
        }
    }
}

/// Proves resolved aliases, transforms, alpha gradients, fill/stroke and nested isolation survive.
/// # Panics
/// Panics if authored process fields change resvg RGBA, inject K or lose transformed ink.
#[test]
fn resolved_gradients_transforms_strokes_and_isolation_keep_raw_rgba() {
    let body = r##"<defs><linearGradient id="base"><stop stop-color="#00ffff" stop-opacity="1"/><stop offset="1" stop-color="#00ffff" stop-opacity="0"/></linearGradient><linearGradient id="alias" href="#base"/></defs><g transform="translate(8 16) rotate(12 100 100)"><g style="isolation:isolate;mix-blend-mode:multiply" opacity=".7"><rect width="200" height="200" fill="url(#alias)" stroke="#ff00ff" stroke-width="12"/><g style="mix-blend-mode:normal"><circle cx="120" cy="100" r="40" fill="#ffff00" opacity=".4"/></g></g></g>"##;
    let field = svg(body);
    let input =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256">{body}</svg>"#);
    let tree = resvg::usvg::Tree::from_str(&input, &resvg::usvg::Options::default()).unwrap();
    let mut pixels = resvg::tiny_skia::Pixmap::new(256, 256).unwrap();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixels.as_mut(),
    );
    for y in 0..256 {
        for x in 0..256 {
            let expected = pixels.pixel(x, y).unwrap();
            let alpha = f64::from(expected.alpha()) / 255.0;
            let original = field.pixel(x, y).unwrap();
            assert_eq!(original.alpha, alpha);
            for (value, byte) in [
                (original.red, expected.red()),
                (original.green, expected.green()),
                (original.blue, expected.blue()),
            ] {
                assert_eq!(
                    value,
                    if alpha == 0.0 {
                        0.0
                    } else {
                        (f64::from(byte) / 255.0 / alpha).clamp(0.0, 1.0)
                    }
                );
            }
            let point = Point2::new(f64::from(x) * 256.0 / 255.0, f64::from(y) * 256.0 / 255.0);
            assert_eq!(
                field
                    .sample_mapping_response(
                        point,
                        &CanvasSpec {
                            width: 256.0,
                            height: 256.0
                        },
                        mapping(Component::Black)
                    )
                    .unwrap(),
                0.0
            );
        }
    }
    assert!(sample(&field, Component::Cyan) > 0.01);
    assert!(sample(&field, Component::Yellow) > 0.01);
}

/// Proves black normal paint knocks out chromatic plates while multiply retains their identity.
/// # Panics
/// Panics if hidden chromatic coverage is re-inferred from visually identical black RGB.
#[test]
fn black_knockout_and_multiply_have_distinct_plate_identities() {
    let normal = svg(
        r##"<rect width="256" height="256" fill="#00ffff"/><rect width="256" height="256" fill="#000000"/>"##,
    );
    let multiply = svg(
        r##"<rect width="256" height="256" fill="#00ffff"/><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#000000"/></g>"##,
    );
    assert_eq!(normal.pixel(128, 128), multiply.pixel(128, 128));
    assert_ne!(
        normal.identity().decoded_pixel_hash,
        multiply.identity().decoded_pixel_hash
    );
    assert_eq!(sample(&normal, Component::Cyan), 0.0);
    assert_eq!(sample(&multiply, Component::Cyan), 1.0);
    for field in [&normal, &multiply] {
        assert_eq!(sample(field, Component::Black), 1.0);
    }
}

/// Proves active reduced-frame previews retain process fields, timing, cancellation and identity.
/// # Panics
/// Panics if the 128px preview re-separates RGB or aliases equal RGBA with different plates.
#[test]
fn reduced_frame_retains_process_fields_and_distinguishes_equal_rgb() {
    use std::sync::Arc;
    use toniator_domain::RationalTime;
    use toniator_sampling::{FrameSource, StillImageSource, reduced_preview_frame};
    let mut frames = Vec::new();
    for blend in ["normal", "multiply"] {
        let input = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256"><rect width="256" height="256" fill="#00ffff"/><g style="mix-blend-mode:{blend}"><rect width="256" height="256" fill="#000000"/></g></svg>"##
        );
        let mut source =
            StillImageSource::new(Arc::<[u8]>::from(input.into_bytes()), SourceFormatHint::Svg)
                .unwrap();
        let frame = source.frame_at(RationalTime::default(), &|| false).unwrap();
        assert_eq!(
            reduced_preview_frame(&frame, 256, &|| false).unwrap(),
            frame
        );
        assert!(reduced_preview_frame(&frame, 128, &|| true).is_err());
        let reduced = reduced_preview_frame(&frame, 128, &|| false).unwrap();
        assert_eq!(
            (
                reduced.field.identity().width,
                reduced.field.identity().height
            ),
            (128, 128)
        );
        assert_eq!(frame.index, reduced.index);
        assert_eq!(frame.normalized_time, reduced.normalized_time);
        assert_eq!(
            sample(&reduced.field, Component::Cyan),
            if blend == "multiply" { 1.0 } else { 0.0 }
        );
        assert_eq!(sample(&reduced.field, Component::Black), 1.0);
        frames.push(reduced);
    }
    assert_eq!(frames[0].field.pixel(64, 64), frames[1].field.pixel(64, 64));
    assert_ne!(
        frames[0].identity.decoded_pixel_hash,
        frames[1].identity.decoded_pixel_hash
    );
    assert_ne!(
        frames[0].field.identity().decoded_pixel_hash,
        frames[1].field.identity().decoded_pixel_hash
    );
}

/// Proves mixed unsupported content selects RGB separation for the complete source.
/// # Panics
/// Panics if a valid unsupported effect changes the ordinary separation contract or is rejected.
#[test]
fn unsupported_effects_and_rgb_paints_fall_back_as_one_source() {
    for content in [
        r##"<rect width="256" height="256" fill="#778899"/><g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#00ffff"/></g>"##,
        r##"<g style="mix-blend-mode:screen"><rect width="256" height="256" fill="#00ffff"/></g>"##,
        r##"<defs><filter id="blur"><feGaussianBlur stdDeviation="2"/></filter></defs><rect width="256" height="256" fill="#00ffff" filter="url(#blur)"/>"##,
        r##"<defs><mask id="mask"><rect width="256" height="256" fill="#888888"/></mask></defs><rect width="256" height="256" fill="#00ffff" mask="url(#mask)"/>"##,
    ] {
        let field = svg(content);
        let canvas = CanvasSpec {
            width: 256.0,
            height: 256.0,
        };
        let point = Point2::new(128.0 * 256.0 / 255.0, 128.0 * 256.0 / 255.0);
        let pixel = field.pixel(128, 128).unwrap();
        for c in [
            Component::Cyan,
            Component::Magenta,
            Component::Yellow,
            Component::Black,
        ] {
            let expected = toniator_sampling::mapping_component_value(pixel, c) * pixel.alpha;
            assert!(
                (field
                    .sample_mapping_response(point, &canvas, mapping(c))
                    .unwrap()
                    - expected)
                    .abs()
                    < 1e-14
            );
        }
    }
}

/// Proves huge/tiny resolved coordinates retain hidden process geometry beyond serializer limits.
/// # Panics
/// Panics if lossy canonical numeric serialization shrinks visible or black-hidden cyan geometry.
#[test]
fn exact_numeric_serialization_preserves_tiny_viewports_and_black_hidden_geometry() {
    for (root, body) in [
        (
            r#"width="100" height="100" viewBox="0 0 0.000000001 0.000000001""#,
            r##"<rect width="0.000000001" height="0.000000001" fill="#00ffff"/>"##,
        ),
        (
            r#"width="100" height="100""#,
            r##"<rect width="100" height="100" fill="#ffffff"/><g transform="scale(10000000000)"><rect width="0.00000001" height="0.00000001" fill="#00ffff"/></g>"##,
        ),
        (
            r#"width="100" height="100""#,
            r##"<rect width="100" height="100" fill="#ffffff"/><g transform="scale(10000000000)"><rect width="0.00000001" height="0.00000001" fill="#00ffff"/></g><g style="mix-blend-mode:multiply"><rect width="100" height="100" fill="#000000"/></g>"##,
        ),
    ] {
        let text = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {root}>{body}</svg>"#);
        let field = decode_source(text.as_bytes(), SourceFormatHint::Svg).unwrap();
        let canvas = CanvasSpec {
            width: 100.0,
            height: 100.0,
        };
        for point in [
            Point2::new(1.0, 1.0),
            Point2::new(50.0, 50.0),
            Point2::new(99.0, 99.0),
        ] {
            assert_eq!(
                field
                    .sample_mapping_response(point, &canvas, mapping(Component::Cyan))
                    .unwrap(),
                1.0
            );
        }
        let tree = resvg::usvg::Tree::from_str(&text, &resvg::usvg::Options::default()).unwrap();
        let mut pixels = resvg::tiny_skia::Pixmap::new(100, 100).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::default(),
            &mut pixels.as_mut(),
        );
        use sha2::Digest;
        assert_ne!(
            field.identity().decoded_pixel_hash,
            format!("sha256:{:x}", sha2::Sha256::digest(pixels.data()))
        );
    }
}

/// Proves plate fields preserve white knockout, odd dash patterns and stroke-before-fill ordering.
/// # Panics
/// Panics if the certified writer changes stroke geometry or white paint loses knockout behavior.
#[test]
fn white_knockout_odd_dashes_and_stroke_order_preserve_process_paint() {
    let field = svg(
        r##"<rect width="256" height="256" fill="#00ffff"/><path d="M 30 128 L 226 128" fill="none" stroke="#ff00ff" stroke-width="40" stroke-dasharray="19 7 11" stroke-dashoffset="3" stroke-linecap="round"/><rect x="80" y="80" width="96" height="96" fill="#ffffff" stroke="#000000" stroke-width="30" paint-order="stroke fill"/>"##,
    );
    assert_eq!(sample(&field, Component::Cyan), 0.0);
    assert_eq!(sample(&field, Component::Magenta), 0.0);
    assert_eq!(sample(&field, Component::Yellow), 0.0);
    assert_eq!(sample(&field, Component::Black), 0.0);
    let canvas = CanvasSpec {
        width: 256.0,
        height: 256.0,
    };
    assert!(
        field
            .sample_mapping_response(Point2::new(70.0, 128.0), &canvas, mapping(Component::Black))
            .unwrap()
            > 0.9
    );
}

/// Proves supported SVG2 radial inner radius survives canonicalization even behind opaque K.
/// # Panics
/// Panics if omitted fr changes authored ink while an opaque backdrop masks alpha differences.
#[test]
fn radial_inner_radius_preserves_opacity_coverage_with_white_and_black_backdrops() {
    let body = r##"<defs><radialGradient id="radial" gradientUnits="userSpaceOnUse" cx="128" cy="128" fx="128" fy="128" r="100" fr="40"><stop stop-color="#00ffff" stop-opacity="1"/><stop offset="1" stop-color="#00ffff" stop-opacity="0"/></radialGradient></defs><rect width="256" height="256" fill="#ffffff"/><rect width="256" height="256" fill="url(#radial)"/>"##;
    let original = svg(body);
    let hidden = svg(&format!(
        r##"{body}<g style="mix-blend-mode:multiply"><rect width="256" height="256" fill="#000000"/></g>"##
    ));
    let canvas = CanvasSpec {
        width: 256.0,
        height: 256.0,
    };
    for x in [50, 80, 100, 128, 160, 190, 220] {
        let point = Point2::new(f64::from(x) * 256.0 / 255.0, 128.0 * 256.0 / 255.0);
        let expected = 1.0 - original.pixel(x, 128).unwrap().red;
        for field in [&original, &hidden] {
            assert!(
                (field
                    .sample_mapping_response(point, &canvas, mapping(Component::Cyan))
                    .unwrap()
                    - expected)
                    .abs()
                    < 1e-12
            );
        }
    }
}

/// Proves unrelated RGB content cannot turn a known three-plate overlap into generated K.
/// # Panics
/// Panics if mixed artwork loses known plate values or ignores the selected fallback policy.
#[test]
fn mixed_svg_keeps_known_process_coverage_and_applies_policy_only_where_uncertain() {
    use toniator_domain::{CmykBlackGeneration, CmykBlackGenerationMode};
    let field = svg(
        r##"<g style="mix-blend-mode:multiply"><rect width="200" height="256" fill="#00ffff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="200" height="256" fill="#ff00ff" opacity=".5"/></g><g style="mix-blend-mode:multiply"><rect width="200" height="256" fill="#ffff00" opacity=".5"/></g><rect x="220" width="36" height="256" fill="#102040"/>"##,
    );
    let neutral = field
        .clone()
        .with_cmyk_black_generation(CmykBlackGeneration {
            mode: CmykBlackGenerationMode::NeutralOnly,
            colored_shadow_amount: 0.2,
        })
        .unwrap();
    for source in [&field, &neutral] {
        assert_eq!(sample(source, Component::Black), 0.0);
        for c in [Component::Cyan, Component::Magenta, Component::Yellow] {
            assert!((sample(source, c) - 0.5).abs() < 0.008);
        }
    }
    let point = Point2::new(240.0, 128.0);
    let canvas = CanvasSpec {
        width: 256.0,
        height: 256.0,
    };
    assert!(
        field
            .sample_mapping_response(point, &canvas, mapping(Component::Black))
            .unwrap()
            > 0.9
    );
    assert_eq!(
        neutral
            .sample_mapping_response(point, &canvas, mapping(Component::Black))
            .unwrap(),
        0.0
    );
    let replaced = svg(
        r##"<rect width="256" height="256" fill="#102040"/><rect width="256" height="256" fill="#00ffff"/>"##,
    );
    assert_eq!(sample(&replaced, Component::Cyan), 1.0);
    assert_eq!(sample(&replaced, Component::Black), 0.0);
    let partial = svg(
        r##"<rect width="256" height="256" fill="#102040"/><rect width="256" height="256" fill="#00ffff" opacity=".5"/>"##,
    );
    let pixel = partial.pixel(128, 128).unwrap();
    assert!(
        (sample(&partial, Component::Black)
            - toniator_sampling::mapping_component_value(pixel, Component::Black))
        .abs()
            < 1e-12
    );
}

/// Proves one uncertain source pixel survives reduction and configured policy stays attached.
/// # Panics
/// Panics if averaging turns uncertainty into certainty or resets a nondefault sampling view.
#[test]
fn reduced_frame_conservatively_retains_sparse_uncertainty_and_policy() {
    use std::sync::Arc;
    use toniator_domain::{CmykBlackGeneration, CmykBlackGenerationMode, RationalTime};
    use toniator_sampling::{FrameSource, StillImageSource, reduced_preview_frame};
    let input = r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256"><rect width="256" height="256" fill="#00ffff"/><rect width="1" height="1" fill="#102040"/></svg>"##;
    let mut source =
        StillImageSource::new(Arc::<[u8]>::from(input.as_bytes()), SourceFormatHint::Svg).unwrap();
    let mut frame = source.frame_at(RationalTime::default(), &|| false).unwrap();
    let reduced = reduced_preview_frame(&frame, 128, &|| false).unwrap();
    let canvas = CanvasSpec {
        width: 128.0,
        height: 128.0,
    };
    let point = Point2::new(0.0, 0.0);
    let actual = reduced
        .field
        .sample_mapping_response(point, &canvas, mapping(Component::Black))
        .unwrap();
    assert!(actual > 0.0);
    assert_eq!(
        actual,
        toniator_sampling::mapping_component_value(
            reduced.field.pixel(0, 0).unwrap(),
            Component::Black
        )
    );
    let settings = CmykBlackGeneration {
        mode: CmykBlackGenerationMode::NeutralOnly,
        colored_shadow_amount: 0.6,
    };
    frame.field = Arc::new(
        frame
            .field
            .as_ref()
            .clone()
            .with_cmyk_black_generation(settings)
            .unwrap(),
    );
    let neutral = reduced_preview_frame(&frame, 128, &|| false).unwrap();
    assert_eq!(
        neutral
            .field
            .sample_mapping_response(point, &canvas, mapping(Component::Black))
            .unwrap(),
        0.0
    );
    assert_ne!(
        neutral.identity.decoded_pixel_hash,
        reduced.identity.decoded_pixel_hash
    );
}
