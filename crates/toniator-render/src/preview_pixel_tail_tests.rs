//! Exact and bounded-cancellation witnesses for the shared final preview pixel tail.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Compares fused completion/backing/quantization with the independent ordinary three-pass path.
/// The irregular extent crosses multiple fixed chunk boundaries, including a final partial chunk.
/// # Panics
/// Panics if any RGB, CMYK, source-over, backing, alpha or grayscale output byte changes.
#[test]
fn preview_pixel_tail_fused_matches_ordinary_passes() {
    let width = 521;
    let height = 7;
    let pixels: Vec<_> = (0..width * height)
        .map(|index| {
            let alpha = f64::from(index % 257) / 256.0;
            let red = alpha * f64::from(index % 17) / 16.0;
            let green = if index % 3 == 0 {
                red
            } else {
                alpha * f64::from(index % 19) / 18.0
            };
            let blue = if index % 5 == 0 {
                green
            } else {
                alpha * f64::from(index % 23) / 22.0
            };
            PremultipliedLinearPixel {
                red,
                green,
                blue,
                alpha,
            }
        })
        .collect();
    for model in [
        None,
        Some(HalftoneChannelModel::Rgb),
        Some(HalftoneChannelModel::Cmyk),
        Some(HalftoneChannelModel::SourceColorAlpha),
    ] {
        for background in [
            RasterBackground::Transparent,
            RasterBackground::OpaqueWhite,
            RasterBackground::OpaqueBlack,
        ] {
            let mut ordinary = pixels.clone();
            if let Some(model) = model {
                finish_model_composition(model, &mut ordinary, &|| false).unwrap();
            }
            apply_background(&mut ordinary, background, &|| false).unwrap();
            let expected = pixels_from_linear(width, height, ordinary, &|| false).unwrap();
            let actual =
                finish_preview_pixels(width, height, model, background, pixels.clone(), &|| false)
                    .unwrap();
            assert_eq!(actual, expected);
        }
    }
}

/// Preserves the previous sRGB scalar equation across endpoints, every byte boundary and neighbors.
/// # Panics
/// Panics if endpoint elision or equal-component reuse alters any checked quantized byte.
#[test]
fn preview_pixel_tail_quantization_endpoints_and_boundaries_are_exact() {
    let mut values = vec![-1.0, -0.0, 0.0, f64::from_bits(1), 1.0, 2.0];
    for index in 0..=255 {
        let srgb = (f64::from(index) + 0.5) / 255.0;
        let linear = srgb_to_linear(srgb);
        values.extend([linear.next_down(), linear, linear.next_up()]);
    }
    for value in values {
        let expected = (linear_to_srgb(value) * 255.0).round() as u8;
        assert_eq!(quantize_srgb(value), expected);
        for alpha in [0.0, 0.25, 1.0] {
            let pixel = PremultipliedLinearPixel {
                red: value * alpha,
                green: value * alpha,
                blue: value * alpha,
                alpha,
            };
            let expected = if alpha == 0.0 {
                0
            } else {
                (linear_to_srgb(pixel.red / alpha) * 255.0).round() as u8
            };
            assert_eq!(
                quantized_plate_pixel(pixel),
                [expected, expected, expected, quantize_linear(alpha)]
            );
        }
    }
}

/// Cancels at the final check after one completed chunk, rejecting the private result before return.
/// # Panics
/// Panics if the fused tail omits its completion poll or publishes any canceled bytes.
#[test]
fn preview_pixel_tail_checks_cancellation_at_completion() {
    let calls = AtomicUsize::new(0);
    let pixels = vec![background_pixel(RasterBackground::OpaqueWhite); 64];
    let error = finish_preview_pixels(
        64,
        1,
        Some(HalftoneChannelModel::Cmyk),
        RasterBackground::OpaqueWhite,
        pixels,
        &|| calls.fetch_add(1, Ordering::Relaxed) != 0,
    )
    .unwrap_err();
    assert_eq!(error.path(), "evaluation.cancelled");
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
