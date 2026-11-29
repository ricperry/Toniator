//! Document-wide CMYK source separation controls; domain history owns every accepted change.
use super::*;
use toniator_domain::{CmykBlackGeneration, CmykBlackGenerationMode};

/// Holds the persistent main-inspector controls and a synchronous update guard.
pub(super) struct Controls {
    root: gtk::Box,
    mode: gtk::DropDown,
    amount: gtk::SpinButton,
    syncing: Rc<Cell<bool>>,
}

/// Inserts a document-level section immediately after the main color-model selector.
///
/// Visible labels own mnemonic relations; native dropdown/spin roles expose selection and value.
/// # Panics
/// The compiled main shell guarantees that the selector row belongs to the color/channel box.
pub(super) fn build(selector: &gtk::DropDown) -> Controls {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let mode = gtk::DropDown::from_strings(&["Neutral tones", "Colored shadows"]);
    mode.set_tooltip_text(Some(
        "Controls how RGB colors separate into ink. Authored process inks keep their plate values.",
    ));
    mode.update_property(&[gtk::accessible::Property::Label("Black generation"),gtk::accessible::Property::Description("Controls black generated from source color. Process-colored SVG objects retain their own inks.")]);
    let label = gtk::Label::new(Some("Black generation"));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_mnemonic_widget(Some(&mode));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&label);
    row.append(&mode);
    root.append(&row);
    let amount = gtk::SpinButton::with_range(0.0, 100.0, 1.0);
    amount.set_digits(1);
    amount.set_numeric(true);
    amount.set_width_chars(5);
    amount.set_tooltip_text(Some("0% keeps black in neutral tones; 100% also uses full black in colored shadows. Neutral blacks remain at every amount."));
    amount.update_property(&[gtk::accessible::Property::Label("Black in colored shadows (%)"),gtk::accessible::Property::Description("Zero keeps black in neutral tones. One hundred also uses full black in colored shadows. Neutral blacks remain at every amount.")]);
    let label = gtk::Label::new(Some("Black in colored shadows (%)"));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_wrap(true);
    label.set_mnemonic_widget(Some(&amount));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&label);
    row.append(&amount);
    root.append(&row);
    root.set_visible(false);
    let row = selector.parent().expect("main model selector row");
    let parent = row
        .parent()
        .and_downcast::<gtk::Box>()
        .expect("main color/channel group");
    parent.insert_child_after(&root, Some(&row));
    Controls {
        root,
        mode,
        amount,
        syncing: Rc::new(Cell::new(false)),
    }
}

/// Publishes a valid document-level change through the existing atomic inspector/history route.
fn changed(state: &Weak<RefCell<AppState>>, syncing: &Cell<bool>) {
    if syncing.get() {
        return;
    }
    let Some(state) = state.upgrade() else {
        return;
    };
    let command = {
        let app = state.borrow();
        if main_document_edits_blocked(&app) {
            return;
        }
        let Some(workspace) = app.workspace.as_ref() else {
            return;
        };
        let base = workspace.document().cmyk_black_generation();
        let controls = &app.black_generation;
        let settings = CmykBlackGeneration {
            mode: if controls.mode.selected() == 0 {
                CmykBlackGenerationMode::NeutralOnly
            } else {
                CmykBlackGenerationMode::ColoredShadows
            },
            colored_shadow_amount: controls.amount.value() / 100.0,
        };
        if settings == base {
            return;
        }
        DocumentCommand::SetCmykBlackGeneration { base, settings }
    };
    if !apply_inspector_command(&state, &command, None, false, None) {
        sync(&state.borrow());
    }
}

/// Connects both native controls without retaining the application through callback cycles.
pub(super) fn connect(state: &Rc<RefCell<AppState>>) {
    let app = state.borrow();
    let controls = &app.black_generation;
    let weak = Rc::downgrade(state);
    let syncing = Rc::clone(&controls.syncing);
    controls
        .mode
        .connect_selected_notify(move |_| changed(&weak, &syncing));
    let weak = Rc::downgrade(state);
    let syncing = Rc::clone(&controls.syncing);
    controls
        .amount
        .connect_value_changed(move |_| changed(&weak, &syncing));
}

/// Reflects authoritative history, model applicability and edit availability without issuing edits.
pub(super) fn sync(state: &AppState) {
    let controls = &state.black_generation;
    let document = state.workspace.as_ref().map(Workspace::document);
    let visible = document
        .is_some_and(|document| document.channel_model() == Some(HalftoneChannelModel::Cmyk));
    controls.syncing.set(true);
    let settings = document.map_or_else(
        CmykBlackGeneration::default,
        Document::cmyk_black_generation,
    );
    let selected = if settings.mode == CmykBlackGenerationMode::NeutralOnly {
        0
    } else {
        1
    };
    if controls.mode.selected() != selected {
        controls.mode.set_selected(selected);
    }
    let amount = settings.colored_shadow_amount * 100.0;
    if controls.amount.value() != amount {
        controls.amount.set_value(amount);
    }
    controls.root.set_visible(visible);
    let editable = visible && !main_document_edits_blocked(state);
    controls.mode.set_sensitive(editable);
    controls
        .amount
        .set_sensitive(editable && settings.mode == CmykBlackGenerationMode::ColoredShadows);
    controls.syncing.set(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves main inspector commands roundtrip both modes through private draft and main history.
    /// # Panics
    /// Panics if a second explicit command resets its mode or draft publication loses source intent.
    #[test]
    fn cmyk_black_generation_main_history_returns_to_colored_shadows() {
        let document = Document::new_default_document(
            CanvasSpec {
                width: 32.0,
                height: 24.0,
            },
            toniator_domain::SourceReference::Unassigned,
        )
        .unwrap();
        let mut history = DocumentHistory::new(DocumentSession::new(document).unwrap());
        for settings in [
            CmykBlackGeneration {
                mode: CmykBlackGenerationMode::NeutralOnly,
                colored_shadow_amount: 1.0,
            },
            CmykBlackGeneration::default(),
            CmykBlackGeneration {
                mode: CmykBlackGenerationMode::ColoredShadows,
                colored_shadow_amount: 0.25,
            },
        ] {
            let command = DocumentCommand::SetCmykBlackGeneration {
                base: history.document().cmyk_black_generation(),
                settings,
            };
            let mut draft = DocumentHistory::new_draft(&history);
            apply_main_inspector_history(&mut draft, &command).unwrap();
            assert_eq!(draft.document().cmyk_black_generation(), settings);
            apply_main_inspector_history(&mut history, &command).unwrap();
            assert_eq!(history.document().cmyk_black_generation(), settings);
            assert_eq!(history.document(), draft.document());
        }
    }
}
