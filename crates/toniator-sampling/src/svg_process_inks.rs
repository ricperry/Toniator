//! Bounded authored process-paint decoding; ordinary color sources retain RGB separation.
use super::*;
mod exact;

/// Holds associated identified ink and optional per-pixel certainty for a mixed-color SVG.
pub(super) struct DecodedProcessInks {
    pub inks: Vec<[u8; 4]>,
    pub certainty: Option<Vec<bool>>,
}

/// Selects independent process transmittance or surviving ambiguous-paint coverage.
#[derive(Clone, Copy)]
enum Pass {
    Cmy,
    Black,
    Certainty,
}

/// Accepts resolved solid/gradient color paints without inventing their process identity.
fn supported_paint(paint: &usvg::Paint) -> bool {
    !matches!(paint, usvg::Paint::Pattern(_))
}

/// Collects whether the active tree contains identified and ambiguous paint contributions.
fn paint_classes(group: &usvg::Group, known: &mut bool, unknown: &mut bool) {
    for node in group.children() {
        match node {
            usvg::Node::Group(group) => paint_classes(group, known, unknown),
            usvg::Node::Path(path) if path.is_visible() => {
                for paint in path
                    .fill()
                    .map(|f| f.paint())
                    .into_iter()
                    .chain(path.stroke().map(|s| s.paint()))
                {
                    if process_paint(paint) {
                        *known = true;
                    } else {
                        *unknown = true;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Identifies one exact process-primary paint or paper white without inferring a color profile.
fn process_color(color: usvg::Color) -> bool {
    matches!(
        (color.red, color.green, color.blue),
        (0, 255, 255) | (255, 0, 255) | (255, 255, 0) | (0, 0, 0) | (255, 255, 255)
    )
}

/// Certifies a solid primary or a constant-primary gradient whose opacity may vary.
fn process_paint(paint: &usvg::Paint) -> bool {
    let stops = match paint {
        usvg::Paint::Color(color) => return process_color(*color),
        usvg::Paint::LinearGradient(gradient) => gradient.stops(),
        usvg::Paint::RadialGradient(gradient) => gradient.stops(),
        usvg::Paint::Pattern(_) => return false,
    };
    stops.first().is_some_and(|first| {
        process_color(first.color()) && stops.iter().all(|stop| stop.color() == first.color())
    })
}

/// Certifies resolved normal/multiply geometry for identified and ambiguous solid/gradient paints.
///
/// A mixed source uses per-pixel certainty; unsupported effects (filters, masks, clipping, text,
/// images and patterns) retain whole-source RGB separation. Unknown paints never receive guessed inks.
fn process_group(group: &usvg::Group) -> bool {
    matches!(
        group.blend_mode(),
        usvg::BlendMode::Normal | usvg::BlendMode::Multiply
    ) && group.filters().is_empty()
        && group.mask().is_none()
        && group.clip_path().is_none()
        && group.children().iter().all(|node| match node {
            usvg::Node::Group(child) => process_group(child),
            usvg::Node::Path(path) => {
                path.fill().is_none_or(|fill| supported_paint(fill.paint()))
                    && path
                        .stroke()
                        .is_none_or(|stroke| supported_paint(stroke.paint()))
            }
            _ => false,
        })
}

/// Compares resolved gradient semantics without relying on generated paint-server identifiers.
fn same_gradient(a: &usvg::BaseGradient, b: &usvg::BaseGradient) -> bool {
    a.transform() == b.transform()
        && a.spread_method() == b.spread_method()
        && a.stops().len() == b.stops().len()
        && a.stops().iter().zip(b.stops()).all(|(a, b)| {
            a.offset() == b.offset() && a.opacity() == b.opacity() && a.color() == b.color()
        })
}

/// Compares identified paint semantics across the optional canonical serialization boundary.
fn same_paint(a: &usvg::Paint, b: &usvg::Paint) -> bool {
    match (a, b) {
        (usvg::Paint::Color(a), usvg::Paint::Color(b)) => a == b,
        (usvg::Paint::LinearGradient(a), usvg::Paint::LinearGradient(b)) => {
            same_gradient(a, b)
                && [a.x1(), a.y1(), a.x2(), a.y2()] == [b.x1(), b.y1(), b.x2(), b.y2()]
        }
        (usvg::Paint::RadialGradient(a), usvg::Paint::RadialGradient(b)) => {
            same_gradient(a, b)
                && [a.cx(), a.cy(), a.fx(), a.fy(), a.r().get(), a.fr().get()]
                    == [b.cx(), b.cy(), b.fx(), b.fy(), b.r().get(), b.fr().get()]
        }
        _ => false,
    }
}

/// Compares every active paint and geometry property in the certified subset before recoloring.
///
/// Exact semantics protect plates hidden behind black, where even an identical RGBA roundtrip
/// cannot detect serializer transform clamping or path/gradient precision loss.
fn same_group(a: &usvg::Group, b: &usvg::Group) -> bool {
    a.transform() == b.transform()
        && a.opacity() == b.opacity()
        && a.blend_mode() == b.blend_mode()
        && a.isolate() == b.isolate()
        && a.children().len() == b.children().len()
        && a.children()
            .iter()
            .zip(b.children())
            .all(|(a, b)| match (a, b) {
                (usvg::Node::Group(a), usvg::Node::Group(b)) => same_group(a, b),
                (usvg::Node::Path(a), usvg::Node::Path(b)) => {
                    let fill = match (a.fill(), b.fill()) {
                        (None, None) => true,
                        (Some(a), Some(b)) => {
                            a.opacity() == b.opacity()
                                && a.rule() == b.rule()
                                && same_paint(a.paint(), b.paint())
                        }
                        _ => false,
                    };
                    let stroke = match (a.stroke(), b.stroke()) {
                        (None, None) => true,
                        (Some(a), Some(b)) => {
                            a.opacity() == b.opacity()
                                && a.to_tiny_skia() == b.to_tiny_skia()
                                && same_paint(a.paint(), b.paint())
                        }
                        _ => false,
                    };
                    fill && stroke
                        && a.data() == b.data()
                        && a.abs_transform() == b.abs_transform()
                        && a.is_visible() == b.is_visible()
                        && a.paint_order() == b.paint_order()
                        && a.rendering_mode() == b.rendering_mode()
                }
                _ => false,
            })
}

/// Recolors only canonical resolved paint attributes, retaining all geometry and alpha semantics.
///
/// CMY/K transmittance turns ambiguous paint white while retaining its alpha/knockout. A separate
/// certainty pass turns ambiguous paint black and known paint white. Structural XML positions
/// and resolved paint-server bindings avoid interpreting original CSS, object IDs or metadata.
/// # Errors
/// Returns an explicit decoder-contract error if canonical serialization cannot be inspected.
fn transmittance_svg(
    canonical: &str,
    tree: &usvg::Tree,
    pass: Pass,
) -> Result<String, SamplingError> {
    let xml = usvg::roxmltree::Document::parse(canonical).map_err(|_| {
        SamplingError::new(
            "source.svg.process_coverage",
            "could not inspect resolved process paints",
        )
    })?;
    let mut known_gradients = std::collections::HashSet::new();
    known_gradients
        .try_reserve(tree.linear_gradients().len() + tree.radial_gradients().len())
        .map_err(|_| {
            SamplingError::new(
                "source.allocation",
                "could not reserve process gradient classes",
            )
        })?;
    for gradient in tree.linear_gradients() {
        if process_paint(&usvg::Paint::LinearGradient(Arc::clone(gradient))) {
            known_gradients.insert(gradient.id());
        }
    }
    for gradient in tree.radial_gradients() {
        if process_paint(&usvg::Paint::RadialGradient(Arc::clone(gradient))) {
            known_gradients.insert(gradient.id());
        }
    }
    let mut output = String::new();
    output.try_reserve(canonical.len()).map_err(|_| {
        SamplingError::new("source.allocation", "could not reserve process SVG storage")
    })?;
    let mut offset = 0;
    for node in xml.descendants().filter(|node| node.is_element()) {
        for attr in node
            .attributes()
            .filter(|attr| matches!(attr.name(), "fill" | "stroke" | "stop-color"))
        {
            if !attr.value().starts_with('#') {
                continue;
            }
            let known = if attr.name() == "stop-color" {
                node.parent_element()
                    .and_then(|parent| parent.attribute("id"))
                    .is_some_and(|id| known_gradients.contains(id))
            } else {
                matches!(
                    attr.value(),
                    "#00ffff" | "#ff00ff" | "#ffff00" | "#000000" | "#ffffff"
                )
            };
            let replacement = match pass {
                Pass::Certainty => {
                    if known {
                        "#ffffff"
                    } else {
                        "#000000"
                    }
                }
                Pass::Black => {
                    if known && attr.value() == "#000000" {
                        "#000000"
                    } else {
                        "#ffffff"
                    }
                }
                Pass::Cmy => {
                    if known && attr.value() != "#000000" {
                        attr.value()
                    } else {
                        "#ffffff"
                    }
                }
            };
            let range = attr.range_value();
            output.push_str(&canonical[offset..range.start]);
            output.push_str(replacement);
            offset = range.end;
        }
    }
    output.push_str(&canonical[offset..]);
    Ok(output)
}

/// Retains authored process coverage where no ambiguous paint survives the SVG composition.
///
/// Known-only sources use two extra resvg transmittance renders and four retained bytes/pixel;
/// mixed sources add one certainty render and one retained byte/pixel. Unknown-only or unsupported
/// sources use ordinary RGB separation without extra renders. Scratch is one four-byte/pixel
/// pixmap at a time plus source-proportional parsed/serialized geometry. Normal knockout, multiply,
/// isolation, opacity and certainty use the existing eight-bit decoder coverage precision.
/// # Errors
/// Propagates checked allocation failures. Unrepresentable canonical semantics select RGB fallback
/// and never prevent opening a valid original. No additional dimension, object or work ceiling exists.
/// # Panics
/// Validated dimensions guarantee aligned pixel/ink/mask lengths; certainty passes own their mask.
pub(super) fn decode(
    tree: &usvg::Tree,
    original: &tiny_skia::Pixmap,
    options: &usvg::Options<'_>,
) -> Result<Option<DecodedProcessInks>, SamplingError> {
    if !process_group(tree.root()) {
        return Ok(None);
    }
    let (mut known, mut unknown) = (false, false);
    paint_classes(tree.root(), &mut known, &mut unknown);
    if !known {
        return Ok(None);
    }
    let mut inks = source_storage(
        original.width() as usize * original.height() as usize,
        false,
    )?;
    inks.resize(
        original.width() as usize * original.height() as usize,
        [0u8; 4],
    );
    let Some(canonical) = exact::canonical(tree)? else {
        return Ok(None);
    };
    let Ok(roundtrip) = usvg::Tree::from_str(&canonical, options) else {
        return Ok(None);
    };
    if roundtrip.size() != tree.size() || !same_group(tree.root(), roundtrip.root()) {
        return Ok(None);
    }
    drop(roundtrip);
    let mut certainty = None;
    for pass in [Pass::Certainty, Pass::Cmy, Pass::Black] {
        if matches!(pass, Pass::Certainty) && !unknown {
            continue;
        }
        let text = transmittance_svg(&canonical, tree, pass)?;
        let Ok(render_tree) = usvg::Tree::from_str(&text, options) else {
            return Ok(None);
        };
        let mut pixmap = source_pixmap(original.width(), original.height())?;
        resvg::render(
            &render_tree,
            tiny_skia::Transform::default(),
            &mut pixmap.as_mut(),
        );
        let mut mask = if matches!(pass, Pass::Certainty) {
            Some(source_storage(inks.len(), false)?)
        } else {
            None
        };
        for ((ink, pixel), reference) in inks
            .iter_mut()
            .zip(pixmap.data().chunks_exact(4))
            .zip(original.data().chunks_exact(4))
        {
            if pixel[3] != reference[3] {
                return Ok(None);
            }
            match pass {
                Pass::Certainty => mask
                    .as_mut()
                    .expect("certainty pass owns its mask")
                    .push(pixel[3] == pixel[0]),
                Pass::Black => ink[3] = pixel[3].saturating_sub(pixel[0]),
                Pass::Cmy => {
                    for channel in 0..3 {
                        ink[channel] = pixel[3].saturating_sub(pixel[channel]);
                    }
                }
            }
        }
        if let Some(mask) = mask {
            certainty = Some(mask);
        }
    }
    Ok(Some(DecodedProcessInks { inks, certainty }))
}

/// Binds authored process fields to the decoded sampling identity without changing raw RGBA.
pub(super) fn bind_identity(field: &mut SourceField) {
    if let Some(inks) = &field.process_inks {
        let mut hash = Sha256::new();
        hash.update(b"authored-process-inks-v1");
        hash.update(field.identity.decoded_pixel_hash.as_bytes());
        for ink in inks.iter() {
            hash.update(ink);
        }
        if let Some(mask) = &field.process_ink_certainty {
            hash.update(b"mixed-certainty-v1");
            for known in mask.iter() {
                hash.update([u8::from(*known)]);
            }
        }
        field.identity.decoded_pixel_hash = format!("sha256:{:x}", hash.finalize());
    }
}

/// Box-averages associated process ink alongside the existing reduced-frame alpha.
///
/// Quantized ink never exceeds retained alpha; hidden ink stays zero. Any uncertain source pixel
/// with positive box overlap makes the reduced pixel uncertain, so uncertainty cannot round away.
/// This preserves process identity at the active 128-pixel Advanced preview boundary.
/// # Errors
/// Returns checked allocation or cooperative cancellation diagnostics without publishing a plane.
/// # Panics
/// Decoder-owned nonzero dimensions and pixel-aligned plane lengths bound every index.
pub(super) fn reduce(
    source: &SourceField,
    target: &mut SourceField,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), SamplingError> {
    let Some(inks) = &source.process_inks else {
        return Ok(());
    };
    let (sw, sh) = (source.identity.width, source.identity.height);
    let (width, height) = (target.identity.width, target.identity.height);
    let mut reduced = source_storage(width as usize * height as usize, true)?;
    let mut certainty = if source.process_ink_certainty.is_some() {
        Some(source_storage(width as usize * height as usize, true)?)
    } else {
        None
    };
    for y in 0..height {
        let top = f64::from(y) * f64::from(sh) / f64::from(height);
        let bottom = f64::from(y + 1) * f64::from(sh) / f64::from(height);
        for x in 0..width {
            let left = f64::from(x) * f64::from(sw) / f64::from(width);
            let right = f64::from(x + 1) * f64::from(sw) / f64::from(width);
            let mut totals = [0.0; 4];
            let mut known = true;
            for sy in top.floor() as u32..bottom.ceil() as u32 {
                if cancelled() {
                    return Err(SamplingError::new("preview.proxy", "preview was cancelled"));
                }
                let yc = (bottom.min(f64::from(sy + 1)) - top.max(f64::from(sy))).max(0.0);
                for sx in left.floor() as u32..right.ceil() as u32 {
                    let weight =
                        yc * (right.min(f64::from(sx + 1)) - left.max(f64::from(sx))).max(0.0);
                    if weight > 0.0
                        && source
                            .process_ink_certainty
                            .as_ref()
                            .is_some_and(|mask| !mask[sy as usize * sw as usize + sx as usize])
                    {
                        known = false;
                    }
                    for (total, value) in totals
                        .iter_mut()
                        .zip(inks[sy as usize * sw as usize + sx as usize])
                    {
                        *total += f64::from(value) * weight;
                    }
                }
            }
            let alpha = normalized_preview_byte(
                target.pixels[y as usize * width as usize + x as usize].alpha,
            );
            let area = (right - left) * (bottom - top);
            if let Some(mask) = &mut certainty {
                mask.push(known);
            }
            reduced.push(
                totals.map(|value| (value / area).round().clamp(0.0, f64::from(alpha)) as u8),
            );
        }
    }
    target.process_inks = Some(Arc::new(reduced));
    target.process_ink_certainty = certainty.map(Arc::new);
    bind_identity(target);
    Ok(())
}
