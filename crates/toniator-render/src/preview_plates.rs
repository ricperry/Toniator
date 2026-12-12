//! Accepted, bounded pre-opacity pixels for the ordinary Accurate preview consumer.
use super::*;
use std::sync::Mutex;

/// Optional exact local paint retained for one preview target, never canonical geometry authority.
/// Strong immutable owners prevent pointer recycling; candidates become reusable only on acceptance.
/// Pixel capacity is capped at 128 MiB by the public consumer, with at most eight plate keys and
/// 4096 ordered outputs per key. Larger targets or metadata use ordinary uncached rendering.
#[derive(Clone, Default)]
pub struct PreviewPlateCache {
    state: Arc<Mutex<PlateStorage>>,
    reused: usize,
}

/// Shared optional storage lets allocation recovery evict every accepted snapshot at once.
#[derive(Default)]
struct PlateStorage {
    frame: Option<PlateFrame>,
    plates: Vec<Plate>,
    bytes: usize,
}

impl PreviewPlateCache {
    /// Returns actual local raster hits in the invocation that produced this candidate.
    pub fn reused_plates(&self) -> usize {
        self.reused
    }

    /// Returns retained pixel capacity, excluding bounded keys and allocator metadata.
    /// Allocation recovery may evict these optional pixels through another accepted snapshot.
    pub fn retained_pixel_bytes(&self) -> usize {
        self.state.lock().map_or(0, |state| state.bytes)
    }

    /// Leases one exact immutable plane without retaining a whole accepted snapshot's pixel set.
    /// Poisoned optional metadata declines reuse; no scene, paint or accepted final raster changes.
    fn lease(&self, frame: &PlateFrame, owner: &RenderLayer) -> Option<PlateLease> {
        let state = self.state.lock().ok()?;
        if state.frame.as_ref() != Some(frame) {
            return None;
        }
        state
            .plates
            .iter()
            .find(|plate| same_owner(&plate.owner, owner, plate.pixels.is_coverage()))
            .map(|plate| PlateLease {
                pixels: plate.pixels.clone(),
                charges: plate.charges,
            })
    }

    /// Drops optional accepted planes across all snapshots while preserving accepted final pixels.
    /// Even poisoned metadata can be safely discarded because it has no domain authority.
    fn evict(&self) {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = PlateStorage::default();
    }
}

/// One bounded-duration reader, released before an ordinary allocation-recovery attempt.
struct PlateLease {
    pixels: PlatePixels,
    charges: PlateCharges,
}

/// Complete pixel frame and resource contract; presentation backing does not alter local paint.
#[derive(Clone, PartialEq, Eq)]
struct PlateFrame {
    canvas: [u64; 2],
    extent: [u32; 2],
    transform: [u64; 5],
    model: Option<HalftoneChannelModel>,
    limits: RasterizationLimits,
    antialiasing: RasterAntialiasing,
}

/// One successful layer's exact paint/coverage and immutable semantic owners.
/// RGBA excludes only channel opacity; proven opaque coverage also excludes solid RGB components.
#[derive(Clone)]
struct Plate {
    owner: RenderLayer,
    pixels: PlatePixels,
    charges: PlateCharges,
}

/// Exact immutable local paint, using one scalar only for a certified once-emitted opaque union.
#[derive(Clone)]
enum PlatePixels {
    Rgba(Arc<Vec<PremultipliedLinearPixel>>),
    Coverage(Arc<Vec<f64>>),
}

impl PlatePixels {
    /// Identifies geometry-only storage whose current opaque solid color is applied at composition.
    fn is_coverage(&self) -> bool {
        matches!(self, Self::Coverage(_))
    }

    /// Counts actual retained scalar or full-pixel capacity against the one-target byte allowance.
    fn bytes(&self) -> usize {
        match self {
            Self::Rgba(pixels) => {
                pixels.capacity() * std::mem::size_of::<PremultipliedLinearPixel>()
            }
            Self::Coverage(values) => values.capacity() * std::mem::size_of::<f64>(),
        }
    }

    /// Reconstructs compact sources with the current opaque paint before shared opacity/composition.
    /// RGBA storage retains its original strict paint ownership; no fractional/sampled paint is decoded.
    /// # Errors
    /// Returns the shared composition cancellation or dimension diagnostic.
    fn compose(
        &self,
        model: Option<HalftoneChannelModel>,
        destination: &mut [PremultipliedLinearPixel],
        color: &ColorValue,
        opacity: f64,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), RenderError> {
        match (self, model) {
            (Self::Rgba(pixels), Some(model)) => {
                compose_model_plate(model, destination, pixels, opacity, cancelled)
            }
            (Self::Rgba(pixels), None) => {
                compose_source_over_plate(destination, pixels, opacity, cancelled)
            }
            (Self::Coverage(values), Some(model)) => {
                compose_model_source(model, destination, values, opacity, cancelled, |coverage| {
                    opaque_coverage_pixel(*coverage, color)
                })
            }
            (Self::Coverage(values), None) => {
                compose_source_over_source(destination, values, opacity, cancelled, |coverage| {
                    opaque_coverage_pixel(*coverage, color)
                })
            }
        }
    }
}

/// Successful request-wide resource consumption, including failed attempts and logical progress.
#[derive(Clone, Copy)]
struct PlateCharges {
    edges: usize,
    boolean: usize,
    spatial: usize,
    units: usize,
    spatial_start: usize,
}

impl PlateCharges {
    /// Captures remaining shared allowances and completed units at a layer boundary.
    fn snapshot(work: &RasterWork<'_>) -> Self {
        Self {
            edges: work.remaining_edges,
            boolean: work.remaining_boolean_operations,
            spatial: work.remaining_spatial_certificate_bytes,
            units: work.completed_units,
            spatial_start: work.remaining_spatial_certificate_bytes,
        }
    }

    /// Converts boundary snapshots into actual successful layer cost, including any checked retries.
    fn consumed(self, work: &RasterWork<'_>) -> Self {
        Self {
            edges: self.edges - work.remaining_edges,
            boolean: self.boolean - work.remaining_boolean_operations,
            spatial: self.spatial - work.remaining_spatial_certificate_bytes,
            units: work.completed_units - self.units,
            spatial_start: self.spatial_start,
        }
    }

    /// Replays successful layer charges before using its paint, preserving cumulative request bounds.
    /// The omission budget is already certified for this exact layer/frame and is layer-local.
    /// # Errors
    /// Returns cancellation; insufficient allowance or changed optional-certificate conditions
    /// decline reuse without spending any budget so the ordinary consumer remains diagnostic authority.
    fn replay(self, work: &mut RasterWork<'_>) -> Result<bool, RenderError> {
        work.check()?;
        if work.remaining_edges < self.edges
            || work.remaining_boolean_operations < self.boolean
            || work.remaining_spatial_certificate_bytes != self.spatial_start
        {
            return Ok(false);
        }
        work.remaining_edges -= self.edges;
        work.remaining_boolean_operations -= self.boolean;
        work.remaining_spatial_certificate_bytes -= self.spatial;
        work.completed_units = work.completed_units.saturating_add(self.units);
        (work.report_progress)(work.completed_units.min(work.total_units), work.total_units);
        Ok(true)
    }
}

/// Compares ordered strong geometry/paint/partition owners and exact visible channel paint.
/// Opacity is applied during composition. Only opaque coverage may change its solid RGB components;
/// alpha, sampled paint, visibility and every geometry/partition owner retain their original key.
fn same_owner(saved: &RenderLayer, current: &RenderLayer, coverage: bool) -> bool {
    let color = |layer: &RenderLayer| {
        [
            layer.color.red.to_bits(),
            layer.color.green.to_bits(),
            layer.color.blue.to_bits(),
            layer.color.alpha.to_bits(),
        ]
    };
    saved.channel_id == current.channel_id
        && saved.visible == current.visible
        && (color(saved) == color(current)
            || (coverage && saved.color.alpha == 1.0 && current.color.alpha == 1.0))
        && saved.outputs.len() == current.outputs.len()
        && saved.outputs.iter().zip(&current.outputs).all(|(a, b)| {
            a.output_layer_id == b.output_layer_id
                && Arc::ptr_eq(&a.geometry, &b.geometry)
                && match (&a.primitive_paints, &b.primitive_paints) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                }
                && a.has_disjoint_cell_partition() == b.has_disjoint_cell_partition()
        })
}

/// Copies only immutable output handles with fallible metadata reservation for optional retention.
/// Refusal or unusually large output metadata selects the ordinary nonretained layer route.
fn owned_layer(layer: &RenderLayer) -> Option<RenderLayer> {
    if layer.outputs.len() > 4096 {
        return None;
    }
    let mut outputs = Vec::new();
    outputs.try_reserve_exact(layer.outputs.len()).ok()?;
    outputs.extend(layer.outputs.iter().cloned());
    Some(RenderLayer {
        channel_id: layer.channel_id,
        visible: layer.visible,
        color: layer.color.clone(),
        opacity: layer.opacity,
        outputs,
    })
}

/// Rasterizes eligible opaque paint directly to exact coverage, otherwise preserving full RGBA.
/// Coverage remains pre-opacity even without retention; the caller selects composition opacity.
/// # Errors
/// Returns the ordinary layer's checked geometry, resource, cancellation or allocation diagnostics.
fn rasterize_plate(
    layer: &RenderLayer,
    width: u32,
    height: u32,
    transform: PreviewTransform,
    compact: bool,
    work: &mut RasterWork<'_>,
) -> Result<PlatePixels, RenderError> {
    if compact
        && let Some(values) = area_raster::rasterize_area_coverage_layer(
            layer,
            width,
            height,
            CanonicalRasterTransform::preview(transform),
            Some([
                transform.offset_x,
                transform.offset_y,
                transform.right,
                transform.bottom,
            ]),
            work,
        )?
    {
        return Ok(PlatePixels::Coverage(Arc::new(values)));
    }
    rasterize_layer_with_transform(layer, width, height, transform, work)
        .map(|pixels| PlatePixels::Rgba(Arc::new(pixels)))
}

/// Runs the shared preview raster with a fallible, bounded optional pixel-retention policy.
/// Each miss uses the existing complete layer consumer at opacity one; hits replay its successful
/// resource charges. All channels compose in authored order. Refused retention falls back to the
/// ordinary raster path. Typed allocation refusal evicts optional accepted pixels and retries once
/// without retention under the same remaining work allowances; other failures preserve the cache.
/// # Errors
/// Returns ordinary target, materialization, resource, allocation or cancellation diagnostics.
pub(super) fn rasterize(
    original: &RenderScene,
    target: PreviewRasterTarget,
    limits: RasterizationLimits,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: &(dyn Fn(usize, usize) + Sync),
    accepted: Option<&PreviewPlateCache>,
    max_bytes: usize,
) -> Result<(RasterSurface, PreviewPlateCache), RenderError> {
    let mut work = RasterWork::with_progress(
        limits,
        output_antialiasing(original.model, RasterAntialiasing::On),
        is_cancelled,
        raster_progress_unit_count(original),
        report_progress,
    );
    match rasterize_once(original, target, limits, accepted, max_bytes, &mut work) {
        Err(error)
            if max_bytes != 0
                && matches!(
                    error.path(),
                    "raster.allocation" | "raster.buffer.allocation" | "materialization.allocation"
                ) =>
        {
            // The failed invocation has already released its candidate planes and leases.
            work.check()?;
            if let Some(accepted) = accepted {
                accepted.evict();
            }
            // Actual failed work remains charged. Suppress only progress already emitted.
            work.suppressed_retry_units = work.completed_units;
            rasterize_once(original, target, limits, None, 0, &mut work)
        }
        result => result,
    }
}

/// Runs one preview attempt under shared request allowances and private candidate ownership.
/// # Errors
/// Returns original raster/materialization diagnostics; the caller alone classifies allocation retry.
fn rasterize_once(
    original: &RenderScene,
    target: PreviewRasterTarget,
    limits: RasterizationLimits,
    accepted: Option<&PreviewPlateCache>,
    max_bytes: usize,
    work: &mut RasterWork<'_>,
) -> Result<(RasterSurface, PreviewPlateCache), RenderError> {
    let is_cancelled = work.is_cancelled;
    let prepared_scene = materialization::prepare_scene(original, is_cancelled)?;
    let scene = prepared_scene.as_ref();
    let transform = PreviewTransform::for_scene(scene, target);
    let coordinates = [
        transform.scale,
        transform.offset_x,
        transform.offset_y,
        transform.right,
        transform.bottom,
    ];
    if !coordinates.iter().all(|value| value.is_finite()) {
        return Err(RenderError::new(
            "preview.target",
            "resolved viewport transform exceeds finite raster coordinates",
        ));
    }
    let width = target.width;
    let height = target.height;
    let antialiasing = output_antialiasing(scene.model, RasterAntialiasing::On);
    let frame = PlateFrame {
        canvas: [scene.canvas.width.to_bits(), scene.canvas.height.to_bits()],
        extent: [width, height],
        transform: coordinates.map(f64::to_bits),
        model: scene.model,
        limits,
        antialiasing,
    };
    let mut candidate = PlateStorage {
        frame: Some(frame.clone()),
        ..Default::default()
    };
    let mut reused = 0;
    work.preview_clip = Some(transform);
    work.check()?;
    let mut pixels = match scene.model {
        Some(model) => begin_model_composition(model, width, height)?,
        None => begin_source_over_composition(width, height)?,
    };
    for (owner, layer) in original.layers.iter().zip(&scene.layers) {
        work.check()?;
        // Hidden layers have zero raster work and contribute transparent black in every model.
        if !layer.visible {
            continue;
        }
        let hit = accepted.and_then(|cache| cache.lease(&frame, owner));
        let compact = max_bytes != 0
            && work.antialiasing == RasterAntialiasing::On
            && area_raster::opaque_area_layer_eligible(layer, work)?;
        let pixel_size = if compact {
            std::mem::size_of::<f64>()
        } else {
            std::mem::size_of::<PremultipliedLinearPixel>()
        };
        let plane_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(pixel_size));
        let retention_owner = if candidate.plates.len() < 8
            && plane_bytes.is_some_and(|bytes| bytes <= max_bytes.saturating_sub(candidate.bytes))
            && candidate.plates.try_reserve(1).is_ok()
        {
            owned_layer(owner)
        } else {
            None
        };
        let reusable_hit = match hit {
            Some(plate) if retention_owner.is_some() && plate.charges.replay(work)? => Some(plate),
            _ => None,
        };
        let (plate_pixels, opacity, retained) = match (retention_owner, reusable_hit) {
            (Some(owner), Some(plate)) => {
                reused += 1;
                (
                    plate.pixels.clone(),
                    layer.opacity,
                    Some(Plate {
                        owner,
                        pixels: plate.pixels.clone(),
                        charges: plate.charges,
                    }),
                )
            }
            (Some(owner), None) => {
                if let Some(mut local) = owned_layer(layer) {
                    let started = PlateCharges::snapshot(work);
                    // Materialized geometry may differ from key owners; both remain immutable.
                    local.opacity = 1.0;
                    let plane = rasterize_plate(&local, width, height, transform, compact, work)?;
                    let retained = Plate {
                        owner,
                        pixels: plane.clone(),
                        charges: started.consumed(work),
                    };
                    (plane, layer.opacity, Some(retained))
                } else {
                    let plane = rasterize_plate(layer, width, height, transform, compact, work)?;
                    let opacity = if plane.is_coverage() {
                        layer.opacity
                    } else {
                        1.0
                    };
                    (plane, opacity, None)
                }
            }
            _ => {
                let plane = rasterize_plate(layer, width, height, transform, compact, work)?;
                let opacity = if plane.is_coverage() {
                    layer.opacity
                } else {
                    1.0
                };
                (plane, opacity, None)
            }
        };
        plate_pixels.compose(
            scene.model,
            &mut pixels,
            &layer.color,
            opacity,
            is_cancelled,
        )?;
        if let Some(plate) = retained {
            let bytes = plate.pixels.bytes();
            if bytes <= max_bytes.saturating_sub(candidate.bytes) {
                candidate.bytes += bytes;
                candidate.plates.push(plate);
            }
        }
    }
    let surface = if max_bytes != 0 {
        let surface = finish_preview_pixels(
            width,
            height,
            scene.model,
            target.background(),
            pixels,
            is_cancelled,
        )?;
        // All three original logical phases complete together; never report a fused phase early.
        work.parallel_phase();
        work.parallel_phase();
        work.parallel_phase();
        surface
    } else {
        if let Some(model) = scene.model {
            finish_model_composition(model, &mut pixels, is_cancelled)?;
        }
        work.parallel_phase();
        apply_background(&mut pixels, target.background(), is_cancelled)?;
        work.parallel_phase();
        let surface = pixels_from_linear(width, height, pixels, is_cancelled)?;
        work.parallel_phase();
        surface
    };
    work.check()?;
    Ok((
        surface,
        PreviewPlateCache {
            state: Arc::new(Mutex::new(candidate)),
            reused,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use toniator_domain::PatternMechanismId;
    use toniator_geometry::{FamilySiteId, FamilySiteProvenance, SiteScope};

    /// Compares storage ownership across either exact pixel representation.
    fn shares_plane(a: &PlatePixels, b: &PlatePixels) -> bool {
        match (a, b) {
            (PlatePixels::Rgba(a), PlatePixels::Rgba(b)) => Arc::ptr_eq(a, b),
            (PlatePixels::Coverage(a), PlatePixels::Coverage(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Supplies overlapping, off-canvas and tiny circles in ordinary canonical order.
    fn marks() -> Vec<CanonicalMark> {
        [
            (2.25, 2.75, 2.1),
            (3.0, 3.5, 1.8),
            (-0.3, 7.0, 1.0),
            (9.5, 1.0, 0.01),
        ]
        .into_iter()
        .enumerate()
        .map(|(ordinal, (x, y, radius))| CanonicalMark::Circle {
            source_site_id: FamilySiteId {
                mechanism_id: PatternMechanismId(1),
                ordinal,
            },
            center: Point2::new(x, y),
            radius,
            scope: SiteScope::Canvas,
            provenance: FamilySiteProvenance::Random {
                candidate_ordinal: ordinal,
                accepted_ordinal: ordinal,
                exclusion_neighbor_ordinal: None,
            },
            fill_rule: CanonicalFillRule::NonZero,
        })
        .collect()
    }

    /// Builds two solid plates or one ordered source-colored plate under the real scene admission.
    /// # Panics
    /// Panics only if the deterministic finite fixture violates the current render contract.
    fn scene(model: Option<HalftoneChannelModel>) -> RenderScene {
        let colors = [
            ColorValue {
                red: 0.1,
                green: 0.4,
                blue: 0.8,
                alpha: 1.0,
            },
            ColorValue {
                red: 0.9,
                green: 0.2,
                blue: 0.1,
                alpha: 0.4,
            },
        ];
        let layers = if model == Some(HalftoneChannelModel::SourceColorAlpha) {
            vec![
                RenderLayer::new_source_color_geometry(
                    ChannelId(1),
                    true,
                    0.65,
                    marks(),
                    vec![
                        colors[0].clone(),
                        ColorValue {
                            alpha: 1.0,
                            ..colors[1].clone()
                        },
                        colors[0].clone(),
                        ColorValue {
                            alpha: 1.0,
                            ..colors[1].clone()
                        },
                    ],
                )
                .unwrap(),
            ]
        } else {
            colors
                .into_iter()
                .enumerate()
                .map(|(id, color)| {
                    RenderLayer::new(
                        ChannelId(id as u64 + 1),
                        true,
                        color,
                        0.65,
                        GeometryOutput::CanonicalMarks(marks()),
                    )
                    .unwrap()
                })
                .collect()
        };
        match model {
            Some(model) => RenderScene::new_modeled(
                CanvasSpec {
                    width: 10.0,
                    height: 8.0,
                },
                "plate-family".into(),
                "plate-realization".into(),
                model,
                layers,
            )
            .unwrap(),
            None => RenderScene::new(
                CanvasSpec {
                    width: 10.0,
                    height: 8.0,
                },
                "plate-family".into(),
                "plate-realization".into(),
                layers,
            )
            .unwrap(),
        }
    }

    /// Produces candidate plates through the public-equivalent bounded preview route.
    /// # Panics
    /// Panics if the finite witness fails ordinary raster admission.
    fn cached(
        scene: &RenderScene,
        target: PreviewRasterTarget,
        cache: &PreviewPlateCache,
    ) -> (RasterSurface, PreviewPlateCache) {
        rasterize(
            scene,
            target,
            RasterizationLimits::default(),
            &|| false,
            &ignore_raster_progress,
            Some(cache),
            128 * 1024 * 1024,
        )
        .unwrap()
    }

    /// Checks true hits across zero/fractional/full opacity, all compositors and fit/crop backgrounds.
    /// Cached planes must preserve exact RGBA, original owners and each untouched channel.
    /// # Panics
    /// Panics on a false miss/hit, altered native output byte, mutation or lost owner.
    #[test]
    fn preview_plates_exact_opacity_and_partial_owner_reuse() {
        for model in [
            None,
            Some(HalftoneChannelModel::Rgb),
            Some(HalftoneChannelModel::Cmyk),
            Some(HalftoneChannelModel::SourceColorAlpha),
        ] {
            for target in [
                PreviewRasterTarget::new(24, 24).unwrap(),
                PreviewRasterTarget::for_viewport(20, 16, 1.25, 0.75, 2.0).unwrap(),
            ] {
                for background in [
                    RasterBackground::Transparent,
                    RasterBackground::OpaqueBlack,
                    RasterBackground::OpaqueWhite,
                ] {
                    let target = target.with_background(background);
                    let mut scene = scene(model);
                    let (cold, mut cache) = cached(&scene, target, &PreviewPlateCache::default());
                    assert_eq!(cold, rasterize_preview(&scene, target).unwrap());
                    assert_eq!(cache.reused_plates(), 0);
                    for opacity in [0.0, 0.25, 1.0, 0.0, 0.65] {
                        scene.layers[0].opacity = opacity;
                        let (actual, next) = cached(&scene, target, &cache);
                        assert_eq!(actual, rasterize_preview(&scene, target).unwrap());
                        assert_eq!(next.reused_plates(), scene.layers.len());
                        assert!(shares_plane(
                            &cache.state.lock().unwrap().plates[0].pixels,
                            &next.state.lock().unwrap().plates[0].pixels
                        ));
                        cache = next;
                    }
                    let count = scene.layers.len();
                    scene.layers[0].outputs[0].geometry =
                        Arc::new(GeometryOutput::CanonicalMarks(marks()));
                    let (actual, next) = cached(&scene, target, &cache);
                    assert_eq!(actual, rasterize_preview(&scene, target).unwrap());
                    assert_eq!(next.reused_plates(), count - 1);
                    let weak = Arc::downgrade(&scene.layers[0].outputs[0].geometry);
                    drop(scene);
                    assert!(weak.upgrade().is_some());
                    drop(next);
                    assert!(weak.upgrade().is_none());
                }
            }
        }
    }

    /// Exercises key boundaries independently rather than relying on scene fingerprint changes.
    /// # Panics
    /// Panics if color/paint alpha, visibility, ordered payload/paint/partition owners or target drift reuse.
    #[test]
    fn preview_plates_exact_keys_and_retention_fallback() {
        let original = scene(Some(HalftoneChannelModel::Cmyk));
        let target = PreviewRasterTarget::new(24, 24).unwrap();
        let (_, cache) = cached(&original, target, &PreviewPlateCache::default());
        for change in 0..6 {
            let mut scene = original.clone();
            match change {
                0 => scene.layers[0].visible = false,
                1 => scene.layers[0].color.alpha = 0.3,
                2 => scene.layers[0].color.red = 0.5,
                3 => scene.layers[0].outputs[0].output_layer_id.0 += 1,
                4 => scene.layers[0].channel_id = ChannelId(99),
                _ => {
                    scene.layers[0].outputs[0].cell_partition_geometry =
                        Some(Arc::clone(&scene.layers[0].outputs[0].geometry))
                }
            }
            let (actual, next) = cached(&scene, target, &cache);
            assert_eq!(next.reused_plates(), if change == 2 { 2 } else { 1 });
            if !scene.layers[0].visible {
                assert_eq!(
                    next.retained_pixel_bytes(),
                    cache.state.lock().unwrap().plates[1].pixels.bytes()
                );
            }
            assert_eq!(actual, rasterize_preview(&scene, target).unwrap());
        }
        let changed_target = PreviewRasterTarget::for_viewport(24, 24, 0.0, 0.0, 2.0).unwrap();
        assert_eq!(
            cached(&original, changed_target, &cache).1.reused_plates(),
            0
        );
        let (fallback, refused) = rasterize(
            &original,
            target,
            RasterizationLimits::default(),
            &|| false,
            &ignore_raster_progress,
            Some(&cache),
            1,
        )
        .unwrap();
        assert_eq!(fallback, rasterize_preview(&original, target).unwrap());
        assert_eq!(refused.retained_pixel_bytes(), 0);
        let (_, partial) = rasterize(
            &original,
            target,
            RasterizationLimits::default(),
            &|| false,
            &ignore_raster_progress,
            Some(&cache),
            24 * 24 * 32,
        )
        .unwrap();
        assert_eq!(partial.state.lock().unwrap().plates.len(), 1);
        assert_eq!(partial.reused_plates(), 1);
        assert_eq!(partial.retained_pixel_bytes(), 24 * 24 * 8);
        let mut sampled = scene(Some(HalftoneChannelModel::SourceColorAlpha));
        let (_, sampled_cache) = cached(&sampled, target, &PreviewPlateCache::default());
        sampled.layers[0].outputs[0].primitive_paints = Some(Arc::new(vec![
            ColorValue {
                red: 0.2,
                green: 0.3,
                blue: 0.4,
                alpha: 1.0
            };
            marks().len()
        ]));
        let (actual, changed) = cached(&sampled, target, &sampled_cache);
        assert_eq!(changed.reused_plates(), 0);
        assert_eq!(actual, rasterize_preview(&sampled, target).unwrap());
    }

    /// Keeps cumulative resources authoritative on partial hits and makes replay refusal a true miss.
    /// # Panics
    /// Panics if a cached channel hides a request-wide edge error, mutates on refusal or publishes after cancel.
    #[test]
    fn preview_plates_limits_replay_and_cancellation_are_transactional() {
        let mut scene = scene(Some(HalftoneChannelModel::Rgb));
        let original = scene.clone();
        let target = PreviewRasterTarget::new(24, 24).unwrap();
        let (_, cache) = cached(&scene, target, &PreviewPlateCache::default());
        let edges: usize = cache
            .state
            .lock()
            .unwrap()
            .plates
            .iter()
            .map(|plate| plate.charges.edges)
            .sum();
        let limits = RasterizationLimits::new(edges).unwrap();
        let (_, strict_cache) = rasterize(
            &scene,
            target,
            limits,
            &|| false,
            &ignore_raster_progress,
            Some(&PreviewPlateCache::default()),
            128 * 1024 * 1024,
        )
        .unwrap();
        scene.layers[1].outputs[0].geometry = Arc::new(GeometryOutput::CanonicalMarks(
            marks().into_iter().chain(marks()).collect(),
        ));
        let expected =
            rasterize_preview_cancellable(&scene, target, limits, &|| false).unwrap_err();
        let actual = rasterize(
            &scene,
            target,
            limits,
            &|| false,
            &ignore_raster_progress,
            Some(&strict_cache),
            128 * 1024 * 1024,
        )
        .err()
        .unwrap();
        assert_eq!(actual, expected);
        let mut work = RasterWork::new(limits, RasterAntialiasing::On, &|| false);
        work.remaining_edges = 0;
        let before = PlateCharges::snapshot(&work);
        assert!(
            !strict_cache.state.lock().unwrap().plates[0]
                .charges
                .replay(&mut work)
                .unwrap()
        );
        assert_eq!(before.boolean, work.remaining_boolean_operations);
        work.remaining_edges = limits.max_flattened_edges();
        work.remaining_spatial_certificate_bytes -= 1;
        assert!(
            !strict_cache.state.lock().unwrap().plates[0]
                .charges
                .replay(&mut work)
                .unwrap()
        );
        let scene = original;
        let cancelled = AtomicBool::new(false);
        let error = rasterize(
            &scene,
            target,
            RasterizationLimits::default(),
            &|| cancelled.load(Ordering::Relaxed),
            &|_, _| {
                cancelled.store(true, Ordering::Relaxed);
            },
            Some(&cache),
            128 * 1024 * 1024,
        )
        .err()
        .unwrap();
        assert_eq!(error.path(), "evaluation.cancelled");
        assert_eq!(
            cached(&scene, target, &cache).1.reused_plates(),
            scene.layers.len()
        );
    }

    /// Reproduces a final allocation refusal while accepted snapshots and private planes coexist.
    /// Retry evicts optional ownership everywhere, retains final authored pixels, suppresses duplicate
    /// progress and preserves actual consumed edge allowances rather than granting another budget.
    /// # Panics
    /// Panics if refusal fails ordinary recovery, retained readers prevent eviction, progress regresses,
    /// or retry accepts geometry beyond the original configured resource allowance.
    #[test]
    fn preview_plates_allocation_refusal_evicts_readers_and_retries_once() {
        let scene = scene(Some(HalftoneChannelModel::Rgb));
        let target = PreviewRasterTarget::new(24, 24).unwrap();
        let expected = rasterize_preview(&scene, target).unwrap();
        let (_, cache) = cached(&scene, target, &PreviewPlateCache::default());
        let reader = cache.clone();
        let plane = match &cache.state.lock().unwrap().plates[0].pixels {
            PlatePixels::Coverage(values) => Arc::downgrade(values),
            PlatePixels::Rgba(_) => panic!("opaque fixture must use compact coverage"),
        };
        let edges: usize = cache
            .state
            .lock()
            .unwrap()
            .plates
            .iter()
            .map(|plate| plate.charges.edges)
            .sum();
        let armed = AtomicBool::new(false);
        let progress = Mutex::new(Vec::new());
        let (actual, recovered) = rasterize(
            &scene,
            target,
            RasterizationLimits::default(),
            &|| false,
            &|completed, total| {
                progress.lock().unwrap().push((completed, total));
                if !armed.swap(true, Ordering::Relaxed) {
                    FAIL_PREVIEW_BUFFER_RESERVATION.with(|flag| flag.set(true));
                }
            },
            Some(&cache),
            128 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(recovered.retained_pixel_bytes(), 0);
        assert_eq!(cache.retained_pixel_bytes(), 0);
        assert_eq!(reader.retained_pixel_bytes(), 0);
        assert!(plane.upgrade().is_none());
        let progress = progress.into_inner().unwrap();
        assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        assert_eq!(progress.last().unwrap().0, progress.last().unwrap().1);
        let armed = AtomicBool::new(false);
        let limits = RasterizationLimits::new(edges).unwrap();
        assert!(rasterize_preview_cancellable(&scene, target, limits, &|| false).is_ok());
        let error = rasterize(
            &scene,
            target,
            limits,
            &|| false,
            &|_, _| {
                if !armed.swap(true, Ordering::Relaxed) {
                    FAIL_PREVIEW_BUFFER_RESERVATION.with(|flag| flag.set(true));
                }
            },
            Some(&PreviewPlateCache::default()),
            128 * 1024 * 1024,
        )
        .err()
        .unwrap();
        assert_eq!(error.path(), "raster.limits.flattened_edges");
        FAIL_PREVIEW_BUFFER_RESERVATION.with(|flag| flag.set(false));
    }

    /// Compares compact decoding with original full RGBA at the f64 boundary, before byte rounding.
    /// The same opaque union must consume identical edge, Boolean, certificate and progress ledgers.
    /// # Panics
    /// Panics if scalar storage changes any premultiplied bit, shared work charge or final coverage.
    #[test]
    fn preview_plates_compact_decodes_original_rgba_bits_and_work() {
        let mut scene = scene(Some(HalftoneChannelModel::Cmyk));
        scene.layers[0].opacity = 1.0;
        let target = PreviewRasterTarget::for_viewport(24, 20, -0.125, 0.75, 2.4).unwrap();
        let transform = PreviewTransform::for_scene(&scene, target);
        for color in [
            ColorValue {
                red: -0.0,
                green: 0.0,
                blue: 1.0,
                alpha: 1.0,
            },
            ColorValue {
                red: 0.123456789012345,
                green: 0.3719736197361,
                blue: 0.967326573821,
                alpha: 1.0,
            },
            ColorValue {
                red: f64::MIN_POSITIVE,
                green: 0.5,
                blue: 1.0 - f64::EPSILON,
                alpha: 1.0,
            },
        ] {
            scene.layers[0].color = color;
            let layer = &scene.layers[0];
            let mut ordinary_work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            ordinary_work.preview_clip = Some(transform);
            let rgba = rasterize_layer_with_transform(layer, 24, 20, transform, &mut ordinary_work)
                .unwrap();
            let mut compact_work = RasterWork::new(
                RasterizationLimits::default(),
                RasterAntialiasing::On,
                &|| false,
            );
            compact_work.preview_clip = Some(transform);
            let compact =
                rasterize_plate(layer, 24, 20, transform, true, &mut compact_work).unwrap();
            let PlatePixels::Coverage(values) = compact else {
                panic!("opaque union must store coverage")
            };
            assert_eq!(values.capacity() * 8, 24 * 20 * 8);
            for (expected, coverage) in rgba.iter().zip(values.iter()) {
                let actual = opaque_coverage_pixel(*coverage, &layer.color);
                let bits = |pixel: &PremultipliedLinearPixel| {
                    [
                        pixel.red.to_bits(),
                        pixel.green.to_bits(),
                        pixel.blue.to_bits(),
                        pixel.alpha.to_bits(),
                    ]
                };
                assert_eq!(bits(&actual), bits(expected));
            }
            assert_eq!(compact_work.remaining_edges, ordinary_work.remaining_edges);
            assert_eq!(
                compact_work.remaining_boolean_operations,
                ordinary_work.remaining_boolean_operations
            );
            assert_eq!(
                compact_work.remaining_spatial_certificate_bytes,
                ordinary_work.remaining_spatial_certificate_bytes
            );
            assert_eq!(compact_work.completed_units, ordinary_work.completed_units);
        }
    }

    /// Proves arbitrary opaque solid RGB/color/opacity edits reuse geometry-only coverage exactly.
    /// Four real retained planes use eight bytes per output pixel each across Fit/crop/backings;
    /// paint alpha changes still decline the compact key and render through original RGBA.
    /// # Panics
    /// Panics on changed original-RGBA pixels, false color hits, or incorrect actual-capacity accounting.
    #[test]
    fn preview_plates_compact_color_edits_and_four_plane_capacity_are_exact() {
        for model in [
            Some(HalftoneChannelModel::Rgb),
            Some(HalftoneChannelModel::Cmyk),
            None,
        ] {
            let mut scene = scene(model);
            scene.layers[1].color.alpha = 1.0;
            for id in [3, 4] {
                let mut extra = scene.layers[0].clone();
                extra.channel_id = ChannelId(id);
                scene.layers.push(extra);
            }
            for target in [
                PreviewRasterTarget::new(31, 27).unwrap(),
                PreviewRasterTarget::for_viewport(24, 20, 0.3, -0.2, 2.5).unwrap(),
            ] {
                for background in [
                    RasterBackground::Transparent,
                    RasterBackground::OpaqueBlack,
                    RasterBackground::OpaqueWhite,
                ] {
                    let target = target.with_background(background);
                    let (cold, mut cache) = cached(&scene, target, &PreviewPlateCache::default());
                    assert_eq!(cold, rasterize_preview(&scene, target).unwrap());
                    assert_eq!(
                        cache.retained_pixel_bytes(),
                        target.width as usize * target.height as usize * 8 * 4
                    );
                    assert!(
                        cache
                            .state
                            .lock()
                            .unwrap()
                            .plates
                            .iter()
                            .all(|plate| plate.pixels.is_coverage())
                    );
                    for (color, opacity) in [
                        (
                            ColorValue {
                                red: 0.0,
                                green: 0.0,
                                blue: 0.0,
                                alpha: 1.0,
                            },
                            0.0,
                        ),
                        (
                            ColorValue {
                                red: 0.281736193,
                                green: 0.942793,
                                blue: 0.3716392,
                                alpha: 1.0,
                            },
                            0.37,
                        ),
                        (
                            ColorValue {
                                red: 1.0,
                                green: 1.0,
                                blue: 1.0,
                                alpha: 1.0,
                            },
                            1.0,
                        ),
                    ] {
                        scene.layers[0].color = color;
                        scene.layers[0].opacity = opacity;
                        let (actual, next) = cached(&scene, target, &cache);
                        assert_eq!(next.reused_plates(), 4);
                        assert_eq!(actual, rasterize_preview(&scene, target).unwrap());
                        assert!(shares_plane(
                            &cache.state.lock().unwrap().plates[0].pixels,
                            &next.state.lock().unwrap().plates[0].pixels
                        ));
                        cache = next;
                    }
                    let mut changed = scene.clone();
                    changed.layers[0].color.alpha = 0.7;
                    let (actual, next) = cached(&changed, target, &cache);
                    assert_eq!(next.reused_plates(), 3);
                    assert!(!next.state.lock().unwrap().plates[0].pixels.is_coverage());
                    assert_eq!(actual, rasterize_preview(&changed, target).unwrap());
                    let (unretained, refused) = rasterize(
                        &scene,
                        target,
                        RasterizationLimits::default(),
                        &|| false,
                        &ignore_raster_progress,
                        Some(&cache),
                        1,
                    )
                    .unwrap();
                    assert_eq!(unretained, rasterize_preview(&scene, target).unwrap());
                    assert_eq!(refused.retained_pixel_bytes(), 0);
                }
            }
        }
        let mut scene = scene(Some(HalftoneChannelModel::Rgb));
        for layer in &mut scene.layers {
            layer.color = ColorValue {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            };
            layer.opacity = 1.0;
        }
        let target = PreviewRasterTarget::new(24, 24).unwrap();
        let (before, cache) = cached(&scene, target, &PreviewPlateCache::default());
        scene.layers[0].color.red = 0.43719;
        let (after, candidate) = cached(&scene, target, &cache);
        assert_eq!(candidate.reused_plates(), 2);
        assert_ne!(before.pixels(), after.pixels());
        assert_eq!(after, rasterize_preview(&scene, target).unwrap());
    }
}
