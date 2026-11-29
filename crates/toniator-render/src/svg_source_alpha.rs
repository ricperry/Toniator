//! Optional per-paint transfer helpers. Current source-ink scene validation normalizes all
//! positive primitive paints to opaque, so whole-channel opacity never requires a transfer.
//! Original editable geometry and source RGB remain outside these helpers.

use super::{RenderScene, compact_number, linear_to_srgb, srgb_to_linear};
use std::fmt::Write;

const MIN_MARKS_PER_DECODER: usize = 256;
const MAX_DECODERS: usize = 32;

/// Detects fractional per-primitive paint independently from whole-channel opacity.
/// Current source-ink scenes contain only opaque or absent paint and take the unfiltered path.
/// # Errors
/// Returns cancellation while inspecting bounded paint chunks before serialization.
pub(super) fn needs_transfer(
    scene: &RenderScene,
    join: &super::svg_join::SvgJoin<'_>,
) -> Result<bool, super::RenderError> {
    for layer in &scene.layers {
        join.check()?;
        if !layer.visible || layer.opacity == 0.0 {
            continue;
        }
        for output in &layer.outputs {
            if let Some(paints) = &output.primitive_paints {
                for chunk in paints.chunks(1024) {
                    join.check()?;
                    if chunk
                        .iter()
                        .any(|paint| paint.alpha > 0.0 && paint.alpha < 1.0)
                    {
                        return Ok(true);
                    }
                }
            } else if layer.color.alpha < 1.0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Bounds identical decoder copies and assigns consecutive live shapes in balanced batches.
/// Inkscape performs poorly when thousands of shapes reference one filter. Copies have no
/// geometry or paint authority; at most 32 tables add bounded serialized overhead.
#[derive(Default)]
pub(super) struct Transfer {
    decoder_count: usize,
    batch_size: usize,
    next_in_batch: usize,
    next_decoder: usize,
}

impl Transfer {
    /// Counts admitted primitive records with cancellation; opaque scenes retain no transfer.
    /// # Errors
    /// Returns cancellation before serialization without changing scene authority.
    pub(super) fn new(
        scene: &RenderScene,
        enabled: bool,
        join: &super::svg_join::SvgJoin<'_>,
    ) -> Result<Self, super::RenderError> {
        let mut count = 0usize;
        if enabled {
            for layer in &scene.layers {
                for output in &layer.outputs {
                    join.check()?;
                    count = count.saturating_add(output.geometry().primitive_count());
                }
            }
        }
        let (batch_size, decoder_count) = decoder_plan(count);
        Ok(Self {
            decoder_count: if enabled { decoder_count } else { 0 },
            batch_size,
            next_in_batch: 0,
            next_decoder: 0,
        })
    }

    /// Reports whether this export requires native linear-light source-over composition.
    pub(super) fn enabled(&self) -> bool {
        self.decoder_count != 0
    }

    /// Returns one attached live decoder, cycling evenly after the bounded definition cap.
    /// Assignment only changes the referenced identical table, never geometry, paint or order.
    pub(super) fn attribute(&mut self) -> String {
        if !self.enabled() {
            return String::new();
        }
        let index = self.next_decoder;
        self.next_in_batch += 1;
        if self.next_in_batch == self.batch_size {
            self.next_in_batch = 0;
            self.next_decoder = (self.next_decoder + 1) % self.decoder_count;
        }
        format!(" filter=\"url(#{})\"", decoder_id(index))
    }
}

/// Bounds duplicated table storage independently of arbitrary scene size.
fn decoder_plan(count: usize) -> (usize, usize) {
    let batch_size = count.div_ceil(MAX_DECODERS).max(MIN_MARKS_PER_DECODER);
    (batch_size, count.div_ceil(batch_size).max(1))
}

/// Names the first decoder consistently with small exports and disambiguates bounded copies.
fn decoder_id(index: usize) -> String {
    if index == 0 {
        "source-alpha-decode".to_owned()
    } else {
        format!("source-alpha-decode-{index}")
    }
}

/// Writes bounded identical decoder tables and one inverse; checks cancellation per definition.
/// Per-shape object bounds follow arbitrary geometry edits; the final inverse is canvas-bounded.
/// No feImage copies, filter href chains, overlap index or embedded raster is generated.
/// Viewers may quantize filter intermediates to eight bits; alpha passes unchanged.
/// # Errors
/// Returns cancellation before complete bytes are published.
pub(super) fn write_filters(
    document: &mut String,
    scene: &RenderScene,
    transfer: &Transfer,
    join: &super::svg_join::SvgJoin<'_>,
) -> Result<(), super::RenderError> {
    for inverse in [false, true] {
        let region = if inverse {
            format!(
                "filterUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{}\" height=\"{}\"",
                compact_number(scene.canvas.width),
                compact_number(scene.canvas.height)
            )
        } else {
            "filterUnits=\"objectBoundingBox\" x=\"-0.1\" y=\"-0.1\" width=\"1.2\" height=\"1.2\""
                .to_owned()
        };
        let mut table = String::new();
        for index in 0..=255 {
            if index > 0 {
                table.push(' ');
            }
            let value = index as f64 / 255.0;
            let value = if inverse {
                linear_to_srgb(value)
            } else {
                srgb_to_linear(value)
            };
            write!(table, "{value:.10}").expect("writing a String cannot fail");
        }
        for index in 0..if inverse { 1 } else { transfer.decoder_count } {
            join.check()?;
            let id = if inverse {
                "source-alpha-encode".to_owned()
            } else {
                decoder_id(index)
            };
            writeln!(document, "<filter id=\"{id}\" {region} color-interpolation-filters=\"sRGB\"><feComponentTransfer>").expect("writing a String cannot fail");
            for channel in ['R', 'G', 'B'] {
                writeln!(
                    document,
                    "<feFunc{channel} type=\"table\" tableValues=\"{table}\"/>"
                )
                .expect("writing a String cannot fail");
            }
            document.push_str("</feComponentTransfer></filter>\n");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves contiguous assignments, small-export behavior, huge-count bounds and cyclic reuse.
    #[test]
    fn bounded_decoder_assignment_preserves_small_and_capped_exports() {
        assert_eq!(Transfer::default().attribute(), "");
        for (count, expected) in [(0, 1), (256, 1), (257, 2), (8192, 32), (usize::MAX, 32)] {
            let (batch_size, decoder_count) = decoder_plan(count);
            assert_eq!(decoder_count, expected);
            assert!(batch_size >= MIN_MARKS_PER_DECODER && decoder_count <= MAX_DECODERS);
            assert!(count.div_ceil(batch_size) <= MAX_DECODERS);
        }
        for primitive_count in [1, 512, 16615] {
            let (batch_size, decoder_count) = decoder_plan(primitive_count);
            let mut transfer = Transfer {
                decoder_count,
                batch_size,
                next_in_batch: 0,
                next_decoder: 0,
            };
            for ordinal in 0..decoder_count * batch_size * 2 {
                assert_eq!(
                    transfer.attribute(),
                    format!(
                        " filter=\"url(#{})\"",
                        decoder_id((ordinal / batch_size) % decoder_count)
                    )
                );
            }
        }
    }
}
