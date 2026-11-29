//! Current editable SourceColorAlpha export qualification against independent viewers.

use std::{fs, path::Path, process::Command};
use toniator_domain::{CanvasSpec, ChannelId, ColorValue, GuideDimensionId, HalftoneChannelModel};
use toniator_geometry::{
    CanonicalCircleMark, GuideInstanceId, GuideIntersectionProvenance, Point2, SiteId, SiteScope,
};
use toniator_render::{
    RasterBackground, RenderLayer, RenderScene, SourceColorCircle, encode_png, rasterize,
    srgb_to_linear, write_svg,
};

/// Builds editable source-painted circles with stable IDs and exact authored sRGB input colors.
/// # Panics
/// Panics if the bounded canonical fixture or modeled scene violates current authority.
fn scene(marks: &[(f64, f64, f64, [u8; 3], f64)], size: u32) -> RenderScene {
    let opacity = marks.first().map_or(1.0, |mark| mark.4);
    assert!(marks.iter().all(|mark| mark.4 == opacity));
    let marks = marks
        .iter()
        .enumerate()
        .map(
            |(ordinal, &(x, y, radius, rgb, _alpha))| SourceColorCircle {
                mark: CanonicalCircleMark::new(
                    SiteId {
                        first_dimension_id: 1,
                        first_index: ordinal as i64,
                        second_dimension_id: 2,
                        second_index: ordinal as i64,
                    },
                    Point2::new(x, y),
                    radius,
                    SiteScope::Canvas,
                    GuideIntersectionProvenance {
                        contributors: vec![
                            GuideInstanceId::new(GuideDimensionId(1), ordinal as i64),
                            GuideInstanceId::new(GuideDimensionId(2), ordinal as i64),
                        ],
                    },
                )
                .unwrap(),
                paint: ColorValue {
                    red: srgb_to_linear(rgb[0] as f64 / 255.0),
                    green: srgb_to_linear(rgb[1] as f64 / 255.0),
                    blue: srgb_to_linear(rgb[2] as f64 / 255.0),
                    alpha: 1.0,
                },
            },
        )
        .collect();
    RenderScene::new_modeled(
        CanvasSpec {
            width: size as f64,
            height: size as f64,
        },
        "source-color-svg".into(),
        "editable".into(),
        HalftoneChannelModel::SourceColorAlpha,
        vec![RenderLayer::new_source_color(ChannelId(1), true, opacity, marks).unwrap()],
    )
    .unwrap()
}

/// Runs each independent viewer in disposable roots with desktop/session addresses removed.
/// # Panics
/// Panics on missing viewer support, process failure or the bounded 30-second watchdog.
fn independent(root: &Path, path: &Path) {
    let mut command = Command::new("timeout");
    command.args(["30", "inkscape"]).arg(path).arg(format!(
        "--export-filename={}",
        path.with_extension("ink.png").display()
    ));
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "AT_SPI_BUS_ADDRESS",
    ] {
        command.env_remove(name);
    }
    for name in ["CONFIG", "DATA", "CACHE"] {
        let value = root.join(name);
        fs::create_dir_all(&value).unwrap();
        command.env(format!("XDG_{name}_HOME"), value);
    }
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result = Command::new("python3").arg("-c").arg(r#"
import sys,gi,cairo
gi.require_version('Rsvg','2.0')
from gi.repository import Rsvg
h=Rsvg.Handle.new_from_file(sys.argv[1]);_,w,height=h.get_intrinsic_size_in_pixels()
s=cairo.ImageSurface(cairo.FORMAT_ARGB32,int(w),int(height));r=Rsvg.Rectangle();r.x=0;r.y=0;r.width=w;r.height=height
h.render_document(cairo.Context(s),r);s.write_to_png(sys.argv[2])
"#).arg(path).arg(path.with_extension("rsvg.png")).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Compares fully covered/interior samples without freezing viewer antialiasing at vector edges.
/// Eight-bit associated filter intermediates bound the qualified color precision, not geometry.
/// # Panics
/// Panics if independent RGB/alpha exceed the explicit scene-wide precision limits.
fn compare(
    root: &Path,
    name: &str,
    marks: &[(f64, f64, f64, [u8; 3], f64)],
    size: u32,
    max_rgb: u8,
    max_mean: f64,
) {
    let scene = scene(marks, size);
    let native = rasterize(&scene, RasterBackground::Transparent).unwrap();
    fs::write(
        root.join(format!("{name}.native.png")),
        encode_png(&native).unwrap(),
    )
    .unwrap();
    for engine in ["ink", "rsvg"] {
        let actual = image::open(root.join(format!("{name}.{engine}.png")))
            .unwrap()
            .to_rgba8();
        let mut errors = Vec::new();
        let mut alpha_error = 0;
        for y in (3..size - 3).step_by(4) {
            for x in (3..size - 3).step_by(4) {
                if marks.iter().any(|&(cx, cy, r, _, _)| {
                    (((x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy)) - r).abs() < 2.5
                }) {
                    continue;
                }
                let i = ((y * size + x) * 4) as usize;
                let expected = &native.pixels()[i..i + 4];
                let observed = actual.get_pixel(x, y).0;
                alpha_error = alpha_error.max(expected[3].abs_diff(observed[3]));
                if expected[3] >= 64 && observed[3] >= 64 {
                    for c in 0..3 {
                        errors.push(expected[c].abs_diff(observed[c]));
                    }
                }
            }
        }
        assert!(!errors.is_empty());
        let maximum = *errors.iter().max().unwrap();
        let mean = errors.iter().map(|e| *e as f64).sum::<f64>() / errors.len() as f64;
        println!("{name} {engine}: RGB max={maximum}, mean={mean:.3}, alpha max={alpha_error}");
        assert!(
            maximum <= max_rgb && mean <= max_mean && alpha_error <= 2,
            "{name} {engine}: {maximum} {mean} {alpha_error}"
        );
    }
}

/// Proves linear overlap, dark swatches, opaque bypass and live move/recolor semantics.
/// Bounded shared transfer copies keep output size linear and do not bake geometry, source color or spatial indices.
/// # Panics
/// Panics if export, independent render, current native authority or an edit proof fails.
#[test]
fn editable_source_color_linear_composition() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/validation/source-color-svg-current");
    fs::create_dir_all(&root).unwrap();
    let primaries = vec![
        (20.0, 20.0, 18.0, [255, 0, 0], 0.5),
        (24.0, 24.0, 18.0, [0, 255, 0], 0.5),
        (24.0, 24.0, 18.0, [0, 0, 255], 0.5),
    ];
    let svg = write_svg(&scene(&primaries, 64)).unwrap();
    assert!(!svg.contains("feImage"));
    assert_eq!(svg.matches("<filter ").count(), 2);
    fs::write(root.join("primaries.svg"), svg).unwrap();
    independent(&root, &root.join("primaries.svg"));
    compare(&root, "primaries", &primaries, 64, 5, 3.0);
    let palette = [
        [240, 60, 20],
        [8, 116, 220],
        [80, 192, 32],
        [8, 8, 8],
        [24, 24, 24],
        [32, 64, 96],
    ];
    let mut marks = Vec::new();
    for y in 0..16 {
        for x in 0..16 {
            marks.push((
                16.0 + x as f64 * 32.0,
                16.0 + y as f64 * 32.0,
                24.0,
                palette[(x + y * 3) % palette.len()],
                0.5,
            ));
        }
    }
    let svg = write_svg(&scene(&marks, 512)).unwrap();
    assert!(svg.len() < 130_000);
    fs::write(root.join("swatches.svg"), &svg).unwrap();
    independent(&root, &root.join("swatches.svg"));
    compare(&root, "swatches", &marks, 512, 20, 5.0);
    // Exercise more than one decoder and compare every pixel with a single-decoder control.
    // Both files keep the same live geometry and paint; only identical definition references vary.
    let repeated = marks
        .iter()
        .chain(marks.iter())
        .copied()
        .collect::<Vec<_>>();
    let batched = write_svg(&scene(&repeated, 512)).unwrap();
    assert_eq!(batched.matches("<filter ").count(), 3);
    assert!(batched.contains("url(#source-alpha-decode-1)"));
    assert!(!batched.contains("<filter href"));
    let single = batched.replace("url(#source-alpha-decode-1)", "url(#source-alpha-decode)");
    for (name, svg) in [("batched", batched), ("single-control", single)] {
        fs::write(root.join(format!("{name}.svg")), svg).unwrap();
        independent(&root, &root.join(format!("{name}.svg")));
    }
    for engine in ["ink", "rsvg"] {
        let batch = image::open(root.join(format!("batched.{engine}.png")))
            .unwrap()
            .to_rgba8();
        let control = image::open(root.join(format!("single-control.{engine}.png")))
            .unwrap()
            .to_rgba8();
        assert_eq!(
            batch, control,
            "identical decoder reference redistribution changes {engine} pixels"
        );
    }
    // Edit the actual exported element. Its attached filter follows arbitrary motion and its
    // source fill remains editor-facing sRGB; no filter/index rebuild accompanies either edit.
    for (name, edit) in [("moved", "move"), ("recolored", "color")] {
        let result=Command::new("python3").arg("-c").arg(r#"
import sys,xml.etree.ElementTree as E
p=E.parse(sys.argv[1]);n=next(e for e in p.iter() if e.attrib.get('id')=='channel-1-output-0-mark-84')
if sys.argv[3]=='move':n.set('transform','translate(23 7)')
else:n.set('fill','#e03090')
p.write(sys.argv[2],encoding='utf-8',xml_declaration=True)
"#).arg(root.join("swatches.svg")).arg(root.join(format!("{name}.svg"))).arg(edit).output().unwrap();
        assert!(result.status.success());
        let mut edited = marks.clone();
        if edit == "move" {
            edited[84].0 += 23.0;
            edited[84].1 += 7.0;
        } else {
            edited[84].3 = [224, 48, 144];
        }
        independent(&root, &root.join(format!("{name}.svg")));
        compare(&root, name, &edited, 512, 20, 5.0);
    }
    let opaque = marks
        .iter()
        .map(|&(x, y, r, c, _)| (x, y, r, c, 1.0))
        .collect::<Vec<_>>();
    let svg = write_svg(&scene(&opaque, 512)).unwrap();
    assert!(!svg.contains("<filter"));
    fs::write(root.join("opaque.svg"), svg).unwrap();
    independent(&root, &root.join("opaque.svg"));
    compare(&root, "opaque", &opaque, 512, 2, 0.5);
}
