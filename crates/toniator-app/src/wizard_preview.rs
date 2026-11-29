//! Coordinates private Wizard source projections, cancellation, tickets, and accepted textures.
//! Document/history publication and the main preview remain caller-owned.

use super::*;

/// Selects existing white presentation styling for forced-black studies without changing model authority.
/// Sampled SourceColorAlpha paint keeps its existing gray alpha-viewer backing. Native RGBA stays intact.
pub(super) fn wizard_preview_backdrop_class(document: &Document) -> &'static str {
    if document.channel_model() == Some(HalftoneChannelModel::SourceColorAlpha) {
        PreviewModel::SourceColorAlpha.css_class()
    } else {
        PreviewModel::Cmyk.css_class()
    }
}

/// Updates only the Wizard picture's existing backdrop classes; document and raster bytes remain immutable.
pub(super) fn update_wizard_preview_backdrop(picture: &gtk::Picture, document: &Document) {
    picture.add_css_class("toniator-viewer");
    for model in PreviewModel::ALL {
        picture.remove_css_class(model.css_class());
    }
    picture.add_css_class(wizard_preview_backdrop_class(document));
}

/// Submits the newest wizard draft through an isolated scheduler using the fixed proxy and target.
///
/// A newer request supersedes an older ticket and invalidates obsolete construction admission.
/// The neutral picture never certifies full-document construction or blocks main preview state.
/// Its native RGBA stays transparent; forced-black studies receive white backing only in GTK presentation.
pub(super) fn submit_wizard_preview(state: &Rc<RefCell<AppState>>, epoch: u64) {
    refresh_wizard_tone_help(state, epoch);
    let editing = state
        .borrow()
        .pattern_wizard
        .as_ref()
        .filter(|surface| surface.epoch == epoch)
        .is_some_and(|surface| !surface.gallery_panel.is_visible());
    if editing {
        wizard_validation::request(state, epoch);
    }
    let catalog = state.borrow().catalog.clone();
    {
        let mut app_state = state.borrow_mut();
        let fault_hook = app_state.preview_failure_hook.clone();
        let Some(surface) = app_state
            .pattern_wizard
            .as_mut()
            .filter(|surface| surface.epoch == epoch)
        else {
            return;
        };
        let document = surface.draft.borrow();
        let intent = format!(
            "{}:{:?}",
            private_preview_intent(
                surface.epoch,
                document.revision().0,
                document.document().project_timing().frame_range().start()
            ),
            (surface.gallery_panel.is_visible(), &surface.candidate)
        );
        drop(document);
        if !surface.preview_details.admit(&intent) {
            return;
        }
        if let Some(diagnostic) = take_preview_fault(
            &fault_hook,
            "wizard",
            "prepare",
            surface.picture.paintable().is_some(),
        ) {
            record_wizard_origin_failure(surface, diagnostic);
            return;
        }
        surface.scheduler.cancel_pending();
        surface.preview_submission = None;
        surface.validation.invalidate(
            surface.draft.borrow().document(),
            surface.draft.borrow().revision().0,
        );
        refresh_wizard_action_controls(surface);
        let WizardPreviewSource::Ready { source, .. } = &surface.preview_source else {
            let WizardPreviewSource::Unavailable(error) = &surface.preview_source else {
                unreachable!("wizard preview source has two explicit states")
            };
            record_wizard_origin_failure(
                surface,
                PreviewDiagnostic::new(PreviewOrigin::Preparation, "preview.wizard.source", error),
            );
            return;
        };
        surface.preview_session = None;
        let session = if surface.gallery_panel.is_visible() {
            wizard_candidate_preview_session(
                &surface.initial_document,
                surface.target,
                &catalog,
                surface.candidate.as_deref(),
            )
        } else {
            wizard_preview_session(surface.draft.borrow().document(), surface.target)
        };
        let density_guidance = session.as_ref().ok().and_then(|session| {
            wizard_weighted_mark_preview_guidance(session.document(), surface.target)
        });
        set_wizard_preview_guidance(surface, density_guidance);
        let session = match session {
            Ok(session) => session,
            Err(error) => {
                record_wizard_origin_failure(
                    surface,
                    PreviewDiagnostic::new(
                        PreviewOrigin::Preparation,
                        "preview.wizard.preparation",
                        &error,
                    ),
                );
                return;
            }
        };
        let target = toniator_engine::PreviewRasterTarget::new(
            WIZARD_PREVIEW_TARGET_PX,
            WIZARD_PREVIEW_TARGET_PX,
        )
        .expect("fixed Pattern Wizard preview target is valid")
        .with_background(toniator_engine::RasterBackground::Transparent);
        let snapshot = session.document_evaluation_snapshot();
        let request = EvaluationRequest::with_preview_target(snapshot, source.clone(), target)
            .for_structural_preview();
        match surface.scheduler.submit(request) {
            Ok(ticket) => {
                surface.preview_submission = Some(ticket.value());
                surface.preview_session = Some(session);
                surface.spinner.set_visible(true);
                surface.spinner.start();
                surface
                    .preview_status
                    .set_label("Updating pattern preview…");
            }
            Err(error) => {
                record_wizard_failure(
                    surface,
                    session.document(),
                    PreviewDiagnostic::scheduler(error),
                );
            }
        }
    };
}

/// Updates visible and accessible guidance for the neutral structural preview.
///
/// Weighted Marks describe artwork-driven density, and strict Visible Mark Margin explains why
/// Uniform sizing is unavailable. The document remains outside this presentation helper.
pub(super) fn set_wizard_preview_guidance(surface: &PatternWizardSurface, guidance: Option<&str>) {
    let guidance = guidance.unwrap_or(WIZARD_PREVIEW_DESCRIPTION);
    surface.preview_description.set_label(guidance);
    surface.preview_description.set_tooltip_text(Some(guidance));
    surface
        .preview_description
        .update_property(&[gtk::accessible::Property::Description(guidance)]);
    let picture_description = format!("{WIZARD_PREVIEW_PICTURE_DESCRIPTION} {guidance}");
    surface
        .picture
        .set_tooltip_text(Some(picture_description.as_str()));
    surface
        .picture
        .update_property(&[gtk::accessible::Property::Description(
            picture_description.as_str(),
        )]);
}

/// Previews a gallery candidate in a disposable history without editing the wizard or artwork.
///
/// The catalog and captured channel target remain authoritative. Gallery samples always start
/// from the captured artwork, matching Review; unpublished customization cannot leak into them.
/// With no candidate, the captured artwork's Pattern is previewed.
///
/// # Errors
/// Returns the catalog application or neutral-preview validation error without publishing edits.
pub(super) fn wizard_candidate_preview_session(
    initial_document: &Document,
    target: InspectorTarget,
    catalog: &LayeredPresetCatalog,
    candidate: Option<&str>,
) -> Result<DocumentSession, String> {
    let document = wizard_candidate_document(initial_document, target, catalog, candidate)?;
    wizard_preview_session(&document, target)
}

/// Applies one gallery candidate to a disposable document before neutral preview projection.
///
/// The captured artwork remains authoritative; no candidate or preview state is published to the
/// wizard history or main workspace.
///
/// # Errors
/// Returns catalog or document construction diagnostics without changing the captured document.
pub(super) fn wizard_candidate_document(
    initial_document: &Document,
    target: InspectorTarget,
    catalog: &LayeredPresetCatalog,
    candidate: Option<&str>,
) -> Result<Document, String> {
    let mut preview = DocumentHistory::new(
        DocumentSession::new(initial_document.clone()).map_err(|error| error.to_string())?,
    );
    if let Some(id) = candidate {
        apply_catalog_pattern_candidate(&mut preview, catalog, target, id)?;
    }
    Ok(preview.document().clone())
}

/// Applies one catalog recipe while reusing only a companion bound to a concrete receiving channel.
///
/// CoverCanvas recipes can materialize different finite geometry for the captured document. The
/// catalog remains strict for ordinary callers; this disposable app path probes materialization
/// without a companion, then uses domain structural compatibility to attach the measurement while
/// preserving its measured-angle provenance. Incompatible companions stay absent for preparation.
///
/// # Errors
/// Returns catalog lookup, target reconstruction, command, validation, or history errors without
/// partially changing the caller's history.
pub(super) fn apply_catalog_pattern_candidate(
    history: &mut DocumentHistory,
    catalog: &LayeredPresetCatalog,
    target: InspectorTarget,
    id: &str,
) -> Result<(), String> {
    let entry = catalog
        .find(id)
        .ok_or_else(|| format!("preset ID `{id}` is not present in this catalog"))?;
    let recipe = entry.preset.recipe.clone();
    let command = match target {
        InspectorTarget::DocumentAll => {
            let base = history.document().pattern_settings().clone();
            let base_definition = history
                .document()
                .pattern_definition_bundles()
                .iter()
                .find(|bundle| bundle.id == base.definition_id)
                .map(|bundle| bundle.definition.clone())
                .ok_or_else(|| {
                    "document base definition is not present in this document".to_owned()
                })?;
            DocumentCommand::ReplaceDocumentPatternDefinitionRecipe {
                base,
                base_definition,
                recipe,
            }
        }
        InspectorTarget::Channel(channel_id) => {
            let base = history.document().pattern_settings().clone();
            let base_definition = history
                .document()
                .pattern_definition_for(channel_id)
                .cloned()
                .ok_or_else(|| "channel is not present in this document".to_owned())?;
            DocumentCommand::ReplaceChannelPatternDefinitionOverrideRecipe {
                base,
                channel_id,
                base_definition,
                recipe,
            }
        }
    };

    let mut probe = DocumentHistory::new_draft(history);
    probe.apply(&command).map_err(|error| error.to_string())?;
    let receivers = match target {
        InspectorTarget::DocumentAll => authoritative_channel_ids(probe.document()),
        InspectorTarget::Channel(channel_id) => vec![channel_id],
    };
    let compatible_companion = entry.preset.saved_calibration.as_ref().filter(|artifact| {
        receivers.iter().copied().any(|channel_id| {
            CalibrationBinding::for_channel(probe.document(), channel_id)
                .is_ok_and(|binding| artifact.binding().is_compatible_with(&binding))
        })
    });
    history
        .apply_pattern_with_saved_calibration(&command, compatible_companion)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Builds the neutral one-channel preview projection without mutating a wizard or main draft.
///
/// The captured selected channel is retained when present; document-wide editing deterministically
/// uses the first authoritative channel. Every other channel is hidden in a disposable clone and
/// the visible channel receives solid black plus a bounded, relative density projection through
/// typed document commands.
///
/// # Errors
///
/// Returns a validation or history diagnostic when the cloned document cannot apply its preview
/// projection. Neither the wizard draft nor main workspace is changed.
pub(super) fn wizard_preview_session(
    document: &Document,
    target: InspectorTarget,
) -> Result<DocumentSession, String> {
    let projection = wizard_preview_document(document, target)?;
    DocumentSession::new(projection).map_err(|error| error.to_string())
}

/// Rebuilds one validated document on the fixed editor-local preview canvas.
///
/// Channel topology, deltas, mappings, and presentation values are cloned exactly. The disposable
/// canvas retains the original aspect ratio, and workspace-local Guide resources receive the same
/// uniform scale, as do absolute scatter and parametric distances. If one open path is also a tile-local Motif, the projection privately duplicates
/// and retargets only its Guide uses so the two coordinate spaces remain faithful without changing
/// the wizard draft's alias graph.
///
/// # Errors
///
/// Returns a finite-positive canvas or complete-document validation diagnostic without changing
/// the input document, wizard draft, main history, persistence, or export authority.
pub(super) fn wizard_preview_canvas_document(
    document: &Document,
    longest_edge: f64,
) -> Result<Document, String> {
    let longest = document.canvas().width.max(document.canvas().height);
    if !longest.is_finite() || longest <= 0.0 || !longest_edge.is_finite() || longest_edge <= 0.0 {
        return Err("The pattern preview canvas must have a valid positive size.".to_owned());
    }
    let scale = longest_edge / longest;
    let canvas = CanvasSpec {
        width: document.canvas().width * scale,
        height: document.canvas().height * scale,
    };
    let mut bundles = document.pattern_definition_bundles().to_vec();
    for bundle in &mut bundles {
        for mechanism in &mut bundle.definition.mechanisms {
            scale_wizard_preview_family_lengths(mechanism, scale);
        }
        for output in &mut bundle.definition.output_layers {
            if let PatternOutputRealization::ConnectionPaths { program, .. } =
                &mut output.realization
            {
                let adjacency = match program {
                    toniator_domain::ConnectionProgram::NearestLinks { adjacency }
                    | toniator_domain::ConnectionProgram::RandomLinks { adjacency, .. }
                    | toniator_domain::ConnectionProgram::GridSpanningTree { adjacency, .. } => {
                        adjacency
                    }
                };
                adjacency.maximum_distance *= scale;
            }
        }
    }
    let settings = document.pattern_settings().clone();
    let mut guide_structure_ids = BTreeSet::new();
    let mut output_structure_ids = BTreeSet::new();
    for bundle in &bundles {
        for mechanism in &bundle.definition.mechanisms {
            if let PatternMechanism::GuideDimensions { dimensions, .. } = mechanism {
                for dimension in dimensions {
                    if let toniator_domain::GuidePrototype::AuthoredOpenPath { structure_id } =
                        &dimension.prototype
                    {
                        guide_structure_ids.insert(*structure_id);
                    }
                }
            }
        }
        for output in &bundle.definition.output_layers {
            match &output.realization {
                PatternOutputRealization::MarkPrototype {
                    prototype: MarkPrototype::AuthoredClosedShape { structure_id },
                    ..
                }
                | PatternOutputRealization::CurveMotifPaths { structure_id, .. } => {
                    output_structure_ids.insert(*structure_id);
                }
                _ => {}
            }
        }
    }
    let mixed_structure_ids = guide_structure_ids
        .intersection(&output_structure_ids)
        .copied()
        .collect::<BTreeSet<_>>();
    let mut structures = document
        .authored_structures()
        .iter()
        .map(|structure| {
            if guide_structure_ids.contains(&structure.id())
                && !mixed_structure_ids.contains(&structure.id())
            {
                scale_wizard_preview_guide_structure(structure, structure.id(), scale)
            } else {
                Ok(structure.clone())
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if scale.to_bits() != 1.0_f64.to_bits() {
        let mut next_id = document
            .authored_structures()
            .iter()
            .map(|structure| structure.id().0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "Pattern preview resource IDs are exhausted.".to_owned())?;
        let mut retargets = BTreeMap::new();
        for source_id in mixed_structure_ids {
            let source = document.authored_structure(source_id).ok_or_else(|| {
                "The pattern preview references a missing shared guide resource.".to_owned()
            })?;
            let target_id = AuthoredStructureId(next_id);
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| "Pattern preview resource IDs are exhausted.".to_owned())?;
            structures.push(scale_wizard_preview_guide_structure(
                source, target_id, scale,
            )?);
            retargets.insert(source_id, target_id);
        }
        retarget_wizard_preview_guide_structures(&mut bundles, &retargets);
    }
    if let (Some(model), Some(topology)) = (document.channel_model(), document.channel_topology()) {
        Document::with_source_topology_and_authored_structures(
            document.id(),
            canvas,
            document.source().clone(),
            bundles,
            settings,
            model,
            topology.clone(),
            structures,
        )
        .map_err(|error| error.to_string())
    } else if let Some(channels) = document.channels() {
        Document::with_source_and_authored_structures(
            document.id(),
            canvas,
            document.source().clone(),
            bundles,
            settings,
            channels.to_vec(),
            structures,
        )
        .map_err(|error| error.to_string())
    } else {
        Err("The pattern preview has no available color channel.".to_owned())
    }
}

/// Scales absolute family lengths to the disposable preview canvas; dimensionless settings remain authored.
/// This projection changes neither the source document nor feature-size density authority.
/// Current domain recipes require nominal spacing for Raw, Clustered and Stratified; Even alone
/// retains `None` and scales its own minimum distance. The caller supplies a validated positive
/// canvas ratio and validates the complete disposable document after this in-place projection.
pub(super) fn scale_wizard_preview_family_lengths(mechanism: &mut PatternMechanism, scale: f64) {
    use toniator_domain::{RandomSiteCharacter, SiteExclusionPolicy};
    match mechanism {
        PatternMechanism::ParametricCurveSource {
            curve, repetition, ..
        } => {
            let toniator_domain::ParametricCurve::Spiral(spiral) = curve;
            spiral.radial_spacing *= scale;
            if let toniator_domain::GuideRepetition::NormalOffset { spacing, .. } = repetition {
                *spacing *= scale;
            }
        }
        PatternMechanism::AlongParametricCurveSites { interval, .. } => *interval *= scale,
        PatternMechanism::RandomSiteProcess {
            character,
            nominal_spacing,
            ..
        } => {
            // Current domain recipes require a nominal length except Even, whose sole length
            // is its minimum center distance. Preserve that absence without inventing a default.
            if let Some(spacing) = nominal_spacing {
                *spacing *= scale;
            }
            match character {
                RandomSiteCharacter::Even {
                    minimum_center_distance,
                } => *minimum_center_distance *= scale,
                RandomSiteCharacter::Clustered { cluster_spread, .. } => *cluster_spread *= scale,
                RandomSiteCharacter::Dispersion { .. }
                | RandomSiteCharacter::RawUniform
                | RandomSiteCharacter::Stratified { .. } => {}
            }
        }
        PatternMechanism::SiteExclusion { policy, .. } => match policy {
            SiteExclusionPolicy::MinimumCenterDistance { minimum } => *minimum *= scale,
            SiteExclusionPolicy::VisibleMarkMargin { margin } => *margin *= scale,
            SiteExclusionPolicy::None => {}
        },
        _ => {}
    }
}

/// Retargets only Guide consumers to disposable scaled resource copies.
///
/// Output consumers deliberately retain the original ID and tile-local payload. The mapping is
/// preview-local and never reaches the wizard draft, history, persistence, or export authority.
pub(super) fn retarget_wizard_preview_guide_structures(
    bundles: &mut [toniator_domain::PatternDefinitionBundle],
    retargets: &BTreeMap<AuthoredStructureId, AuthoredStructureId>,
) {
    for bundle in bundles {
        for mechanism in &mut bundle.definition.mechanisms {
            let PatternMechanism::GuideDimensions { dimensions, .. } = mechanism else {
                continue;
            };
            for dimension in dimensions {
                let toniator_domain::GuidePrototype::AuthoredOpenPath { structure_id } =
                    &mut dimension.prototype
                else {
                    continue;
                };
                if let Some(target_id) = retargets.get(structure_id) {
                    *structure_id = *target_id;
                }
            }
        }
    }
}

/// Uniformly scales one workspace-local guide resource for the disposable preview canvas.
///
/// Guide prototypes use centered document-distance coordinates, unlike tile-local motifs and
/// normalized mark shapes. Scaling only resources with an authoritative Guide use preserves the
/// recipe's workspace-relative curve while leaving the wizard draft and reusable output geometry
/// untouched.
///
/// # Errors
///
/// Returns an authored-structure validation diagnostic if scaling produces invalid geometry.
pub(super) fn scale_wizard_preview_guide_structure(
    structure: &AuthoredStructure,
    target_id: AuthoredStructureId,
    scale: f64,
) -> Result<AuthoredStructure, String> {
    let point = |point: AuthoredPoint2| AuthoredPoint2 {
        x: point.x * scale,
        y: point.y * scale,
    };
    let segments = structure
        .segments()
        .iter()
        .map(|segment| match segment {
            AuthoredCurveSegment::Line { start, end } => AuthoredCurveSegment::Line {
                start: point(*start),
                end: point(*end),
            },
            AuthoredCurveSegment::CubicBezier {
                start,
                control_1,
                control_2,
                end,
            } => AuthoredCurveSegment::CubicBezier {
                start: point(*start),
                control_1: point(*control_1),
                control_2: point(*control_2),
                end: point(*end),
            },
        })
        .collect();
    AuthoredStructure::new(target_id, structure.kind(), segments).map_err(|error| error.to_string())
}

/// Creates the disposable neutral document used by every Pattern Wizard page.
///
/// # Errors
///
/// Returns a cloned-document validation or command diagnostic without changing the input document
/// or either history. The projection keeps one channel visible. RGB/CMYK use solid black, while
/// SourceColorAlpha retains its required sampled-source paint. A capability-derived neutral preview
/// scale applies to every channel, including hidden channels evaluated by the shared engine. Density
/// follows Feature size without clamping. Only the disposable clone resets ALL and named channel
/// response ranges to 0–1 and region sampling to area average; structural stroke alignment and
/// region resizing remain unchanged, while compatible initialized End values are retained. The
/// source document remains untouched.
///
/// Bounded canvas and raster extents, plus evaluation cancellation, bound
/// presentation work; the canonical evaluator reports any actual construction
/// limit.
///
/// The disposable clone resets ALL and named response values to domain defaults: Variable ranges
/// are 0–1, region sampling is Area average, density mode is Contextual, and uniform size scale is
/// `1`. Artwork weighting and strict non-overlap remain structural inputs; the source document and
/// its initialized End values remain untouched.
/// The disposable visible solid-paint channel reads neutral luminance for fill and independent
/// weighting; SourceColorAlpha keeps its required sampled-source mapping and paint. Actual channel
/// roles, artwork mappings and saved authority outside this projection remain unchanged.
pub(super) fn wizard_preview_document(
    document: &Document,
    target: InspectorTarget,
) -> Result<Document, String> {
    let channel_ids = authoritative_channel_ids(document);
    let visible = match target {
        InspectorTarget::Channel(channel_id) if channel_ids.contains(&channel_id) => channel_id,
        InspectorTarget::Channel(_) | InspectorTarget::DocumentAll => *channel_ids
            .first()
            .ok_or_else(|| "The pattern preview has no color channel to render.".to_owned())?,
    };
    let capabilities = document
        .pattern_capabilities(match target {
            InspectorTarget::DocumentAll => PatternCapabilityScope::DocumentBase,
            InspectorTarget::Channel(channel_id) => PatternCapabilityScope::Channel(channel_id),
        })
        .map_err(|error| error.to_string())?;
    let connection_backed = capabilities.outputs.iter().any(|output| {
        matches!(
            output.structural,
            PatternOutputCapabilityProjection::ConnectionPaths(_)
        )
    });
    let preview_longest_edge = if connection_backed {
        WIZARD_PREVIEW_CANVAS_LONGEST_EDGE
    } else {
        f64::from(WIZARD_NEUTRAL_SOURCE_EDGE_PX)
    };
    let preview_document = wizard_preview_canvas_document(document, preview_longest_edge)?;
    let channel_ids = authoritative_channel_ids(&preview_document);
    let mut projection = DocumentHistory::new(
        DocumentSession::new(preview_document.clone()).map_err(|error| error.to_string())?,
    );
    advanced_defaults::apply(
        &mut projection,
        temporal_preview::Endpoint::Start,
        InspectorTarget::DocumentAll,
    )
    .map_err(|error| format!("Could not neutralize the Pattern preview response: {error}"))?;
    if target == InspectorTarget::DocumentAll {
        let instance = projection
            .document()
            .channel_pattern_instance(visible)
            .cloned()
            .ok_or_else(|| {
                "The pattern preview cannot find the selected channel pattern.".to_owned()
            })?;
        if instance.definition_override.is_some() {
            projection
                .apply(&DocumentCommand::ResetChannelPatternDefinitionOverride {
                    base: projection.document().pattern_settings().clone(),
                    channel_id: visible,
                })
                .map_err(|error| error.to_string())?;
        }
        let instance = projection
            .document()
            .channel_pattern_instance(visible)
            .cloned()
            .ok_or_else(|| {
                "The pattern preview cannot find the selected channel pattern.".to_owned()
            })?;
        if instance.layout_delta.rotation_degrees.is_some() {
            projection
                .apply(&DocumentCommand::ResetChannelPatternRotationDelta {
                    base: projection.document().pattern_settings().clone(),
                    channel_id: visible,
                })
                .map_err(|error| error.to_string())?;
        }
        if instance.shape_rotation_delta_degrees.is_some() {
            projection
                .apply(&DocumentCommand::ResetChannelShapeRotationDelta {
                    base: projection.document().pattern_settings().clone(),
                    channel_id: visible,
                })
                .map_err(|error| error.to_string())?;
        }
        if instance.layout_delta.translation_x != 0.0 {
            projection
                .apply(&DocumentCommand::SetTranslationAxis {
                    channel_id: visible,
                    edited_axis: TranslationEditedAxis::X,
                    value: 0.0,
                })
                .map_err(|error| error.to_string())?;
        }
        if instance.layout_delta.translation_y != 0.0 {
            projection
                .apply(&DocumentCommand::SetTranslationAxis {
                    channel_id: visible,
                    edited_axis: TranslationEditedAxis::Y,
                    value: 0.0,
                })
                .map_err(|error| error.to_string())?;
        }
    }
    for channel_id in channel_ids {
        let desired = channel_id == visible;
        let current = preview_document
            .modeled_channel(channel_id)
            .map(|channel| channel.visible)
            .or_else(|| {
                preview_document
                    .channel(channel_id)
                    .map(|channel| channel.appearance.visible)
            })
            .ok_or_else(|| "The pattern preview cannot find the selected channel.".to_owned())?;
        if current != desired {
            projection
                .apply(&DocumentCommand::SetVisibility {
                    channel_id,
                    visible: desired,
                })
                .map_err(|error| error.to_string())?;
        }
    }
    if projection.document().channel_model() != Some(HalftoneChannelModel::SourceColorAlpha)
        && projection.document().modeled_channel(visible).is_some()
    {
        // A neutral study is one common scalar ramp, not an RGB/CMYK color separation.
        // These commands affect only the disposable visible channel after identity defaults.
        projection
            .apply(&DocumentCommand::SetModeledMappingField {
                channel_id: visible,
                edit: toniator_domain::ModeledMappingFieldEdit::Component(
                    toniator_domain::SourceMappingComponent::Luminance,
                ),
            })
            .map_err(|error| error.to_string())?;
        projection
            .apply(&DocumentCommand::SetSourceWeightingField {
                channel_id: visible,
                edit: toniator_domain::SourceWeightingFieldEdit::Component(
                    toniator_domain::SourceMappingComponent::Luminance,
                ),
            })
            .map_err(|error| error.to_string())?;
    }
    let black = ColorValue {
        red: 0.0,
        green: 0.0,
        blue: 0.0,
        alpha: 1.0,
    };
    if preview_document.channel_model() == Some(HalftoneChannelModel::SourceColorAlpha) {
        // SourceColorAlpha evaluation requires its authoritative sampled-source paint.
    } else if preview_document.modeled_channel(visible).is_some() {
        if preview_document
            .modeled_channel(visible)
            .is_some_and(|channel| channel.paint != ChannelPaint::Solid(black.clone()))
        {
            projection
                .apply(&DocumentCommand::SetChannelPaint {
                    channel_id: visible,
                    paint: ChannelPaint::Solid(black),
                })
                .map_err(|error| error.to_string())?;
        }
    } else {
        for (component, value) in [
            (ColorComponent::Red, 0.0),
            (ColorComponent::Green, 0.0),
            (ColorComponent::Blue, 0.0),
            (ColorComponent::Alpha, 1.0),
        ] {
            projection
                .apply(&DocumentCommand::SetColorComponent {
                    channel_id: visible,
                    component,
                    value,
                })
                .map_err(|error| error.to_string())?;
        }
    }
    let effective_density = document
        .effective_channel_pattern(visible)
        .map_err(|error| error.to_string())?
        .density;
    let baseline = DensityMetric2D::default_for_canvas(document.canvas())
        .map_err(|error| error.to_string())?
        .density;
    let preview_base = if connection_backed {
        WIZARD_CONNECTION_PREVIEW_BASE_DENSITY
    } else {
        WIZARD_PREVIEW_BASE_DENSITY
    };
    let preview_density = preview_base * effective_density.density / baseline;
    for channel_id in authoritative_channel_ids(projection.document()) {
        let density_command = projection
            .session()
            .snapshot()
            .set_channel_density_for_effective(
                channel_id,
                DensityMetric2D {
                    density: preview_density,
                    aspect: effective_density.aspect,
                },
            )
            .map_err(|error| error.to_string())?;
        projection
            .apply(&density_command)
            .map_err(|error| error.to_string())?;
    }
    let project_timing = document.project_timing().clone();
    let projected = projection
        .session()
        .snapshot()
        .clone()
        .with_temporal_authority(project_timing.clone(), Vec::new())
        .map_err(|error| error.to_string())?;
    match projected
        .clone()
        .with_temporal_authority(project_timing, document.temporal_end_overrides().to_vec())
    {
        Ok(with_end) => Ok(with_end),
        // A selected-copy pattern reset can remove End descriptors that no longer apply. The
        // source still owns those values; the disposable projection keeps timing but drops stale
        // preview-only references rather than rejecting the sample.
        Err(_) => Ok(projected),
    }
}

/// Chooses truthful preview guidance from the selected structural Pattern.
///
/// ALL uses its document-base definition; a named channel uses its effective definition. Guidance
/// does not inspect or modify response values, which the disposable preview neutralizes.
pub(super) fn wizard_weighted_mark_preview_guidance(
    document: &Document,
    target: InspectorTarget,
) -> Option<&'static str> {
    let definition_id = match target {
        InspectorTarget::DocumentAll => document.pattern_settings().definition_id,
        InspectorTarget::Channel(channel_id) => {
            document
                .effective_channel_pattern(channel_id)
                .ok()?
                .definition_id
        }
    };
    let bundle = document
        .pattern_definition_bundles()
        .iter()
        .find(|bundle| bundle.definition.id == definition_id)?;
    let weighted_marks =
        toniator_domain::definition_uses_artwork_weighted_density(&bundle.definition)
            && bundle
                .output_settings
                .iter()
                .any(|output| matches!(&output.response, PatternGeometryResponse::Marks(_)));
    if !weighted_marks {
        return None;
    }
    let strict_margin = bundle.definition.mechanisms.iter().any(|mechanism| {
        matches!(
            mechanism,
            PatternMechanism::SiteExclusion {
                policy: toniator_domain::SiteExclusionPolicy::VisibleMarkMargin { .. },
                ..
            }
        )
    });
    Some(if strict_margin {
        WIZARD_STRICT_MARK_MARGIN_PREVIEW_DESCRIPTION
    } else {
        WIZARD_WEIGHTED_MARKS_PREVIEW_DESCRIPTION
    })
}

/// Bridges scheduler progress through the captured wizard epoch without installing texture state.
pub(super) fn handle_wizard_preview_progress(
    state: &Rc<RefCell<AppState>>,
    epoch: u64,
    progress: toniator_engine::EvaluationProgress,
) {
    let app_state = state.borrow();
    let Some(surface) = app_state.pattern_wizard.as_ref().filter(|surface| {
        accepts_private_preview_terminal(
            surface.epoch,
            surface.preview_submission,
            epoch,
            progress.ticket().value(),
        )
    }) else {
        return;
    };
    if surface.route.get(surface.route_index) == Some(&WizardRoutePage::Review) {
        return;
    }
    surface.preview_status.set_label(&format!(
        "Updating pattern preview: {} · {:.1}%",
        preview_progress_stage_label(progress.stage()).trim_end_matches('…'),
        progress.fraction().clamp(0.0, 1.0) * 100.0
    ));
}

/// Installs only the newest wizard texture and retains the prior success on failure or staleness.
/// Successful completion clears idle status; pending and failure diagnostics remain visible.
pub(super) fn handle_wizard_preview_completion(
    state: &Rc<RefCell<AppState>>,
    epoch: u64,
    completion: toniator_engine::EvaluationCompletion,
) {
    let mut app_state = state.borrow_mut();
    let fault_hook = app_state.preview_failure_hook.clone();
    let Some(surface) = app_state.pattern_wizard.as_mut() else {
        return;
    };
    if !accepts_private_preview_terminal(
        surface.epoch,
        surface.preview_submission,
        epoch,
        completion.ticket().value(),
    ) {
        return;
    }
    surface.preview_submission = None;
    let preview_session = surface.preview_session.take();
    surface.spinner.stop();
    surface.spinner.set_visible(false);
    let Some(preview_session) = preview_session else {
        return;
    };
    match surface
        .scheduler
        .accept_completion(&completion, &preview_session)
    {
        Ok(true) => match completion.result().map_or_else(
            || {
                Err(completion.error().map_or_else(
                    || {
                        PreviewDiagnostic::new(
                            PreviewOrigin::Evaluation,
                            "preview.evaluation.empty",
                            "Evaluation did not produce a result",
                        )
                    },
                    PreviewDiagnostic::evaluation,
                ))
            },
            |result| {
                private_preview_texture(&fault_hook, "wizard", &surface.picture, result.raster())
            },
        ) {
            Ok(texture) => {
                surface.preview_details.clear();
                update_wizard_preview_backdrop(&surface.picture, preview_session.document());
                surface.picture.set_paintable(Some(&texture));
                if let Some(result) = completion.result() {
                    let document = preview_session.document();
                    let channel = match surface.target {
                        InspectorTarget::Channel(channel) => Some(channel),
                        InspectorTarget::DocumentAll => {
                            authoritative_channel_ids(document).first().copied()
                        }
                    };
                    if let Some(channel) = channel {
                        surface
                            .guide_overlay
                            .install(result, channel, document.canvas().clone());
                    }
                }
                surface.preview_status.set_label("");
            }
            Err(diagnostic) => {
                record_wizard_failure(surface, preview_session.document(), diagnostic)
            }
        },
        Ok(false) => {}
        Err(error) => record_wizard_failure(
            surface,
            preview_session.document(),
            PreviewDiagnostic::scheduler(error),
        ),
    }
}

/// Bridges one Pattern Wizard scheduler into GTK events until its captured modal epoch closes.
///
/// The worker owns no GTK or document authority. Main-context handlers reject stale epoch/ticket
/// pairs before they can replace the wizard’s retained last-successful texture.
///
/// # Errors
/// Returns a typed operating-system spawn failure without leaving an unobserved receiver.
pub(super) fn start_wizard_preview_event_bridge(
    scheduler: Arc<EvaluationScheduler>,
    sender: async_channel::Sender<AppEvent>,
    stop: Arc<AtomicBool>,
    epoch: u64,
) -> Result<thread::JoinHandle<()>, PreviewDiagnostic> {
    thread::Builder::new()
        .name("toniator-wizard-preview-bridge".into())
        .spawn(move || {
            'bridge: while !stop.load(Ordering::Acquire) {
                loop {
                    match scheduler.try_receive_latest_progress() {
                        Ok(Some(progress)) => {
                            if sender
                                .send_blocking(AppEvent::WizardPreviewProgress { epoch, progress })
                                .is_err()
                            {
                                break 'bridge;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            if !stop.load(Ordering::Acquire) {
                                let _ =
                                    sender.send_blocking(AppEvent::PrivatePreviewWorkerFailed {
                                        surface: app_events::PrivateSurface::Wizard,
                                        epoch,
                                        scheduler: scheduler.clone(),
                                        diagnostic: PreviewDiagnostic::scheduler(error),
                                    });
                            }
                            break 'bridge;
                        }
                    }
                }
                match scheduler.try_receive_latest() {
                    Ok(Some(completion)) => {
                        if sender
                            .send_blocking(AppEvent::WizardPreview { epoch, completion })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(None) => thread::park_timeout(Duration::from_millis(4)),
                    Err(error) => {
                        if !stop.load(Ordering::Acquire) {
                            let _ = sender.send_blocking(AppEvent::PrivatePreviewWorkerFailed {
                                surface: app_events::PrivateSurface::Wizard,
                                epoch,
                                scheduler: scheduler.clone(),
                                diagnostic: PreviewDiagnostic::scheduler(error),
                            });
                        }
                        break;
                    }
                }
            }
        })
        .map_err(|error| {
            PreviewDiagnostic::new(
                PreviewOrigin::Scheduler,
                "preview.bridge.spawn",
                &error.to_string(),
            )
        })
}
