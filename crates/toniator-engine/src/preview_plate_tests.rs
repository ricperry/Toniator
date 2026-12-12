mod preview_plate_tests {
    use super::*;

    /// Exercises actual source/scene/accepted-raster handoffs for both immutable artwork inputs.
    /// Appearance-only edits reuse all local paint, and a single-channel paint edit preserves the
    /// other plates. Scene acceptance must retain old plates until the following raster acceptance.
    /// # Panics
    /// Panics on changed exact pixels, missing real plate reuse, or nontransactional ownership.
    #[test]
    fn preview_plates_survive_scene_handoff_and_reuse_unchanged_channels() {
        for (name, format) in [
            ("raster-sample.png", SourceFormatHint::Png),
            ("vector-sample.svg", SourceFormatHint::Svg),
        ] {
            let mut session = scene_guard_session();
            let bytes: Arc<[u8]> = std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../assets")
                    .join(name),
            )
            .unwrap()
            .into();
            let target = PreviewRasterTarget::new(64, 48).unwrap();
            let mut cache = DocumentDerivedCache::default();
            let channel = session.document().channel_topology().unwrap().channels()[0].id;
            for (index, command) in [
                None,
                Some(DocumentCommand::SetOpacity {
                    channel_id: channel,
                    opacity: 0.0,
                }),
                Some(DocumentCommand::SetOpacity {
                    channel_id: channel,
                    opacity: 0.37,
                }),
                Some(DocumentCommand::SetChannelPaint {
                    channel_id: channel,
                    paint: ChannelPaint::Solid(ColorValue {
                        red: 0.1,
                        green: 0.3,
                        blue: 0.8,
                        alpha: 0.7,
                    }),
                }),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(command) = command {
                    session.apply(&command).unwrap();
                }
                let request = document_request_for_format(
                    &session,
                    "cancellation-test-source",
                    Arc::clone(&bytes),
                    format,
                );
                let canonical = evaluate_cached_scene(
                    &request,
                    EvaluationLimits::default(),
                    &cache,
                    &NeverCancelled,
                    None,
                    None,
                )
                .unwrap();
                let expected = rasterize_preview(&canonical.result.scene, target).unwrap();
                let accepted_before = cache.preview_plates.clone();
                let result = canonical.result.clone();
                let diagnostics = canonical.diagnostics.clone();
                cache.commit(canonical.transaction);
                if let Some(before) = accepted_before {
                    assert!(Arc::ptr_eq(&before, cache.preview_plates.as_ref().unwrap()));
                }
                let evaluated = evaluate_accepted_scene_raster(
                    target,
                    result,
                    diagnostics,
                    EvaluationLimits::default(),
                    &cache,
                    &NeverCancelled,
                )
                .unwrap();
                assert_eq!(evaluated.result.raster(), &expected);
                let candidate = evaluated.transaction.preview_plates.as_ref().unwrap();
                let channels = evaluated.result.scene.layers().len();
                assert_eq!(
                    candidate.reused_plates(),
                    if index == 0 {
                        0
                    } else if index == 3 {
                        channels - 1
                    } else {
                        channels
                    }
                );
                if let Some(accepted) = &cache.preview_plates {
                    assert!(!Arc::ptr_eq(accepted, candidate));
                }
                cache.commit(evaluated.transaction);
            }
        }
    }

    /// Proves stale preview candidates cannot replace accepted plates and cache clearing releases them.
    /// # Panics
    /// Panics if scheduler rejection changes accepted immutable plate ownership or reset retains it.
    #[test]
    fn preview_plates_scheduler_rejection_preserves_accepted_and_clear_releases() {
        let scheduler = EvaluationScheduler::new().unwrap();
        let mut session = scene_guard_session();
        let bytes = valid_document_bytes();
        let target = PreviewRasterTarget::new(64, 48).unwrap();
        scheduler
            .submit(document_request(&session, Arc::clone(&bytes)).for_preview(target))
            .unwrap();
        let first = wait_for_document_completion(&scheduler);
        assert!(scheduler.accept_completion(&first, &session).unwrap());
        let accepted = Arc::downgrade(
            scheduler
                .state
                .lock()
                .unwrap()
                .cache
                .preview_plates
                .as_ref()
                .unwrap(),
        );
        let id = session.document().channel_topology().unwrap().channels()[0].id;
        session
            .apply(&DocumentCommand::SetOpacity {
                channel_id: id,
                opacity: 0.5,
            })
            .unwrap();
        scheduler
            .submit(document_request(&session, Arc::clone(&bytes)).for_preview(target))
            .unwrap();
        let stale = wait_for_document_completion(&scheduler);
        session
            .apply(&DocumentCommand::SetOpacity {
                channel_id: id,
                opacity: 0.25,
            })
            .unwrap();
        assert!(!scheduler.accept_completion(&stale, &session).unwrap());
        assert!(Arc::ptr_eq(
            &accepted.upgrade().unwrap(),
            scheduler
                .state
                .lock()
                .unwrap()
                .cache
                .preview_plates
                .as_ref()
                .unwrap()
        ));
        scheduler.cancel_and_clear();
        assert!(accepted.upgrade().is_none());
        scheduler.shutdown().unwrap();
    }
}
