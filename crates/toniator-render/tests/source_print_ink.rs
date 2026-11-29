//! Solid source-color print pixels share one original-mark sampling path across output consumers.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use toniator_domain::{
    CanvasSpec, ChannelId, ColorValue, HalftoneChannelModel, PatternMechanismId,
};
use toniator_geometry::{
    CanonicalFillRule, CanonicalMark, CanonicalPathMark, CurvePath, FamilySiteId,
    FamilySiteProvenance, PathClosure, Point2, SiteScope,
};
use toniator_render::*;

/// Builds one original rectangular or holed mark without Boolean-derived fragments.
/// # Panics
/// Panics if finite fixture vertices cease to form a canonical closed path.
fn mark(ordinal: usize, points: &[(f64, f64)]) -> CanonicalMark {
    CanonicalMark::ClosedPath(
        CanonicalPathMark::new(
            FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal,
            },
            CurvePath::polyline(
                points.iter().map(|&(x, y)| Point2::new(x, y)).collect(),
                PathClosure::Closed,
            )
            .unwrap(),
            SiteScope::Canvas,
            FamilySiteProvenance::Random {
                candidate_ordinal: ordinal,
                accepted_ordinal: ordinal,
                exclusion_neighbor_ordinal: None,
            },
            CanonicalFillRule::NonZero,
        )
        .unwrap(),
    )
}

/// Builds adjacent differently colored original marks whose shared boundary crosses pixel centers.
/// # Panics
/// Panics if source-colored paint or finite fixture canvas admission fails.
fn tiles() -> RenderScene {
    let marks = vec![
        mark(0, &[(0., 0.), (1.5, 0.), (1.5, 2.), (0., 2.)]),
        mark(1, &[(1.5, 0.), (3., 0.), (3., 2.), (1.5, 2.)]),
    ];
    RenderScene::new_modeled(
        CanvasSpec {
            width: 3.,
            height: 2.,
        },
        "source-print".into(),
        "tiles".into(),
        HalftoneChannelModel::SourceColorAlpha,
        vec![
            RenderLayer::new_source_color_geometry(
                ChannelId(1),
                true,
                1.,
                marks,
                vec![
                    ColorValue {
                        red: 1.,
                        green: 0.,
                        blue: 0.,
                        alpha: 1.,
                    },
                    ColorValue {
                        red: 0.,
                        green: 0.,
                        blue: 1.,
                        alpha: 1.,
                    },
                ],
            )
            .unwrap(),
        ],
    )
    .unwrap()
}

/// Decodes unchanged PNG RGBA bytes without a viewer background or color conversion.
/// # Panics
/// Panics if the bounded native PNG is malformed or not RGBA8.
fn decode(bytes: &[u8]) -> Vec<u8> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    pixels.truncate(frame.buffer_size());
    pixels
}

/// Requires all output/preview routes to choose authored opaque paint at a shared cell edge.
/// Exact AA options and band sizes do not introduce mixed colors, seams or new canonical geometry.
/// # Panics
/// Panics on failed output, lost progress/cancellation, changed scene or any pixel mismatch.
#[test]
fn source_tiles_use_solid_authored_paint_in_full_stream_and_preview() {
    let scene = tiles();
    let original = scene.clone();
    let expected = rasterize(&scene, RasterBackground::Transparent).unwrap();
    assert!(
        expected
            .pixels()
            .chunks_exact(4)
            .all(|p| p == [255, 0, 0, 255] || p == [0, 0, 255, 255])
    );
    for aa in [RasterAntialiasing::On, RasterAntialiasing::Off] {
        let full = rasterize_output(&scene, RasterBackground::Transparent, None, aa).unwrap();
        assert_eq!(full, expected);
        assert_eq!(
            raster_output_identity(&scene, RasterBackground::Transparent, None, aa),
            raster_output_identity(
                &scene,
                RasterBackground::Transparent,
                None,
                RasterAntialiasing::Off
            )
        );
        for rows in [1, 2, 7] {
            let mut bytes = Vec::new();
            let options = PngStreamOptions {
                antialiasing: aa,
                maximum_band_rows: rows,
                ..Default::default()
            };
            write_png_streaming(
                &scene,
                StreamingRasterTarget::new(3, 2).unwrap(),
                options,
                RasterizationLimits::default(),
                &mut bytes,
                &|| false,
                &|_, _| {},
            )
            .unwrap();
            assert_eq!(decode(&bytes), expected.pixels());
            let mut repeated = Vec::new();
            write_png_streaming(
                &scene,
                StreamingRasterTarget::new(3, 2).unwrap(),
                options,
                RasterizationLimits::default(),
                &mut repeated,
                &|| false,
                &|_, _| {},
            )
            .unwrap();
            assert_eq!(repeated, bytes);
        }
    }
    let progress = AtomicUsize::new(0);
    let preview = rasterize_preview_cancellable_with_progress(
        &scene,
        PreviewRasterTarget::new(3, 2).unwrap(),
        RasterizationLimits::default(),
        &|| false,
        &|done, total| {
            assert!(done <= total);
            progress.store(done, Ordering::Relaxed);
        },
    )
    .unwrap();
    assert_eq!(preview, expected);
    assert_eq!(progress.load(Ordering::Relaxed), 5);
    assert!(
        rasterize_preview_cancellable(
            &scene,
            PreviewRasterTarget::new(3, 2).unwrap(),
            RasterizationLimits::default(),
            &|| true
        )
        .is_err()
    );
    let mut root = preview_tiles::PreviewRoot::new(
        Arc::new(scene.clone()),
        1.,
        RasterBackground::Transparent,
        RasterizationLimits::default(),
        &|| false,
    )
    .unwrap();
    let region = preview_tiles::Region {
        x: 1,
        y: 0,
        width: 2,
        height: 2,
    };
    let proof = root.certify(region, &|| false).unwrap();
    let tile = root
        .snapshot(&proof)
        .unwrap()
        .paint(region, &proof, &|| false)
        .unwrap();
    let actual = tile.surface(&root, &proof).unwrap();
    let cropped: Vec<u8> = expected
        .pixels()
        .chunks_exact(12)
        .flat_map(|row| row[4..].iter().copied())
        .collect();
    assert_eq!(actual.pixels(), cropped);
    assert_eq!(root.facts().unwrap().consumed_boolean_operations, 0);
    let svg = write_svg(&scene).unwrap();
    assert_eq!(svg.matches("<path ").count(), 2);
    assert!(!svg.contains("feImage"));
    assert!(!svg.contains("fill-opacity=\"0."));
    assert_eq!(scene, original);
}

/// Requires true holes to stay clear and explicit backing to fill only those clear samples.
/// # Panics
/// Panics if nonzero hole winding, source paint or either explicit backing changes.
#[test]
fn source_ink_keeps_holes_and_applies_requested_backing_after_sampling() {
    let ring = mark(
        0,
        &[
            (0., 0.),
            (4., 0.),
            (4., 4.),
            (0., 4.),
            (0., 0.),
            (1., 1.),
            (1., 3.),
            (3., 3.),
            (3., 1.),
            (1., 1.),
            (0., 0.),
        ],
    );
    let scene = RenderScene::new_modeled(
        CanvasSpec {
            width: 4.,
            height: 4.,
        },
        "source-print".into(),
        "hole".into(),
        HalftoneChannelModel::SourceColorAlpha,
        vec![
            RenderLayer::new_source_color_geometry(
                ChannelId(1),
                true,
                1.,
                vec![ring],
                vec![ColorValue {
                    red: 1.,
                    green: 0.,
                    blue: 0.,
                    alpha: 1.,
                }],
            )
            .unwrap(),
        ],
    )
    .unwrap();
    let transparent = rasterize_output(
        &scene,
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap();
    assert_eq!(
        transparent
            .pixels()
            .chunks_exact(4)
            .filter(|p| p[3] == 0)
            .count(),
        4
    );
    assert!(
        transparent
            .pixels()
            .chunks_exact(4)
            .all(|p| p == [255, 0, 0, 255] || p == [0, 0, 0, 0])
    );
    for (backing, clear) in [
        (RasterBackground::OpaqueWhite, [255, 255, 255, 255]),
        (RasterBackground::OpaqueBlack, [0, 0, 0, 255]),
    ] {
        let actual = rasterize_output(&scene, backing, None, RasterAntialiasing::On).unwrap();
        for (before, after) in transparent
            .pixels()
            .chunks_exact(4)
            .zip(actual.pixels().chunks_exact(4))
        {
            assert_eq!(
                after,
                if before[3] == 0 {
                    clear.as_slice()
                } else {
                    before
                }
            );
        }
    }
}

/// Builds overlapping original Region outputs with explicit sampled alpha and stable paint indices.
/// # Panics
/// Panics if finite canonical Region geometry or validated renderer-owned paint fails admission.
fn region_scene(alphas: &[f64], opacity: f64) -> RenderScene {
    use toniator_domain::PatternOutputLayerId;
    use toniator_geometry::{
        CanonicalRegionProposal, CanonicalRegionSourceGroup, CanonicalRegionSourceId,
        build_canonical_regions,
    };
    let outputs = alphas
        .iter()
        .enumerate()
        .map(|(i, &alpha)| {
            let regions = build_canonical_regions(CanonicalRegionProposal {
                output_layer_id: PatternOutputLayerId(i as u64 + 1),
                source_groups: vec![CanonicalRegionSourceGroup {
                    source_id: CanonicalRegionSourceId::SiteOwners(vec![FamilySiteId {
                        mechanism_id: PatternMechanismId(1),
                        ordinal: i,
                    }]),
                    components: vec![
                        CurvePath::polyline(
                            vec![
                                Point2::new(0., 0.),
                                Point2::new(3., 0.),
                                Point2::new(3., 2.),
                                Point2::new(0., 2.),
                            ],
                            PathClosure::Closed,
                        )
                        .unwrap(),
                    ],
                }],
            })
            .unwrap();
            RenderOutputLayer::new(
                PatternOutputLayerId(i as u64 + 1),
                GeometryOutput::CanonicalRegions(regions),
                Some(vec![ColorValue {
                    red: if i == 0 { 1. } else { 0. },
                    green: 0.,
                    blue: if i == 0 { 0. } else { 1. },
                    alpha,
                }]),
            )
        })
        .collect();
    RenderScene::new_modeled(
        CanvasSpec {
            width: 3.,
            height: 2.,
        },
        "source-print".into(),
        "sampled-regions".into(),
        HalftoneChannelModel::SourceColorAlpha,
        vec![
            RenderLayer::new_outputs(
                ChannelId(8),
                true,
                ColorValue {
                    red: 0.,
                    green: 0.,
                    blue: 0.,
                    alpha: 1.,
                },
                opacity,
                outputs,
            )
            .unwrap(),
        ],
    )
    .unwrap()
}

/// Requires positive sampled Region alpha to become opaque and zero paint never to cover earlier ink.
/// # Panics
/// Panics if hard sampling, ordered overlap, hidden zero-alpha RGB or original editable SVG diverges.
#[test]
fn fractional_region_paint_resolves_to_opaque_ink_before_every_consumer() {
    for (alphas, expected) in [
        (&[0.0][..], [0, 0, 0, 0]),
        (&[0.2, 0.0][..], [255, 0, 0, 255]),
        (&[0.2, 0.6][..], [0, 0, 255, 255]),
        (&[0.0, 0.0001][..], [0, 0, 255, 255]),
    ] {
        let scene = region_scene(alphas, 1.0);
        assert_eq!(scene.layers()[0].opacity(), 1.0);
        let full = rasterize(&scene, RasterBackground::Transparent).unwrap();
        assert!(full.pixels().chunks_exact(4).all(|p| p == expected));
        let preview = rasterize_preview(&scene, PreviewRasterTarget::new(3, 2).unwrap()).unwrap();
        assert_eq!(preview, full);
        let mut png = Vec::new();
        write_png_streaming(
            &scene,
            StreamingRasterTarget::new(3, 2).unwrap(),
            PngStreamOptions::default(),
            RasterizationLimits::default(),
            &mut png,
            &|| false,
            &|_, _| {},
        )
        .unwrap();
        assert_eq!(decode(&png), full.pixels());
        let svg = write_svg(&scene).unwrap();
        assert!(svg.contains("shape-rendering=\"crispEdges\""));
        assert_eq!(
            svg.matches("<path ").count(),
            alphas.iter().filter(|a| **a > 0.).count()
        );
        assert!(!svg.contains("fill-opacity=\"0."));
        assert!(!svg.contains("feImage"));
    }
    let hidden = region_scene(&[1.0], 0.0);
    assert_eq!(hidden.layers()[0].opacity(), 0.0);
    assert!(
        rasterize(&hidden, RasterBackground::Transparent)
            .unwrap()
            .pixels()
            .chunks_exact(4)
            .all(|p| p[3] == 0)
    );
}

/// Applies global channel opacity once to a completed source plate even where original marks overlap.
/// # Panics
/// Panics if native/preview/retained/streamed output dilutes source RGB, builds overlap alpha,
/// changes optional preparation cutoff, or moves opacity from its editable SVG channel group.
#[test]
fn source_channel_opacity_scales_the_completed_plate_once() {
    for opacity in [0.0, 0.25, 0.5, 0.96, 1.0] {
        let scene = region_scene(&[0.2, 0.6], opacity);
        let alpha = (opacity * 255.0_f64).round() as u8;
        let expected = if alpha == 0 {
            [0, 0, 0, 0]
        } else {
            [0, 0, 255, alpha]
        };
        let native = rasterize(&scene, RasterBackground::Transparent).unwrap();
        assert!(
            native.pixels().chunks_exact(4).all(|p| p == expected),
            "opacity={opacity}"
        );
        assert_eq!(
            rasterize_preview(&scene, PreviewRasterTarget::new(3, 2).unwrap()).unwrap(),
            native
        );
        let mut root = preview_tiles::PreviewRoot::new(
            Arc::new(scene.clone()),
            1.,
            RasterBackground::Transparent,
            RasterizationLimits::default(),
            &|| false,
        )
        .unwrap();
        let region = preview_tiles::Region {
            x: 0,
            y: 0,
            width: 3,
            height: 2,
        };
        let proof = root.certify(region, &|| false).unwrap();
        let tile = root
            .snapshot(&proof)
            .unwrap()
            .paint(region, &proof, &|| false)
            .unwrap();
        assert_eq!(tile.surface(&root, &proof).unwrap(), &native);
        for binary_alpha in [false, true] {
            let mut bytes = Vec::new();
            write_png_streaming(
                &scene,
                StreamingRasterTarget::new(3, 2).unwrap(),
                PngStreamOptions {
                    binary_alpha,
                    ..Default::default()
                },
                RasterizationLimits::default(),
                &mut bytes,
                &|| false,
                &|_, _| {},
            )
            .unwrap();
            let prepared = if alpha < 128 {
                [0, 0, 0, 0]
            } else {
                [0, 0, 255, 255]
            };
            assert!(
                decode(&bytes)
                    .chunks_exact(4)
                    .all(|p| p == if binary_alpha { prepared } else { expected })
            );
        }
        let svg = write_svg(&scene).unwrap();
        assert!(svg.contains(&format!("<g id=\"channel-8\" opacity=\"{opacity}\">")));
        assert_eq!(svg.matches("fill-opacity=\"1\"").count(), 2);
        assert!(!svg.contains("<filter"));
        assert_eq!(scene.layers()[0].opacity(), opacity);
    }
}

/// Rejects invalid alpha/opacity domains before solid-ink normalization can hide invalid input.
/// # Panics
/// Panics if negative, excessive or nonfinite renderer paint becomes an admitted solid source scene.
#[test]
fn source_ink_normalization_never_admits_invalid_domains() {
    use toniator_domain::PatternOutputLayerId;
    let scene = region_scene(&[1.0], 1.0);
    let geometry = scene.layers()[0].outputs()[0].geometry.clone();
    for invalid in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
        let output = RenderOutputLayer::from_shared(
            PatternOutputLayerId(1),
            geometry.clone(),
            Some(Arc::new(vec![ColorValue {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: invalid,
            }])),
        );
        assert!(
            RenderLayer::new_outputs(
                ChannelId(8),
                true,
                ColorValue {
                    red: 0.,
                    green: 0.,
                    blue: 0.,
                    alpha: 1.
                },
                1.,
                vec![output]
            )
            .is_err()
        );
        let layer = RenderLayer::new_source_color_geometry(
            ChannelId(8),
            true,
            invalid,
            vec![mark(0, &[(0., 0.), (1., 0.), (1., 1.), (0., 1.)])],
            vec![ColorValue {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            }],
        );
        assert!(layer.is_err());
    }
}
