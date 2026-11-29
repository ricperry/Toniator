//! Read-only numeric presentation and exact inverse conversion at the GTK boundary.
use toniator_domain::{ChannelId, DensityMetric2D, Document, PropertyFieldId};

/// Projects authoritative density into the inverse artist-facing pattern-size scale.
///
/// Size `1.0` is the source-size-dependent document default. Values below one
/// make a finer pattern, while values above one produce larger, coarser repeated
/// geometry. Other finite scalar fields pass through unchanged.
///
/// # Errors
///
/// Returns domain canvas validation or a finite-positive diagnostic when the
/// density authority cannot be represented as an artist-facing feature size.
pub(super) fn artist_numeric_value(
    document: &Document,
    field: PropertyFieldId,
    authority_value: f64,
) -> Result<f64, String> {
    if field != PropertyFieldId::Density {
        return Ok(authority_value);
    }
    if !authority_value.is_finite() || authority_value <= 0.0 {
        return Err("Pattern density must be a finite number greater than zero.".to_owned());
    }
    let default = DensityMetric2D::default_for_canvas(document.canvas())
        .map_err(|error| error.to_string())?
        .density;
    let size = default / authority_value;
    if !size.is_finite() || size <= 0.0 {
        return Err("Feature size must be a finite number greater than zero.".to_owned());
    }
    Ok(size)
}

/// Smallest artist-facing Feature size accepted by interactive numeric edits.
pub(super) const MINIMUM_FEATURE_SIZE: f64 = 0.01;

/// Converts an artist-facing feature size back into density authority.
///
/// Pattern aspect and all unrelated scalar fields pass through unchanged; the
/// returned density remains the sole value sent through document history and
/// into canonical evaluation.
///
/// # Errors
///
/// Returns domain canvas validation or a finite-positive diagnostic when the
/// requested size is below 0.01 or cannot produce valid density authority.
pub(super) fn authority_numeric_value(
    document: &Document,
    field: PropertyFieldId,
    artist_value: f64,
) -> Result<f64, String> {
    if field != PropertyFieldId::Density {
        return Ok(artist_value);
    }
    if !artist_value.is_finite() || artist_value < MINIMUM_FEATURE_SIZE {
        return Err("Feature size must be a finite number at least 0.01.".to_owned());
    }
    let default = DensityMetric2D::default_for_canvas(document.canvas())
        .map_err(|error| error.to_string())?
        .density;
    let density = default / artist_value;
    if !density.is_finite() || density <= 0.0 {
        return Err("Feature size produces an invalid pattern density.".to_owned());
    }
    Ok(density)
}

/// Formats main-inspector values without rounding small Feature sizes to zero.
///
/// Density remains domain authority; its artist-facing size uses round-trip numeric text.
/// Other fields retain their existing four-decimal presentation.
pub(super) fn inspector_numeric_text(field: PropertyFieldId, value: f64) -> String {
    if field == PropertyFieldId::Density {
        value.to_string()
    } else {
        format!("{value:.4}")
    }
}

/// Removes inverse-conversion noise only when shorter text maps to identical density bits.
/// This never rounds or writes canonical authority; meaningful high precision is retained.
/// The bounded search tries at most twelve decimal places before using round-trip display text.
/// # Errors
/// Returns the existing finite-positive or canvas projection diagnostic.
pub(super) fn authority_numeric_text(
    document: &Document,
    field: PropertyFieldId,
    authority: f64,
) -> Result<String, String> {
    numeric_text_with_equivalence(document, field, authority, &|restored| {
        restored.to_bits() == authority.to_bits()
    })
}

/// Shortens a channel readback only when it also reproduces every receiver's persisted density delta.
/// Named and All scopes identify their real receivers; direct document-base formatting remains strict.
/// # Errors
/// Returns existing numeric/canvas diagnostics; no canonical field is edited.
pub(super) fn channel_authority_numeric_text(
    document: &Document,
    field: PropertyFieldId,
    authority: f64,
    channels: &[ChannelId],
) -> Result<String, String> {
    numeric_text_with_equivalence(document, field, authority, &|restored| {
        if restored.to_bits() == authority.to_bits() {
            return true;
        }
        if field != PropertyFieldId::Density || channels.is_empty() {
            return false;
        }
        let delta = restored - document.pattern_settings().density.density;
        channels.iter().all(|id| {
            let Some(channel) = document
                .channel_topology()
                .and_then(|t| t.channels().iter().find(|c| c.id == *id))
            else {
                return false;
            };
            let Ok(effective) = document.effective_channel_pattern(*id) else {
                return false;
            };
            effective.density.density.to_bits() == authority.to_bits()
                && channel
                    .pattern_instance
                    .layout_delta
                    .density
                    .as_ref()
                    .map_or(0.0, |d| d.density_delta)
                    .to_bits()
                    == delta.to_bits()
        })
    })
}

/// Tries a bounded sequence of shorter display aliases under the caller's exact authority proof.
/// # Errors
/// Returns existing finite-positive/canvas diagnostics without mutating document state.
fn numeric_text_with_equivalence(
    document: &Document,
    field: PropertyFieldId,
    authority: f64,
    equivalent: &dyn Fn(f64) -> bool,
) -> Result<String, String> {
    let value = artist_numeric_value(document, field, authority)?;
    if field == PropertyFieldId::Density {
        for decimals in 0..=12 {
            let candidate = format!("{value:.decimals$}");
            let candidate = if candidate.contains('.') {
                candidate.trim_end_matches('0').trim_end_matches('.')
            } else {
                &candidate
            };
            if let Ok(number) = candidate.parse::<f64>()
                && let Ok(restored) = authority_numeric_value(document, field, number)
                && equivalent(restored)
            {
                return Ok(candidate.to_owned());
            }
        }
    }
    Ok(inspector_numeric_text(field, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use toniator_domain::{CanvasSpec, SourceReference};

    /// Removes reciprocal display noise while preserving every representable canonical density bit.
    /// High precision survives whenever it represents distinct authority; formatting never edits a document.
    /// # Panics
    /// Panics if simple sizes grow arithmetic tails or genuine precision changes on display round trip.
    #[test]
    fn feature_size_short_text_requires_identical_density_authority() {
        for (width, height) in [(1024.0, 1024.0), (900.0, 620.0), (1140.0, 855.0)] {
            let document = Document::new_default_document(
                CanvasSpec { width, height },
                SourceReference::Unassigned,
            )
            .unwrap();
            let before = document.clone();
            for (size, expected) in [(3.0, "3"), (0.01, "0.01"), (0.1, "0.1"), (3.125, "3.125")] {
                let density =
                    authority_numeric_value(&document, PropertyFieldId::Density, size).unwrap();
                let text =
                    authority_numeric_text(&document, PropertyFieldId::Density, density).unwrap();
                assert_eq!(text, expected);
                let restored = authority_numeric_value(
                    &document,
                    PropertyFieldId::Density,
                    text.parse().unwrap(),
                )
                .unwrap();
                assert_eq!(restored.to_bits(), density.to_bits());
            }
            for size in [1.2345678901234567, 3.000000000000001, 0.010000000000000007] {
                let density =
                    authority_numeric_value(&document, PropertyFieldId::Density, size).unwrap();
                let text =
                    authority_numeric_text(&document, PropertyFieldId::Density, density).unwrap();
                let restored = authority_numeric_value(
                    &document,
                    PropertyFieldId::Density,
                    text.parse().unwrap(),
                )
                .unwrap();
                assert_eq!(restored.to_bits(), density.to_bits(), "{size}: {text}");
                if density.to_bits()
                    != authority_numeric_value(&document, PropertyFieldId::Density, 3.0)
                        .unwrap()
                        .to_bits()
                {
                    assert_ne!(text, "3");
                }
            }
            assert_eq!(document, before);
            assert_eq!(
                authority_numeric_text(&document, PropertyFieldId::DensityAspect, 1.23456789)
                    .unwrap(),
                "1.2346"
            );
        }
    }
}

#[cfg(test)]
mod channel_roundtrip_tests {
    use super::*;
    use toniator_domain::{CanvasSpec, SourceReference};

    /// Reproduces the saved128×72/base100/delta−66.66666666666666 package regression.
    /// Both named and All scopes display3 while preserving exact stored deltas and meaningful precision.
    /// # Panics
    /// Panics if base+delta arithmetic leaks into display or a short alias changes persisted intent.
    #[test]
    fn saved_channel_delta_roundtrip_displays_three_without_editing_authority() {
        let original = Document::new_default_document(
            CanvasSpec {
                width: 128.0,
                height: 72.0,
            },
            SourceReference::Unassigned,
        )
        .unwrap();
        let all = original
            .channel_topology()
            .unwrap()
            .channels()
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>();
        for receivers in [vec![all[0]], all.clone()] {
            for size in [3.0, 3.000000000000002, 1.2345678901234567] {
                let mut doc = original.clone();
                let target = authority_numeric_value(&doc, PropertyFieldId::Density, size).unwrap();
                for &id in &receivers {
                    let mut desired = doc.effective_channel_pattern(id).unwrap().density;
                    desired.density = target;
                    doc = doc
                        .apply_command(&doc.set_channel_density_for_effective(id, desired).unwrap())
                        .unwrap()
                        .0;
                }
                let before = doc.clone();
                let authority = doc
                    .effective_channel_pattern(receivers[0])
                    .unwrap()
                    .density
                    .density;
                let text = channel_authority_numeric_text(
                    &doc,
                    PropertyFieldId::Density,
                    authority,
                    &receivers,
                )
                .unwrap();
                if size == 3.0 {
                    assert_eq!(text, "3");
                    assert_eq!(doc.pattern_settings().density.density, 100.0);
                }
                let restored =
                    authority_numeric_value(&doc, PropertyFieldId::Density, text.parse().unwrap())
                        .unwrap();
                for &id in &receivers {
                    let channel = doc
                        .channel_topology()
                        .unwrap()
                        .channels()
                        .iter()
                        .find(|c| c.id == id)
                        .unwrap();
                    let delta = channel
                        .pattern_instance
                        .layout_delta
                        .density
                        .as_ref()
                        .unwrap()
                        .density_delta;
                    assert_eq!(
                        (restored - doc.pattern_settings().density.density).to_bits(),
                        delta.to_bits()
                    );
                }
                assert_eq!(doc, before);
            }
        }
    }
}
