//! Channel-opacity coverage witnesses without source sampling or geometry regeneration.

use toniator_domain::{
    CanvasSpec, ChannelId, ColorValue, HalftoneChannelModel, PatternMechanismId,
    PatternOutputLayerId,
};
use toniator_geometry::{
    CanonicalFillRule, CanonicalMark, CanonicalMarkPaintPartition, CanonicalPathMark, CurvePath,
    FamilySiteId, FamilySiteProvenance, PathClosure, Point2, SiteScope,
};
use toniator_render::{
    GeometryOutput, OutputRasterTarget, PngStreamOptions, PreviewRasterTarget, RasterAntialiasing,
    RasterBackground, RasterizationLimits, RenderLayer, RenderOutputLayer, RenderScene,
    StreamingRasterTarget, rasterize_output, rasterize_preview, write_png_streaming, write_svg,
};

/// Builds an exact rectangular mark with stable renderer-only provenance.
/// # Panics
/// Panics if this finite closed rectangle fails canonical construction.
fn rectangle(ordinal: usize, left: f64, right: f64) -> CanonicalMark {
    CanonicalMark::ClosedPath(
        CanonicalPathMark::new(
            FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal,
            },
            CurvePath::polyline(
                vec![
                    Point2::new(left, 0.0),
                    Point2::new(right, 0.0),
                    Point2::new(right, 2.0),
                    Point2::new(left, 2.0),
                ],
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

/// Builds authored black marks on a CMYK scene without modifying their geometry.
/// # Panics
/// Panics on fixture admission or raster diagnostics.
fn scene(
    marks: Vec<CanonicalMark>,
    opacity: f64,
    partition: CanonicalMarkPaintPartition,
) -> RenderScene {
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        ColorValue {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        },
        opacity,
        vec![
            RenderOutputLayer::new(
                PatternOutputLayerId(1),
                GeometryOutput::CanonicalMarks(marks),
                None,
            )
            .with_mark_paint_partition(partition),
        ],
    )
    .unwrap();
    RenderScene::new_modeled(
        CanvasSpec {
            width: 3.0,
            height: 2.0,
        },
        "channel-opacity-fixture".into(),
        "exact-rectangles".into(),
        HalftoneChannelModel::Cmyk,
        vec![layer],
    )
    .unwrap()
}

/// Builds a uniform translucent paint fixture independently of the channel slider.
/// # Panics
/// Panics if the explicit authored paint fails scene admission.
fn paint_scene(
    marks: Vec<CanonicalMark>,
    paint_alpha: f64,
    partition: CanonicalMarkPaintPartition,
) -> RenderScene {
    let original = scene(marks, 1.0, partition);
    let mut color = original.layers()[0].color().clone();
    color.alpha = paint_alpha;
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        color,
        1.0,
        original.layers()[0].outputs().to_vec(),
    )
    .unwrap();
    RenderScene::new_modeled(
        original.canvas().clone(),
        "paint-alpha".into(),
        "depth".into(),
        HalftoneChannelModel::Cmyk,
        vec![layer],
    )
    .unwrap()
}

/// Renders native paint-alpha coverage independently of channel opacity.
/// # Panics
/// Panics if the finite fixture fails raster admission or composition.
fn paint_pixels(
    marks: Vec<CanonicalMark>,
    paint_alpha: f64,
    partition: CanonicalMarkPaintPartition,
) -> Vec<u8> {
    rasterize_output(
        &paint_scene(marks, paint_alpha, partition),
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap()
    .pixels()
    .to_vec()
}

/// Renders one tiny fixture at native dimensions with a transparent backing.
/// # Panics
/// Panics if the finite fixture fails raster admission or composition.
fn pixels(
    marks: Vec<CanonicalMark>,
    opacity: f64,
    partition: CanonicalMarkPaintPartition,
) -> Vec<u8> {
    rasterize_output(
        &scene(marks, opacity, partition),
        RasterBackground::Transparent,
        Some(OutputRasterTarget::new(3, 2).unwrap()),
        RasterAntialiasing::On,
    )
    .unwrap()
    .pixels()
    .to_vec()
}

/// Requires a subpixel shared tile edge to retain the same opacity as either tile interior.
/// # Panics
/// Panics if changing channel opacity introduces an artificial coverage seam.
#[test]
fn channel_opacity_preserves_adjacent_tile_coverage() {
    for opacity in [1.0, 0.75, 0.5, 0.25] {
        let tiled = pixels(
            vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)],
            opacity,
            CanonicalMarkPaintPartition::DisjointCells,
        );
        let whole = pixels(
            vec![rectangle(0, 0.0, 3.0)],
            opacity,
            CanonicalMarkPaintPartition::DisjointCells,
        );
        assert_eq!(tiled, whole, "adjacent tiles at opacity {opacity}");
    }
}

/// Requires channel opacity to scale completed opaque overlapping marks exactly once.
/// # Panics
/// Panics if the channel slider is incorrectly multiplied into each local paint.
#[test]
fn channel_opacity_scales_completed_overlap_once() {
    let rgba = pixels(
        vec![rectangle(0, 0.0, 3.0), rectangle(1, 0.0, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    assert!(rgba.chunks_exact(4).all(|pixel| pixel == [0, 0, 0, 128]));
}

/// Requires fitted/retained preview, full PNG, streaming bands and SVG to share one partition.
/// SVG retains one editable compound for disjoint cells and collapses equal depth intervals analytically.
/// # Panics
/// Panics if a consumer changes alpha coverage, paint order, or SVG compound admission.
#[test]
fn disjoint_partition_is_shared_by_preview_streaming_and_svg() {
    let tiled = scene(
        vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::DisjointCells,
    );
    let native = pixels(
        vec![rectangle(0, 0.0, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::DisjointCells,
    );
    let preview = rasterize_preview(&tiled, PreviewRasterTarget::new(3, 2).unwrap()).unwrap();
    assert_eq!(preview.pixels(), native);
    let mut root = toniator_render::preview_tiles::PreviewRoot::new(
        std::sync::Arc::new(tiled.clone()),
        1.0,
        RasterBackground::Transparent,
        RasterizationLimits::default(),
        &|| false,
    )
    .unwrap();
    let region = toniator_render::preview_tiles::Region {
        x: 0,
        y: 0,
        width: 3,
        height: 2,
    };
    let certificate = root.certify(region, &|| false).unwrap();
    let snapshot = root.snapshot(&certificate).unwrap();
    let tile = snapshot.paint(region, &certificate, &|| false).unwrap();
    assert_eq!(tile.surface(&root, &certificate).unwrap().pixels(), native);
    for maximum_band_rows in [1, 2] {
        let mut png = Vec::new();
        write_png_streaming(
            &tiled,
            StreamingRasterTarget::new(3, 2).unwrap(),
            PngStreamOptions {
                maximum_band_rows,
                ..PngStreamOptions::default()
            },
            RasterizationLimits::default(),
            &mut png,
            &|| false,
            &|_, _| {},
        )
        .unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut rgba).unwrap();
        assert_eq!(&rgba[..frame.buffer_size()], native);
    }
    let svg = write_svg(&tiled).unwrap();
    assert!(svg.contains("id=\"channel-4\" opacity=\"0.5\""));
    assert_eq!(svg.matches("<path ").count(), 1);
    assert!(svg.contains("channel-4-opaque-join-0"));
    let overlap = scene(
        vec![rectangle(0, 0.0, 3.0), rectangle(1, 0.0, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    let svg = write_svg(&overlap).unwrap();
    assert_eq!(svg.matches("<path ").count(), 1);
    assert!(svg.contains("id=\"channel-4\" opacity=\"0.5\""));
    assert!(svg.contains("opaque-join"));
}

/// Requires geometry replacement to discard a producer declaration and preserve real overlap.
/// The scene identity also separates an ordered output from identical declared cell geometry.
/// # Panics
/// Panics if a stale declaration groups replacement geometry or aliases ordered scene identity.
#[test]
fn partition_attachment_rejects_replaced_geometry() {
    use std::sync::Arc;
    let original = scene(
        vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::DisjointCells,
    );
    let ordered = scene(
        vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    assert_ne!(original.identity(), ordered.identity());
    let mut output = original.layers()[0].outputs()[0].clone();
    output.geometry = Arc::new(GeometryOutput::CanonicalMarks(vec![
        rectangle(0, 0.0, 3.0),
        rectangle(1, 0.0, 3.0),
    ]));
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        ColorValue {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        },
        0.5,
        vec![output],
    )
    .unwrap();
    let replacement = RenderScene::new_modeled(
        CanvasSpec {
            width: 3.0,
            height: 2.0,
        },
        "replacement".into(),
        "overlap".into(),
        HalftoneChannelModel::Cmyk,
        vec![layer],
    )
    .unwrap();
    let rgba = rasterize_output(
        &replacement,
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap();
    assert!(rgba.pixels().chunks_exact(4).all(|pixel| pixel[3] == 128));
    assert!(write_svg(&replacement).unwrap().contains("opaque-join"));
}

/// Integrates uniform translucent source paint with geometric coverage before pixel composition.
/// Source alpha participates in analytic depth weights and does not introduce a false shared edge.
/// # Panics
/// Panics if source alpha is grouped or SVG drops the ordinary primitive paint sequence.
#[test]
fn uniform_translucent_source_paint_retains_shared_edge_coverage() {
    let output = RenderOutputLayer::new(
        PatternOutputLayerId(1),
        GeometryOutput::CanonicalMarks(vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)]),
        None,
    )
    .with_mark_paint_partition(CanonicalMarkPaintPartition::DisjointCells);
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        ColorValue {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.5,
        },
        1.0,
        vec![output],
    )
    .unwrap();
    let scene = RenderScene::new_modeled(
        CanvasSpec {
            width: 3.0,
            height: 2.0,
        },
        "source-alpha".into(),
        "cells".into(),
        HalftoneChannelModel::Cmyk,
        vec![layer],
    )
    .unwrap();
    let pixels = rasterize_output(
        &scene,
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap();
    assert_eq!(pixels.pixels()[3], 128);
    assert_eq!(pixels.pixels()[7], 128);
    assert!(!write_svg(&scene).unwrap().contains("opaque-join"));
}

/// Measures a uniform ink field before applying pixel coverage, without producer metadata.
/// # Panics
/// Panics if a shared edge loses opacity or a genuine fractional overlap loses its buildup.
#[test]
fn ordinary_uniform_ink_integrates_coverage_depth_before_alpha() {
    for opacity in [0.96, 0.75, 0.5, 0.25] {
        let tiled = paint_pixels(
            vec![rectangle(0, 0.0, 1.5), rectangle(1, 1.5, 3.0)],
            opacity,
            CanonicalMarkPaintPartition::OrderedPrimitives,
        );
        let whole = paint_pixels(
            vec![rectangle(0, 0.0, 3.0)],
            opacity,
            CanonicalMarkPaintPartition::OrderedPrimitives,
        );
        assert_eq!(tiled, whole, "ordinary shared edge at {opacity}");
    }
    let overlapped = paint_pixels(
        vec![rectangle(0, 0.0, 1.75), rectangle(1, 1.25, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    assert_eq!(
        overlapped[7], 159,
        "half single-depth plus half double-depth"
    );
}

/// Shares the engine-owned uniform field across native output, fitted/retained preview and PNG bands.
/// Separate ordered outputs participate in the same contiguous same-ink coverage run.
/// # Panics
/// Panics if any consumer paints the shared fractional edge or genuine overlap independently.
#[test]
fn ordinary_multi_output_depth_is_shared_by_all_native_consumers() {
    let original = paint_scene(
        vec![rectangle(0, 0.0, 1.75), rectangle(1, 1.25, 3.0)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        original.layers()[0].color().clone(),
        1.0,
        vec![
            RenderOutputLayer::new(
                PatternOutputLayerId(1),
                GeometryOutput::CanonicalMarks(vec![rectangle(0, 0.0, 1.75)]),
                None,
            ),
            RenderOutputLayer::new(
                PatternOutputLayerId(2),
                GeometryOutput::CanonicalMarks(vec![rectangle(1, 1.25, 3.0)]),
                None,
            ),
        ],
    )
    .unwrap();
    let multiple = RenderScene::new_modeled(
        original.canvas().clone(),
        "multi-output".into(),
        "uniform-depth".into(),
        HalftoneChannelModel::Cmyk,
        vec![layer],
    )
    .unwrap();
    let expected = rasterize_output(
        &original,
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap();
    let native = rasterize_output(
        &multiple,
        RasterBackground::Transparent,
        None,
        RasterAntialiasing::On,
    )
    .unwrap();
    assert_eq!(native.pixels(), expected.pixels());
    assert_eq!(native.pixels()[7], 159);
    assert_eq!(
        rasterize_preview(&multiple, PreviewRasterTarget::new(3, 2).unwrap())
            .unwrap()
            .pixels(),
        expected.pixels()
    );
    let mut root = toniator_render::preview_tiles::PreviewRoot::new(
        std::sync::Arc::new(multiple.clone()),
        1.0,
        RasterBackground::Transparent,
        RasterizationLimits::default(),
        &|| false,
    )
    .unwrap();
    let region = toniator_render::preview_tiles::Region {
        x: 1,
        y: 0,
        width: 1,
        height: 2,
    };
    let certificate = root.certify(region, &|| false).unwrap();
    let snapshot = root.snapshot(&certificate).unwrap();
    let tile = snapshot.paint(region, &certificate, &|| false).unwrap();
    assert_eq!(
        tile.surface(&root, &certificate).unwrap().pixels(),
        &[0, 0, 0, 159, 0, 0, 0, 159]
    );
    let mut png = Vec::new();
    write_png_streaming(
        &multiple,
        StreamingRasterTarget::new(3, 2).unwrap(),
        PngStreamOptions {
            maximum_band_rows: 1,
            ..PngStreamOptions::default()
        },
        RasterizationLimits::default(),
        &mut png,
        &|| false,
        &|_, _| {},
    )
    .unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut rgba).unwrap();
    assert_eq!(&rgba[..frame.buffer_size()], expected.pixels());
    let svg = write_svg(&multiple).unwrap();
    assert_eq!(svg.matches("<path ").count(), 2);
    assert!(svg.contains("coverage-0-sum"));
    assert!(svg.contains("k2=\"1\" k3=\"1\""));
}

/// Keeps cancellation and finite Boolean work authoritative during uniform coverage preparation.
/// Failed streaming preparation does not publish an encoder header or partial PNG bytes.
/// # Panics
/// Panics if depth preparation bypasses a request limit, cancellation or private-output boundary.
#[test]
fn uniform_depth_obeys_cancellation_and_shared_boolean_limits() {
    let fixture = paint_scene(
        vec![rectangle(0, 0.0, 3.0); 16],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    for (limits, cancelled) in [
        (
            RasterizationLimits::default().with_max_boolean_operations(0),
            false,
        ),
        (RasterizationLimits::default(), true),
    ] {
        let mut png = Vec::new();
        let error = write_png_streaming(
            &fixture,
            StreamingRasterTarget::new(3, 2).unwrap(),
            PngStreamOptions::default(),
            limits,
            &mut png,
            &|| cancelled,
            &|_, _| {},
        )
        .unwrap_err();
        assert!(png.is_empty());
        if cancelled {
            assert!(error.path().contains("cancel"));
        } else {
            assert_eq!(error.path(), "raster.limits.boolean_operations");
        }
    }
}

/// Preserves exact circle arcs for certified disjoint footprints and the first overlap depth.
/// A tiny real overlap cannot acquire the disjoint shortcut merely through floating rounding.
/// # Panics
/// Panics if SVG discards analytic arcs, loses overlap depth or mistakes overlapping circles for tiles.
#[test]
fn svg_uniform_circles_preserve_analytic_boundaries_and_real_overlap() {
    let circle = |ordinal, x| CanonicalMark::Circle {
        source_site_id: FamilySiteId {
            mechanism_id: PatternMechanismId(1),
            ordinal,
        },
        center: Point2::new(x, 1.0),
        radius: 0.5,
        scope: SiteScope::Canvas,
        provenance: FamilySiteProvenance::Random {
            candidate_ordinal: ordinal,
            accepted_ordinal: ordinal,
            exclusion_neighbor_ordinal: None,
        },
        fill_rule: CanonicalFillRule::NonZero,
    };
    let tangent = paint_scene(
        vec![circle(0, 0.5), circle(1, 1.5)],
        0.5,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    let svg = write_svg(&tangent).unwrap();
    assert!(svg.contains("a0.5 0.5"));
    assert!(!svg.contains("coverage-0-sum"));
    for second_x in [1.25, f64::from_bits(1.5_f64.to_bits() - 1)] {
        let overlap = paint_scene(
            vec![circle(0, 0.5), circle(1, second_x)],
            0.5,
            CanonicalMarkPaintPartition::OrderedPrimitives,
        );
        let svg = write_svg(&overlap).unwrap();
        assert!(
            svg.contains("a0.5 0.5"),
            "first coverage depth retains exact circles"
        );
        assert!(
            svg.contains("coverage-0-depth-0"),
            "overlap at {second_x} cannot acquire the disjoint shortcut"
        );
        if second_x == 1.25 {
            assert!(svg.contains("coverage-0-sum"));
        }
    }
}

/// Computes the exact piecewise-constant depth alpha integral for a one-dimensional rectangle field.
/// The independent witness uses geometric event intervals, without sharing renderer preparation code.
fn expected_depth_alpha(extents: &[(f64, f64)], opacity: f64, pixel: usize) -> u8 {
    let left = pixel as f64;
    let right = left + 1.0;
    let mut events = vec![left, right];
    for &(start, end) in extents {
        for event in [start, end] {
            if event > left && event < right {
                events.push(event);
            }
        }
    }
    events.sort_by(f64::total_cmp);
    let mut alpha = 0.0;
    for interval in events.windows(2) {
        let midpoint = 0.5 * (interval[0] + interval[1]);
        let depth = extents
            .iter()
            .filter(|&&(start, end)| start < midpoint && midpoint < end)
            .count();
        alpha += (interval[1] - interval[0]) * -(depth as f64 * (-opacity).ln_1p()).exp_m1();
    }
    (255.0 * alpha).round() as u8
}

/// Checks high multiplicity, near-coincident and thin depth strips against an independent integral.
/// Equal geometric depth intervals are represented once instead of emitting sub-byte filter inputs.
/// # Panics
/// Panics if the native field loses buildup or SVG fails to use cumulative/full-range alpha.
#[test]
fn high_depth_small_alpha_preserves_cumulative_and_thin_strip_fields() {
    for opacity in [0.001, 0.005, 0.01, 0.96] {
        for (kind, step, offset) in [
            ("equal", 0.0, 0.25),
            ("near", 0.0001, 0.25),
            ("strips", 0.01, 0.0),
        ] {
            let extents: Vec<_> = (0..100).map(|i| (offset + i as f64 * step, 2.75)).collect();
            let fixture = paint_scene(
                extents
                    .iter()
                    .enumerate()
                    .map(|(i, &(left, right))| rectangle(i, left, right))
                    .collect(),
                opacity,
                CanonicalMarkPaintPartition::OrderedPrimitives,
            );
            let raster = rasterize_output(
                &fixture,
                RasterBackground::Transparent,
                None,
                RasterAntialiasing::On,
            )
            .unwrap();
            for pixel in 0..3 {
                assert_eq!(
                    raster.pixels()[pixel * 4 + 3],
                    expected_depth_alpha(&extents, opacity, pixel),
                    "{kind} opacity {opacity} pixel {pixel}"
                );
            }
            let svg = write_svg(&fixture).unwrap();
            if kind == "equal" {
                assert_eq!(svg.matches("<path ").count(), 1);
            } else {
                assert!(
                    svg.contains("coverage-mean-"),
                    "deep fields retain full-range coverage masks"
                );
            }
        }
    }
}

/// Decodes one independent external RGBA PNG without reusing the renderer's rasterization path.
/// # Panics
/// Panics if the controlled external fixture fails to emit finite eight-bit RGBA output.
fn external_rgba(path: &std::path::Path) -> Vec<u8> {
    let file = std::fs::File::open(path).unwrap();
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    pixels.truncate(frame.buffer_size());
    pixels
}

/// Verifies tiny-alpha SVG buildup and thin strips with installed librsvg and headless Inkscape.
/// Every output and application profile stays in a fresh task-owned validation directory.
/// # Panics
/// Panics if an external consumer rejects valid SVG or loses more than one byte of depth alpha.
#[test]
#[ignore = "requires installed Python GI/librsvg and headless Inkscape"]
fn independent_svg_consumers_preserve_deep_small_alpha_fields() {
    use std::process::Command;
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/validation/top-level-channel-opacity/deep-svg-tests-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    for opacity in [0.001, 0.005, 0.01, 0.96] {
        for (kind, step, offset) in [
            ("equal", 0.0, 0.25),
            ("near", 0.0001, 0.25),
            ("strips", 0.01, 0.0),
        ] {
            let extents: Vec<_> = (0..100).map(|i| (offset + i as f64 * step, 2.75)).collect();
            let fixture = paint_scene(
                extents
                    .iter()
                    .enumerate()
                    .map(|(i, &(left, right))| rectangle(i, left, right))
                    .collect(),
                opacity,
                CanonicalMarkPaintPartition::OrderedPrimitives,
            );
            let svg = root.join(format!("{kind}-{opacity}.svg"));
            std::fs::write(&svg, write_svg(&fixture).unwrap()).unwrap();
            for consumer in ["librsvg", "inkscape"] {
                let output = root.join(format!("{kind}-{opacity}-{consumer}.png"));
                let result = if consumer == "librsvg" {
                    Command::new("timeout").args(["30", "python3", "-c", "import gi,cairo,sys;gi.require_version('Rsvg','2.0');from gi.repository import Rsvg;h=Rsvg.Handle.new_from_file(sys.argv[1]);s=cairo.ImageSurface(cairo.FORMAT_ARGB32,3,2);r=Rsvg.Rectangle();r.x=0;r.y=0;r.width=3;r.height=2;h.render_document(cairo.Context(s),r);s.write_to_png(sys.argv[2])"])
                        .arg(&svg).arg(&output).output().unwrap()
                } else {
                    Command::new("timeout")
                        .args(["30", "inkscape", "--export-area-page", "--export-type=png"])
                        .arg(format!("--export-filename={}", output.display()))
                        .arg(&svg)
                        .env_remove("DISPLAY")
                        .env_remove("WAYLAND_DISPLAY")
                        .env("INKSCAPE_PROFILE_DIR", root.join("inkscape-profile"))
                        .output()
                        .unwrap()
                };
                assert!(
                    result.status.success(),
                    "{consumer}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                let pixels = external_rgba(&output);
                for y in 0..2 {
                    for x in 0..3 {
                        let expected = expected_depth_alpha(&extents, opacity, x);
                        assert!(
                            pixels[(y * 3 + x) * 4 + 3].abs_diff(expected) <= 1,
                            "{consumer} {kind} opacity {opacity} at {x},{y}: {} vs {expected}",
                            pixels[(y * 3 + x) * 4 + 3]
                        );
                    }
                }
            }
        }
    }
}

/// Keeps SVG partial preparation private under explicit edge refusal and cooperative cancellation.
/// Neither analytic grouping nor balanced coverage masks bypass the caller's complete-output boundary.
/// # Panics
/// Panics if a limited/cancelled request publishes complete SVG or changes its stable diagnostic class.
#[test]
fn svg_depth_preparation_obeys_limits_and_cancellation() {
    use toniator_render::{SvgSerializationLimits, write_svg_cancellable_with_limits};
    let fixture = scene(
        (0..100)
            .map(|i| rectangle(i, i as f64 * 0.01, 3.0))
            .collect(),
        0.001,
        CanonicalMarkPaintPartition::OrderedPrimitives,
    );
    let error = write_svg_cancellable_with_limits(
        &fixture,
        SvgSerializationLimits::new(8).unwrap(),
        &|| false,
    )
    .unwrap_err();
    assert!(error.path().starts_with("svg.limits."));
    let polls = std::sync::atomic::AtomicUsize::new(0);
    let error =
        write_svg_cancellable_with_limits(&fixture, SvgSerializationLimits::default(), &|| {
            polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 8
        })
        .unwrap_err();
    assert!(error.path().contains("cancel"));
}

/// Builds a completed-plate witness with independent paint/channel alpha and an optional model.
/// # Panics
/// Panics if finite test paint, topology or geometry fails renderer admission.
fn explicit_plate_scene(
    model: Option<HalftoneChannelModel>,
    count: usize,
    paint_alpha: f64,
    opacity: f64,
) -> RenderScene {
    let layer = RenderLayer::new_outputs(
        ChannelId(4),
        true,
        ColorValue {
            red: 0.25,
            green: 0.5,
            blue: 0.75,
            alpha: paint_alpha,
        },
        opacity,
        vec![RenderOutputLayer::new(
            PatternOutputLayerId(1),
            GeometryOutput::CanonicalMarks((0..count).map(|i| rectangle(i, 0.0, 3.0)).collect()),
            None,
        )],
    )
    .unwrap();
    let canvas = CanvasSpec {
        width: 3.0,
        height: 2.0,
    };
    match model {
        Some(model) => RenderScene::new_modeled(
            canvas,
            "plate".into(),
            "paint-alpha".into(),
            model,
            vec![layer],
        ),
        None => RenderScene::new(canvas, "plate".into(), "paint-alpha".into(), vec![layer]),
    }
    .unwrap()
}

/// Requires native, output, preview, retained tiles and streaming to fade one completed channel.
/// Paint alpha still builds at genuine overlap before the independent slider scales the result.
/// Unmodeled entry points share this layer contract without introducing a second alpha application.
/// # Panics
/// Panics on changed geometry identity, incorrect alpha, divergent consumers or misplaced SVG opacity.
#[test]
fn completed_channel_opacity_preserves_independent_paint_alpha_in_every_consumer() {
    for model in [
        None,
        Some(HalftoneChannelModel::Rgb),
        Some(HalftoneChannelModel::Cmyk),
    ] {
        for (count, paint_alpha, opacity, expected_alpha) in [
            (1, 1.0, 0.5, 128),
            (2, 1.0, 0.5, 128),
            (1, 0.5, 0.5, 64),
            (2, 0.5, 0.5, 96),
            (2, 0.5, 1.0, 191),
            (2, 0.5, 0.0, 0),
        ] {
            let scene = explicit_plate_scene(model, count, paint_alpha, opacity);
            let native = toniator_render::rasterize(&scene, RasterBackground::Transparent).unwrap();
            assert!(
                native
                    .pixels()
                    .chunks_exact(4)
                    .all(|p| p[3] == expected_alpha),
                "model={model:?} count={count} paint={paint_alpha} opacity={opacity}"
            );
            for aa in [RasterAntialiasing::On, RasterAntialiasing::Off] {
                let output =
                    rasterize_output(&scene, RasterBackground::Transparent, None, aa).unwrap();
                assert_eq!(output.pixels(), native.pixels(), "output {aa:?}");
                let mut png = Vec::new();
                write_png_streaming(
                    &scene,
                    StreamingRasterTarget::new(3, 2).unwrap(),
                    PngStreamOptions {
                        maximum_band_rows: 1,
                        antialiasing: aa,
                        ..PngStreamOptions::default()
                    },
                    RasterizationLimits::default(),
                    &mut png,
                    &|| false,
                    &|_, _| {},
                )
                .unwrap();
                let mut reader = png::Decoder::new(std::io::Cursor::new(png))
                    .read_info()
                    .unwrap();
                let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
                let frame = reader.next_frame(&mut rgba).unwrap();
                assert_eq!(
                    &rgba[..frame.buffer_size()],
                    native.pixels(),
                    "streaming {aa:?}"
                );
            }
            assert_eq!(
                rasterize_preview(&scene, PreviewRasterTarget::new(3, 2).unwrap())
                    .unwrap()
                    .pixels(),
                native.pixels()
            );
            let mut root = toniator_render::preview_tiles::PreviewRoot::new(
                std::sync::Arc::new(scene.clone()),
                1.0,
                RasterBackground::Transparent,
                RasterizationLimits::default(),
                &|| false,
            )
            .unwrap();
            let region = toniator_render::preview_tiles::Region {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            };
            let certificate = root.certify(region, &|| false).unwrap();
            let snapshot = root.snapshot(&certificate).unwrap();
            let tile = snapshot.paint(region, &certificate, &|| false).unwrap();
            assert_eq!(
                tile.surface(&root, &certificate).unwrap().pixels(),
                &native.pixels()[4..12]
            );
            let svg = write_svg(&scene).unwrap();
            assert!(svg.contains(&format!("opacity=\"{opacity}\"")));
            if paint_alpha == 1.0 && opacity == 0.5 {
                assert!(svg.contains("opaque-join"));
                assert!(!svg.contains("fill-opacity=\"0.75\""));
            }
        }
    }
}

/// Encodes one independent linear-light channel-composition expectation to straight sRGBA8.
fn expected_rgba(straight: [f64; 3], alpha: f64) -> [u8; 4] {
    let rgb = straight.map(|v| {
        let srgb = if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round() as u8
    });
    [rgb[0], rgb[1], rgb[2], (alpha * 255.0).round() as u8]
}

/// Requires separate completed channel groups before fixed additive/subtractive composition.
/// The witness uses unequal channel opacity so a single parent across channels cannot pass.
/// # Panics
/// Panics if RGB/CMYK equations change, opacity crosses channels or SVG merges their parents.
#[test]
fn channel_opacity_precedes_fixed_cross_channel_composition() {
    for model in [HalftoneChannelModel::Rgb, HalftoneChannelModel::Cmyk] {
        let colors = if model == HalftoneChannelModel::Rgb {
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        } else {
            [[0.0, 1.0, 1.0], [1.0, 0.0, 1.0]]
        };
        let layers = colors
            .into_iter()
            .zip([0.5, 0.25])
            .enumerate()
            .map(|(i, (color, opacity))| {
                RenderLayer::new_outputs(
                    ChannelId(i as u64 + 1),
                    true,
                    ColorValue {
                        red: color[0],
                        green: color[1],
                        blue: color[2],
                        alpha: 1.0,
                    },
                    opacity,
                    vec![RenderOutputLayer::new(
                        PatternOutputLayerId(1),
                        GeometryOutput::CanonicalMarks(vec![
                            rectangle(0, 0.0, 3.0),
                            rectangle(1, 0.0, 3.0),
                        ]),
                        None,
                    )],
                )
                .unwrap()
            })
            .collect();
        let scene = RenderScene::new_modeled(
            CanvasSpec {
                width: 3.0,
                height: 2.0,
            },
            "separate-channels".into(),
            "opaque-overlap".into(),
            model,
            layers,
        )
        .unwrap();
        let expected = if model == HalftoneChannelModel::Rgb {
            expected_rgba([2.0 / 3.0, 1.0 / 3.0, 0.0], 0.75)
        } else {
            expected_rgba([0.2, 0.6, 1.0], 0.625)
        };
        for aa in [RasterAntialiasing::On, RasterAntialiasing::Off] {
            let pixels = rasterize_output(&scene, RasterBackground::Transparent, None, aa).unwrap();
            assert!(
                pixels
                    .pixels()
                    .chunks_exact(4)
                    .all(|pixel| pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1))
            );
        }
        let svg = write_svg(&scene).unwrap();
        assert!(svg.contains("id=\"channel-1\" opacity=\"0.5\""));
        assert!(svg.contains("id=\"channel-2\" opacity=\"0.25\""));
    }
}
