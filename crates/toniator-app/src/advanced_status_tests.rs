//! Keeps private calibration activity/result guidance readable across asynchronous preview events.
use super::*;

/// Checks retention against real monotonic private history, including Undo to equal document bytes.
/// # Panics
/// Panics if current history construction or calibration-status ownership violates its contract.
#[test]
fn calibration_notice_expires_only_after_real_private_history_edit() {
    let document = Document::new_default_document(
        CanvasSpec {
            width: 100.0,
            height: 80.0,
        },
        SourceReference::Unassigned,
    )
    .unwrap();
    let mut draft = DocumentHistory::new(DocumentSession::new(document.clone()).unwrap());
    let notice = Some(draft.revision());
    assert!(!advanced_preview_may_set_status(
        true,
        notice,
        draft.revision()
    ));
    assert!(!advanced_preview_may_set_status(
        false,
        notice,
        draft.revision()
    ));
    draft
        .apply(&DocumentCommand::SetVisibility {
            channel_id: ChannelId(1),
            visible: false,
        })
        .unwrap();
    assert!(advanced_preview_may_set_status(
        false,
        notice,
        draft.revision()
    ));
    assert!(!advanced_preview_may_set_status(
        true,
        notice,
        draft.revision()
    ));
    draft.undo().unwrap();
    assert_eq!(draft.document(), &document);
    assert!(advanced_preview_may_set_status(
        false,
        notice,
        draft.revision()
    ));
}

/// Pumps only the private GTK context until a deterministic event predicate or bounded failure.
/// # Panics
/// Panics when the owned GTK events do not reach their predicate within twenty seconds.
fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let context = gtk::glib::MainContext::default();
    while !ready() {
        while context.pending() {
            context.iteration(false);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "private GTK event deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Replays actual late source/progress/completion handlers while calibration owns native status.
/// The typed worker completion is injected to isolate this UI race from 70s numeric fitting;
/// genuine producer/cancel/Apply behavior is independently exercised in packaged GNOME.
/// # Panics
/// Panics outside an owned private runtime, without the accepted coarse fixture, or on any
/// status/button/texture/history mismatch. No source bytes or main document are published.
#[test]
#[ignore = "requires private gtk-wayland-debug runtime and TONIATOR_TEST_CALIBRATION_PROJECT"]
fn late_native_preview_retains_calibration_activity_and_result() {
    assert!(std::env::var("XDG_RUNTIME_DIR").is_ok_and(|p| p.contains("/toniator-debug.")));
    gtk::init().expect("private GTK initializes");
    let context = gtk::glib::MainContext::default();
    let _context_owner = context
        .acquire()
        .expect("private GTK context belongs to this test");
    register_resources();
    let application = gtk::Application::builder()
        .application_id("org.toniator.StatusRegression")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let state = build_window(&application);
    let project = std::env::var("TONIATOR_TEST_CALIBRATION_PROJECT").unwrap();
    let workspace = Workspace::from_container(Path::new(&project)).unwrap();
    let before = workspace.document().clone();
    let before_revision = workspace.history.revision();
    state.borrow_mut().workspace = Some(workspace);
    state.borrow_mut().inspector_runtime.target = InspectorTarget::Channel(ChannelId(1));
    open_advanced_settings(&state);
    let task_id = calibration_preparation::TaskId(991);
    {
        let mut app = state.borrow_mut();
        let generation = app.workspace_generation;
        let surface = app.advanced_settings.as_mut().unwrap();
        let document = surface.draft.borrow().document().clone();
        let revision = surface.draft.borrow().revision();
        surface.calibration_task = Some(AdvancedCalibrationTask {
            id: task_id,
            epoch: surface.epoch,
            workspace_generation: generation,
            base_document: before.clone(),
            base_revision: before_revision,
            candidate_document: document,
            candidate_revision: revision,
            cancelled: Arc::new(AtomicBool::new(false)),
            publication: AdvancedCalibrationPublication::DraftOnly,
        });
        surface.calibration_notice_revision = Some(revision);
        surface.status.set_label("Recalibrating Pattern…");
        surface.recalibrate.set_sensitive(false);
        surface.apply.set_sensitive(false);
    }
    wait_for(|| {
        state
            .borrow()
            .advanced_settings
            .as_ref()
            .is_some_and(|s| s.picture.paintable().is_some() && s.preview_submission.is_none())
    });
    let original_texture = {
        let app = state.borrow();
        let surface = app.advanced_settings.as_ref().unwrap();
        assert_eq!(surface.status.text(), "Recalibrating Pattern…");
        assert!(!surface.apply.is_sensitive() && !surface.recalibrate.is_sensitive());
        surface.picture.paintable().unwrap()
    };
    handle_advanced_calibration(
        &state,
        task_id,
        Ok(calibration_preparation::PreparedCalibrations {
            active: Vec::new(),
            baseline: None,
        }),
    );
    wait_for(|| {
        state.borrow().advanced_settings.as_ref().is_some_and(|s| {
            s.preview_submission.is_none()
                && s.picture.paintable().is_some_and(|p| p != original_texture)
        })
    });
    let refreshed_texture = {
        let app = state.borrow();
        let surface = app.advanced_settings.as_ref().unwrap();
        assert_eq!(
            surface.status.text(),
            "Pattern recalibrated in this private draft. Apply keeps the result; Cancel discards it."
        );
        assert!(surface.apply.is_sensitive() && surface.recalibrate.is_sensitive());
        surface.picture.paintable().unwrap()
    };
    let epoch = {
        let app = state.borrow();
        let surface = app.advanced_settings.as_ref().unwrap();
        surface
            .draft
            .borrow_mut()
            .apply(&DocumentCommand::SetVisibility {
                channel_id: ChannelId(1),
                visible: false,
            })
            .unwrap();
        surface.epoch
    };
    submit_advanced_preview(&state, epoch);
    wait_for(|| {
        state.borrow().advanced_settings.as_ref().is_some_and(|s| {
            s.preview_submission.is_none()
                && s.picture
                    .paintable()
                    .is_some_and(|p| p != refreshed_texture)
        })
    });
    let private_window = {
        let app = state.borrow();
        let surface = app.advanced_settings.as_ref().unwrap();
        assert!(
            surface
                .status
                .text()
                .starts_with("Preview updated from a quick")
        );
        assert_eq!(app.workspace.as_ref().unwrap().document(), &before);
        assert_eq!(
            app.workspace.as_ref().unwrap().history.revision(),
            before_revision
        );
        surface.window.clone()
    };
    private_window.close();
    wait_for(|| state.borrow().advanced_settings.is_none());
    let main_window = state.borrow().window.clone();
    main_window.close();
    application.quit();
}
