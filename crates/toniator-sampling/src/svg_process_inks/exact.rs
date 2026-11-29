//! Repairs the resolved writer's lossy numeric attributes before optional process recoloring.
use super::*;
use std::{collections::HashMap, fmt::Write as _, ops::Range};

/// Formats an exact resolved transform without the upstream writer's i32 integer clamp.
fn matrix(transform: tiny_skia::Transform) -> String {
    format!(
        "matrix({} {} {} {} {} {})",
        transform.sx, transform.ky, transform.kx, transform.sy, transform.tx, transform.ty
    )
}

/// Formats resolved path segments with shortest-roundtrip f32 coordinates.
/// # Errors
/// Returns checked addressability/allocation diagnostics for its bounded formatting buffer.
fn path_data(path: &usvg::Path) -> Result<String, SamplingError> {
    let mut output = String::new();
    let mut segment_text = String::new();
    segment_text.try_reserve(320).map_err(|_| {
        SamplingError::new(
            "source.allocation",
            "could not reserve process segment formatting",
        )
    })?;
    for segment in path.data().segments() {
        segment_text.clear();
        match segment {
            tiny_skia::PathSegment::MoveTo(p) => {
                let _ = write!(segment_text, "M {} {} ", p.x, p.y);
            }
            tiny_skia::PathSegment::LineTo(p) => {
                let _ = write!(segment_text, "L {} {} ", p.x, p.y);
            }
            tiny_skia::PathSegment::QuadTo(a, p) => {
                let _ = write!(segment_text, "Q {} {} {} {} ", a.x, a.y, p.x, p.y);
            }
            tiny_skia::PathSegment::CubicTo(a, b, p) => {
                let _ = write!(
                    segment_text,
                    "C {} {} {} {} {} {} ",
                    a.x, a.y, b.x, b.y, p.x, p.y
                );
            }
            tiny_skia::PathSegment::Close => segment_text.push_str("Z "),
        }
        output.try_reserve(segment_text.len()).map_err(|_| {
            SamplingError::new(
                "source.allocation",
                "could not reserve exact process path storage",
            )
        })?;
        output.push_str(&segment_text);
    }
    Ok(output)
}

/// Collects active resolved nodes in the same ordered traversal as usvg's canonical writer.
/// # Errors
/// Returns an allocation diagnostic before growing temporary node storage.
fn nodes<'a>(
    group: &'a usvg::Group,
    output: &mut Vec<&'a usvg::Node>,
) -> Result<(), SamplingError> {
    for node in group.children() {
        output.try_reserve(1).map_err(|_| {
            SamplingError::new(
                "source.allocation",
                "could not reserve resolved process nodes",
            )
        })?;
        output.push(node);
        if let usvg::Node::Group(child) = node {
            nodes(child, output)?;
        }
    }
    Ok(())
}

/// Preserves canonical structure while repairing path/transform numbers and radial inner radius.
///
/// Upstream serializes these three attributes with decimal rounding and an i32 integer clamp;
/// radial inner radius is omitted. Other supported paint/stroke attributes use roundtrip formatting. Node
/// order binds groups/paths, and resolved paint-server references bind gradient transforms.
/// Exact semantic comparison by the caller remains authoritative after reparsing.
/// # Errors
/// Returns checked temporary storage failures. A writer-structure mismatch selects RGB fallback.
/// # Panics
/// Attribute ranges belong to the unchanged canonical UTF-8 text and cannot split a character.
pub(super) fn canonical(tree: &usvg::Tree) -> Result<Option<String>, SamplingError> {
    let text = tree.to_string(&usvg::WriteOptions {
        indent: usvg::Indent::None,
        ..usvg::WriteOptions::default()
    });
    let Ok(xml) = usvg::roxmltree::Document::parse(&text) else {
        return Ok(None);
    };
    let mut ordered = Vec::new();
    nodes(tree.root(), &mut ordered)?;
    let mut gradients = HashMap::new();
    let gradient_count = tree
        .linear_gradients()
        .len()
        .checked_add(tree.radial_gradients().len())
        .ok_or_else(|| SamplingError::new("source.addressability", "too many process gradients"))?;
    gradients.try_reserve(gradient_count).map_err(|_| {
        SamplingError::new(
            "source.allocation",
            "could not reserve process gradient references",
        )
    })?;
    for g in tree.linear_gradients() {
        gradients.insert(g.id(), (g.transform(), None));
    }
    for g in tree.radial_gradients() {
        gradients.insert(g.id(), (g.transform(), Some(g.fr().get())));
    }
    let replacement_count = ordered
        .len()
        .checked_add(gradient_count.saturating_mul(2))
        .ok_or_else(|| {
            SamplingError::new("source.addressability", "too many exact process attributes")
        })?;
    let mut originals = ordered.into_iter();
    let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
    replacements.try_reserve(replacement_count).map_err(|_| {
        SamplingError::new(
            "source.allocation",
            "could not reserve exact process attributes",
        )
    })?;
    for element in xml.descendants().filter(|node| node.is_element()) {
        match element.tag_name().name() {
            "g" => {
                let Some(usvg::Node::Group(group)) = originals.next() else {
                    return Ok(None);
                };
                if let Some(attr) = element.attribute_node("transform") {
                    replacements.push((attr.range_value(), matrix(group.transform())));
                }
            }
            "path" => {
                let Some(usvg::Node::Path(path)) = originals.next() else {
                    return Ok(None);
                };
                let Some(attr) = element.attribute_node("d") else {
                    return Ok(None);
                };
                replacements.push((attr.range_value(), path_data(path)?));
            }
            "linearGradient" | "radialGradient" => {
                let id = element.attribute("id").unwrap_or("");
                let Some((transform, fr)) = gradients.get(id) else {
                    return Ok(None);
                };
                if let Some(attr) = element.attribute_node("gradientTransform") {
                    replacements.push((attr.range_value(), matrix(*transform)));
                }
                if let Some(fr) = fr {
                    // usvg 0.48's writer omits SVG2's supported inner radius entirely.
                    let position = element.range().start + "<radialGradient".len();
                    replacements.push((position..position, format!(" fr=\"{fr}\"")));
                }
            }
            _ => {}
        }
    }
    if originals.next().is_some() {
        return Ok(None);
    }
    replacements.sort_unstable_by_key(|(range, _)| range.start);
    let bytes = replacements
        .iter()
        .try_fold(text.len(), |total, (_, replacement)| {
            total.checked_add(replacement.len())
        })
        .ok_or_else(|| {
            SamplingError::new(
                "source.addressability",
                "process SVG storage exceeds machine representation",
            )
        })?;
    let mut output = String::new();
    output.try_reserve(bytes).map_err(|_| {
        SamplingError::new(
            "source.allocation",
            "could not reserve exact process SVG storage",
        )
    })?;
    let mut offset = 0;
    for (range, replacement) in replacements {
        output.push_str(&text[offset..range.start]);
        output.push_str(&replacement);
        offset = range.end;
    }
    output.push_str(&text[offset..]);
    Ok(Some(output))
}
