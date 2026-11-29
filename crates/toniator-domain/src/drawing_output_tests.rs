//! Validates drawing ownership at the document boundary and dependency ordering within a graph.

use super::*;

/// Builds a synthetic three-output graph for the dependency and painter-order primitives.
///
/// # Panics
/// Panics when fixture construction or the asserted typed authority contract fails.
fn composite_bundle() -> PatternDefinitionBundle {
    let mut definition = PatternDefinition::supported_straight_grid(
        PatternDefinitionId(20),
        "Stage 20R domain fixture",
        PatternMechanismId(21),
        PatternMechanismId(22),
        PatternOutputLayerId(30),
        CoveragePolicy {
            guard_steps: 1,
            additional_margin: 0.0,
        },
    );
    let connection = PatternOutputLayer::all(
        PatternOutputLayerId(30),
        PatternOutputRealization::ConnectionPaths {
            selection: ConnectionSelectionIntent::default(),
            site_mechanism_id: PatternMechanismId(22),
            program: ConnectionProgram::NearestLinks {
                adjacency: ConnectionAdjacencyIntent {
                    maximum_degree: 2,
                    maximum_distance: 12.0,
                },
            },
            style: PathStrokeStyle::default(),
        },
    );
    let used = PatternOutputLayer::new(
        PatternOutputLayerId(31),
        SiteUseFilter::SitesUsedBy {
            output_layer_id: PatternOutputLayerId(30),
        },
        PatternOutputRealization::CircularMarks {
            site_mechanism_id: PatternMechanismId(22),
        },
    );
    let unused = PatternOutputLayer::new(
        PatternOutputLayerId(32),
        SiteUseFilter::SitesUnusedBy {
            output_layer_id: PatternOutputLayerId(31),
        },
        PatternOutputRealization::CircularMarks {
            site_mechanism_id: PatternMechanismId(22),
        },
    );
    definition.output_layers = vec![unused, connection, used];
    let output_settings = definition
        .output_layers
        .iter()
        .map(|output| PatternOutputSettings {
            output_layer_id: output.id,
            response: match output.realization {
                PatternOutputRealization::ConnectionPaths { .. } => {
                    PatternGeometryResponse::Connected(ConnectedGeometryResponse {
                        minimum_thickness: 0.0,
                        maximum_thickness: 1.0,
                        bias: 0.0,
                    })
                }
                _ => PatternGeometryResponse::Marks(MarkGeometryResponse {
                    minimum_fill: 0.0,
                    maximum_fill: 1.0,
                }),
            },
        })
        .collect();
    PatternDefinitionBundle {
        definition,
        output_settings,
    }
}

/// Starts with the same three linked single-drawing channels as a new project.
///
/// # Panics
/// Panics if the default RGB document cannot be constructed.
fn drawing_document() -> Document {
    Document::new_default_document(
        CanvasSpec {
            width: 64.0,
            height: 48.0,
        },
        SourceReference::Unassigned,
    )
    .unwrap()
}

/// Proves stable ID tie-breaking derives dependency order without changing painter order.
///
/// # Panics
/// Panics if dependency ordering loses a required edge, selects an unstable tie, or changes painter order.
#[test]
fn composite_dependency_order_is_id_tiebroken_and_painter_neutral() {
    let bundle = composite_bundle();
    bundle
        .validate()
        .expect("heterogeneous composite validates");
    assert_eq!(
        bundle
            .definition
            .output_layers
            .iter()
            .map(|output| output.id)
            .collect::<Vec<_>>(),
        vec![
            PatternOutputLayerId(32),
            PatternOutputLayerId(30),
            PatternOutputLayerId(31)
        ]
    );
    assert_eq!(
        pattern_output_evaluation_order(&bundle.definition).expect("DAG resolves"),
        vec![
            PatternOutputLayerId(30),
            PatternOutputLayerId(31),
            PatternOutputLayerId(32)
        ]
    );
    let effective = bundle
        .output_settings
        .iter()
        .map(|setting| EffectivePatternOutputSettings {
            output_layer_id: setting.output_layer_id,
            response: setting.response.clone(),
        })
        .collect::<Vec<_>>();
    let projection = project_validated_pattern_definition(&bundle.definition, &effective)
        .expect("composite capability projects");
    assert_eq!(
        projection
            .outputs
            .iter()
            .map(|output| (output.output_layer_id, output.painter_index))
            .collect::<Vec<_>>(),
        vec![
            (PatternOutputLayerId(32), 0),
            (PatternOutputLayerId(30), 1),
            (PatternOutputLayerId(31), 2)
        ]
    );
    assert_eq!(
        projection.outputs[0].compatible_filter_targets,
        vec![PatternOutputLayerId(30), PatternOutputLayerId(31)]
    );
    assert_eq!(
        property_field_contract(PropertyFieldId::OutputSiteUseFilterKind).value_kind,
        PropertyValueKind::EnumChoice
    );
    assert_eq!(
        property_field_contract(PropertyFieldId::OutputSiteUseFilterReference).value_kind,
        PropertyValueKind::StableIdReference
    );
    let filter_command = DocumentCommand::EditSharedPatternDefinitionBundle {
        definition_id: bundle.definition.id,
        base_bundle: bundle.clone(),
        edit: PatternDefinitionBundleEdit::SetSiteUseFilter {
            output_layer_id: PatternOutputLayerId(32),
            source_filter: SiteUseFilter::SitesUsedBy {
                output_layer_id: PatternOutputLayerId(30),
            },
        },
    };
    assert_eq!(
        filter_command.field_classification(),
        DocumentCommandFieldClassification::DescriptorBacked(vec![
            PropertyCommandFieldProjection {
                field: PropertyFieldId::OutputSiteUseFilterKind,
                value: PropertyFieldValue::EnumChoice(PropertyEnumChoice::SiteUseFilter(
                    SiteUseFilterKind::SitesUsedBy,
                )),
            },
            PropertyCommandFieldProjection {
                field: PropertyFieldId::OutputSiteUseFilterReference,
                value: PropertyFieldValue::StableIdReference,
            },
        ])
    );
}

/// Proves missing, self, and cyclic filter references reject with stable dependency paths.
///
/// # Panics
/// Panics when fixture construction or the asserted typed authority contract fails.
#[test]
fn composite_filter_references_reject_invalid_dependency_graphs() {
    let bundle = composite_bundle();
    assert_eq!(
        validate_definition_structure(&bundle.definition)
            .unwrap_err()
            .path(),
        "pattern.output_layers.cardinality"
    );
    let mut missing = composite_bundle().definition;
    missing.output_layers[0].source_filter = SiteUseFilter::SitesUsedBy {
        output_layer_id: PatternOutputLayerId(99),
    };
    assert_eq!(
        pattern_output_evaluation_order(&missing)
            .unwrap_err()
            .path(),
        "pattern.output_layers.filter.missing_reference"
    );
    let mut self_reference = composite_bundle().definition;
    self_reference.output_layers[0].source_filter = SiteUseFilter::SitesUsedBy {
        output_layer_id: PatternOutputLayerId(32),
    };
    assert_eq!(
        pattern_output_evaluation_order(&self_reference)
            .unwrap_err()
            .path(),
        "pattern.output_layers.filter.self_reference"
    );
    let mut cyclic = composite_bundle().definition;
    cyclic.output_layers[1].source_filter = SiteUseFilter::SitesUsedBy {
        output_layer_id: PatternOutputLayerId(32),
    };
    assert_eq!(
        pattern_output_evaluation_order(&cyclic).unwrap_err().path(),
        "pattern.output_layers.dependency.cycle"
    );
    let mut non_site_source = composite_bundle().definition;
    non_site_source.output_layers[0].realization = PatternOutputRealization::GuidePaths {
        tone_sample_spacing: ToneSampleSpacing::default(),
        guide_mechanism_id: PatternMechanismId(21),
        style: PathStrokeStyle::default(),
    };
    assert_eq!(
        pattern_output_evaluation_order(&non_site_source)
            .unwrap_err()
            .path(),
        "pattern.output_layers.filter.non_site_source"
    );
    let mut non_site_reference = composite_bundle().definition;
    non_site_reference.output_layers[1].realization = PatternOutputRealization::GuidePaths {
        tone_sample_spacing: ToneSampleSpacing::default(),
        guide_mechanism_id: PatternMechanismId(21),
        style: PathStrokeStyle::default(),
    };
    assert_eq!(
        pattern_output_evaluation_order(&non_site_reference)
            .unwrap_err()
            .path(),
        "pattern.output_layers.filter.non_site_reference"
    );
    let mut incompatible = composite_bundle().definition;
    incompatible.output_layers[2].realization = PatternOutputRealization::CircularMarks {
        site_mechanism_id: PatternMechanismId(999),
    };
    assert_eq!(
        pattern_output_evaluation_order(&incompatible)
            .unwrap_err()
            .path(),
        "pattern.output_layers.filter.incompatible_mechanism"
    );
}

/// A lone drawing has no eligible reference target, including itself.
///
/// # Panics
/// Panics if a single drawing offers an unusable filter target or a rejected edit changes history.
#[test]
fn single_drawing_filter_choices_and_commands_agree() {
    let document = drawing_document();
    let bundle = &document.pattern_definition_bundles()[0];
    let output_id = bundle.definition.output_layers[0].id;
    let target = PropertyTarget::OutputLayer(bundle.definition.id, output_id);
    let properties = document.property_descriptors();
    let selector = properties
        .iter()
        .find(|item| {
            item.target == target && item.field == PropertyFieldId::OutputSiteUseFilterKind
        })
        .unwrap();
    assert_eq!(selector.choices, ALL_SITE_USE_FILTER_CHOICES);
    assert!(
        document
            .site_use_filter_targets(selector)
            .unwrap()
            .is_empty()
    );
    assert!(!properties.iter().any(|item| {
        item.target == target && item.field == PropertyFieldId::OutputSiteUseFilterReference
    }));
    let mut stale = selector.clone();
    stale.target = PropertyTarget::OutputLayer(bundle.definition.id, PatternOutputLayerId(99));
    assert_eq!(
        document.site_use_filter_targets(&stale).unwrap_err().path(),
        "site_use_filter_targets.selector"
    );

    let mut history = DocumentHistory::new(DocumentSession::new(document.clone()).unwrap());
    let invalid = DocumentCommand::EditSharedPatternDefinitionBundle {
        definition_id: bundle.definition.id,
        base_bundle: bundle.clone(),
        edit: PatternDefinitionBundleEdit::SetSiteUseFilter {
            output_layer_id: output_id,
            source_filter: SiteUseFilter::SitesUsedBy {
                output_layer_id: output_id,
            },
        },
    };
    assert!(history.apply(&invalid).is_err());
    assert_eq!(history.document(), &document);
    assert!(!history.can_undo());
}

/// Document response fields for marks and strokes have separate history entries.
///
/// # Panics
/// Panics if a response changes the other field or the pattern, accepts a stale edit, or fails to round-trip through history.
#[test]
fn mark_and_connected_responses_keep_independent_history() {
    let original = drawing_document();
    let mut history = DocumentHistory::new(DocumentSession::new(original.clone()).unwrap());
    let marks = DocumentCommand::SetAllResponseField {
        base: original.response_settings().clone(),
        edit: DocumentResponseFieldEdit::MarkMinimumFill(0.2),
    };
    history.apply(&marks).unwrap();
    let after_mark = history.document().clone();
    assert_eq!(after_mark.response_settings().marks.minimum_fill, 0.2);
    assert!(history.apply(&marks).is_err());
    assert_eq!(history.document(), &after_mark);
    history
        .apply(&DocumentCommand::SetAllResponseField {
            base: after_mark.response_settings().clone(),
            edit: DocumentResponseFieldEdit::ConnectedMaximumThickness(0.8),
        })
        .unwrap();
    let after_stroke = history.document().clone();
    assert_eq!(after_stroke.response_settings().marks.minimum_fill, 0.2);
    assert_eq!(
        after_stroke.response_settings().connected_maximum_thickness,
        0.8
    );
    assert_eq!(
        after_stroke.pattern_definition_bundles(),
        original.pattern_definition_bundles()
    );
    history.undo().unwrap().unwrap();
    assert_eq!(history.document(), &after_mark);
    history.undo().unwrap().unwrap();
    assert_eq!(history.document(), &original);
    history.redo().unwrap().unwrap();
    history.redo().unwrap().unwrap();
    assert_eq!(history.document(), &after_stroke);
}

/// Proves painter moves reorder output settings atomically without changing dependency intent.
///
/// # Panics
/// Panics if moving a drawing in the low-level ordering primitive separates settings from their output.
#[test]
fn painter_move_keeps_settings_and_filters_in_lockstep() {
    let mut bundle = composite_bundle();
    PatternDefinitionBundleEdit::MoveOutputLayer {
        output_layer_id: PatternOutputLayerId(30),
        painter_index: 0,
    }
    .apply_to_bundle(&mut bundle)
    .expect("painter move validates");
    assert_eq!(
        bundle
            .definition
            .output_layers
            .iter()
            .map(|output| output.id)
            .collect::<Vec<_>>(),
        vec![
            PatternOutputLayerId(30),
            PatternOutputLayerId(32),
            PatternOutputLayerId(31)
        ]
    );
    assert_eq!(
        bundle
            .output_settings
            .iter()
            .map(|setting| setting.output_layer_id)
            .collect::<Vec<_>>(),
        vec![
            PatternOutputLayerId(30),
            PatternOutputLayerId(32),
            PatternOutputLayerId(31)
        ]
    );
    assert_eq!(
        PatternDefinitionBundleEdit::MoveOutputLayer {
            output_layer_id: PatternOutputLayerId(30),
            painter_index: 2,
        }
        .invalidation_for(&bundle)
        .expect("move invalidation resolves"),
        InvalidationLevel::Presentation
    );
    let command = DocumentCommand::EditSharedPatternDefinitionBundle {
        definition_id: bundle.definition.id,
        base_bundle: bundle,
        edit: PatternDefinitionBundleEdit::MoveOutputLayer {
            output_layer_id: PatternOutputLayerId(30),
            painter_index: 1,
        },
    };
    assert_eq!(
        command.field_classification(),
        DocumentCommandFieldClassification::NonField(NonFieldCommandOperation::MoveOutputLayer)
    );
}

/// A failed painter move on a linked channel must not leave a cloned definition.
///
/// # Panics
/// Panics if rejecting a move forks a channel, or if an accepted edit fails to remap its drawing or restore history.
#[test]
fn selected_single_drawing_rejects_moves_and_remaps_a_valid_edit() {
    let original = drawing_document();
    let bundle = &original.pattern_definition_bundles()[0];
    let output_id = bundle.definition.output_layers[0].id;
    let mut history = DocumentHistory::new(DocumentSession::new(original.clone()).unwrap());
    for index in [0, 1] {
        assert!(
            history
                .apply(
                    &DocumentCommand::EditSelectedChannelPatternDefinitionBundle {
                        channel_id: ChannelId(1),
                        base_bundle: bundle.clone(),
                        edit: PatternDefinitionBundleEdit::MoveOutputLayer {
                            output_layer_id: output_id,
                            painter_index: index
                        },
                    }
                )
                .is_err()
        );
        assert_eq!(history.document(), &original);
        assert!(!history.can_undo());
    }
    let result = history
        .apply(&DocumentCommand::EditSelectedChannelPatternDefinition {
            channel_id: ChannelId(1),
            base_definition: bundle.definition.clone(),
            edit: PatternDefinitionEdit::SetCoverageGuardSteps { guard_steps: 3 },
        })
        .unwrap();
    assert_eq!(result.affected_channels, vec![ChannelId(1)]);
    let edited = history.document().clone();
    let selected_id = edited.pattern_definition_id_for(ChannelId(1)).unwrap();
    assert_ne!(selected_id, bundle.definition.id);
    let selected = edited.bundle(selected_id).unwrap();
    assert_ne!(selected.definition.output_layers[0].id, output_id);
    assert_eq!(
        selected.output_settings[0].output_layer_id,
        selected.definition.output_layers[0].id
    );
    assert_eq!(
        edited.pattern_definition_id_for(ChannelId(2)),
        Some(bundle.definition.id)
    );
    assert_eq!(edited.bundle(bundle.definition.id), Some(bundle));
    history.undo().unwrap().unwrap();
    assert_eq!(history.document(), &original);
    history.redo().unwrap().unwrap();
    assert_eq!(history.document(), &edited);
}

/// A shared edit keeps drawing identity and updates all linked channels together.
///
/// # Panics
/// Panics if an invalid move changes history or if a shared edit changes drawing identity or omits a linked channel.
#[test]
fn shared_single_drawing_preserves_identity_and_audience() {
    let original = drawing_document();
    let bundle = &original.pattern_definition_bundles()[0];
    let output_id = bundle.definition.output_layers[0].id;
    let mut history = DocumentHistory::new(DocumentSession::new(original.clone()).unwrap());
    let bad_move = DocumentCommand::EditSharedPatternDefinitionBundle {
        definition_id: bundle.definition.id,
        base_bundle: bundle.clone(),
        edit: PatternDefinitionBundleEdit::MoveOutputLayer {
            output_layer_id: output_id,
            painter_index: 1,
        },
    };
    assert!(history.apply(&bad_move).is_err());
    assert_eq!(history.document(), &original);
    assert!(!history.can_undo());
    let edit = DocumentCommand::EditSharedPatternDefinition {
        definition_id: bundle.definition.id,
        base_definition: bundle.definition.clone(),
        edit: PatternDefinitionEdit::SetCoverageGuardSteps { guard_steps: 3 },
    };
    let result = history.apply(&edit).unwrap();
    assert_eq!(result.affected_channels, original.channel_ids());
    let edited = history.document().clone();
    assert_eq!(edited.pattern_definition_bundles().len(), 1);
    let shared = edited.bundle(bundle.definition.id).unwrap();
    assert_eq!(shared.definition.coverage.guard_steps, 3);
    assert_eq!(
        shared.definition.output_layers,
        bundle.definition.output_layers
    );
    assert_eq!(shared.output_settings, bundle.output_settings);
    assert!(history.apply(&edit).is_err());
    assert_eq!(history.document(), &edited);
    history.undo().unwrap().unwrap();
    assert_eq!(history.document(), &original);
}

/// Materializes a single ordered drawing and rejects extra drawings and invalid local indices.
///
/// # Panics
/// Panics when fixture construction or the asserted typed authority contract fails.
#[test]
fn ordered_recipe_admits_one_drawing_and_checks_local_indices() {
    let document = Document::new_default_document(
        CanvasSpec {
            width: 64.0,
            height: 48.0,
        },
        SourceReference::Unassigned,
    )
    .expect("default document validates");
    let mut recipe = PatternDefinitionRecipe {
        structure: PatternStructureRecipe::OrderedOutputs {
            definition: Box::new(PatternStructureRecipe::StraightGrid(
                PatternDefinitionDraft {
                    name: "ordered recipe".into(),
                    coverage: CoveragePolicy {
                        guard_steps: 1,
                        additional_margin: 0.0,
                    },
                },
            )),
            outputs: vec![
                PatternOutputRealizationRecipe::Marks,
                PatternOutputRealizationRecipe::ConnectionPaths {
                    selection: ConnectionSelectionIntent::default(),
                    program: ConnectionProgram::NearestLinks {
                        adjacency: ConnectionAdjacencyIntent {
                            maximum_degree: 2,
                            maximum_distance: 12.0,
                        },
                    },
                    style: PathStrokeStyle::default(),
                },
            ],
        },
        output_settings: vec![
            PatternOutputSettingsRecipe {
                source_filter: SiteUseFilterRecipe::SitesUnusedBy { output_index: 1 },
                response: PatternGeometryResponse::Marks(MarkGeometryResponse {
                    minimum_fill: 0.0,
                    maximum_fill: 1.0,
                }),
            },
            PatternOutputSettingsRecipe {
                source_filter: SiteUseFilterRecipe::All,
                response: PatternGeometryResponse::Connected(ConnectedGeometryResponse {
                    minimum_thickness: 0.0,
                    maximum_thickness: 1.0,
                    bias: 0.0,
                }),
            },
        ],
    };
    assert_eq!(
        validate_recipe_output_settings(&recipe).unwrap_err().path(),
        "preset.recipe.output_settings.cardinality"
    );
    assert!(
        document
            .allocate_definition_from_recipe(None, &recipe)
            .is_err()
    );
    let PatternStructureRecipe::OrderedOutputs { outputs, .. } = &mut recipe.structure else {
        unreachable!("fixture constructs ordered outputs")
    };
    outputs.truncate(1);
    recipe.output_settings.truncate(1);
    assert_eq!(
        validate_recipe_output_settings(&recipe).unwrap_err().path(),
        "preset.recipe.output_settings.source_filter.output_index"
    );
    recipe.output_settings[0].source_filter = SiteUseFilterRecipe::SitesUsedBy { output_index: 0 };
    assert_eq!(
        validate_recipe_output_settings(&recipe).unwrap_err().path(),
        "preset.recipe.output_settings.source_filter.self_reference"
    );
    recipe.output_settings[0].source_filter = SiteUseFilterRecipe::All;
    let base_output = document.pattern_definition_bundles()[0]
        .definition
        .output_layers[0]
        .id;
    let materialized = document
        .allocate_definition_from_recipe(None, &recipe)
        .unwrap()
        .bundle;
    assert_eq!(materialized.definition.output_layers.len(), 1);
    let output = &materialized.definition.output_layers[0];
    assert_ne!(output.id, base_output);
    assert_eq!(materialized.output_settings[0].output_layer_id, output.id);
    assert_eq!(output.source_filter, SiteUseFilter::All);
}

/// Projects generic guide repetition flags from authored mechanisms without inferring them from path output.
///
/// # Panics
/// Panics when fixture construction or the asserted typed authority contract fails.
#[test]
fn generic_guide_capabilities_distinguish_single_stack_and_normal_offset() {
    let projection = |repetition| {
        let guide_id = PatternMechanismId(401);
        let dimension_id = GuideDimensionId(402);
        let output_id = PatternOutputLayerId(403);
        let mut definition = PatternDefinition::generalized_guides(
            PatternDefinitionId(400),
            "generic capability fixture",
            guide_id,
            PatternMechanismId(404),
            output_id,
            vec![GuideDimension {
                id: dimension_id,
                baseline_angle_degrees: 0.0,
                phase: 0.0,
                prototype: GuidePrototype::CircularArc {
                    center: AuthoredPoint2 { x: 0.0, y: 0.0 },
                    radius: 12.0,
                    start_angle_degrees: 0.0,
                    sweep_angle_degrees: 180.0,
                },
                repetition,
            }],
            GeneralizedSiteProduct::AlongGuides {
                dimensions: vec![dimension_id],
                interval_multiplier: 1.0,
                phase: 0.0,
            },
            MarkOrientation::Fixed,
            CoveragePolicy {
                guard_steps: 1,
                additional_margin: 0.0,
            },
        );
        definition.output_layers = vec![PatternOutputLayer::all(
            output_id,
            PatternOutputRealization::GuidePaths {
                tone_sample_spacing: ToneSampleSpacing::default(),
                guide_mechanism_id: guide_id,
                style: PathStrokeStyle::default(),
            },
        )];
        project_validated_pattern_definition(
            &definition,
            &[EffectivePatternOutputSettings {
                output_layer_id: output_id,
                response: PatternGeometryResponse::Connected(ConnectedGeometryResponse {
                    minimum_thickness: 0.0,
                    maximum_thickness: 1.0,
                    bias: 0.0,
                }),
            }],
        )
        .expect("generic guide capability projects")
    };

    let single = projection(GuideRepetition::Single);
    assert!(!single.supports_all(&[PatternCapabilityFlag::StackedPaths]));
    assert!(!single.supports_all(&[PatternCapabilityFlag::NormalOffsetPaths]));
    let stacked = projection(GuideRepetition::TransformStack {
        direction_degrees: 90.0,
        spacing_multiplier: 1.0,
    });
    assert!(stacked.supports_all(&[PatternCapabilityFlag::StackedPaths]));
    assert!(!stacked.supports_all(&[PatternCapabilityFlag::NormalOffsetPaths]));
    let normal = projection(GuideRepetition::NormalOffset {
        spacing: 4.0,
        cleanup: OffsetCleanup::DissolveCrossings,
    });
    assert!(!normal.supports_all(&[PatternCapabilityFlag::StackedPaths]));
    assert!(normal.supports_all(&[PatternCapabilityFlag::NormalOffsetPaths]));
}
