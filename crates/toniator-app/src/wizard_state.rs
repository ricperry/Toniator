//! Owns the private Wizard modal state, captured authoring scope, and worker lifetime.
//! Main document authority remains in DocumentHistory and explicit publication commands.

use super::*;

/// Holds one modal Pattern Wizard clone and its independent canonical preview route.
///
/// The surface captures a stable target and compact candidate at open. Its history, source proxy,
/// tickets, texture, and widget state never alter the main workspace until its explicit Apply.
pub(super) struct PatternWizardSurface {
    pub(super) shapes: shape_library::State,
    pub(super) guide_overlay: wizard_guides::Overlay,
    pub(super) scatter_memory: scatter_memory::Memory,
    pub(super) validation: wizard_validation::Validation,
    pub(super) epoch: u64,
    pub(super) window: gtk::Window,
    pub(super) draft: Rc<RefCell<DocumentHistory>>,
    pub(super) initial_document: Document,
    pub(super) initial_workspace_revision: Revision,
    pub(super) target: InspectorTarget,
    pub(super) candidate: Option<String>,
    pub(super) captured_library_root: Option<PathBuf>,
    pub(super) captured_library_fingerprints: BTreeMap<String, PersonalLibraryFingerprint>,
    pub(super) editing_started: bool,
    pub(super) starting_new: bool,
    pub(super) gallery_cards: BTreeMap<String, gtk::ToggleButton>,
    pub(super) current_pattern_card: gtk::ToggleButton,
    pub(super) gallery_panel: gtk::ScrolledWindow,
    pub(super) page_panel: gtk::Box,
    pub(super) page_scroll: gtk::ScrolledWindow,
    pub(super) content_scroll: gtk::ScrolledWindow,
    pub(super) preview_source: WizardPreviewSource,
    pub(super) picture: gtk::Picture,
    pub(super) preview_description: gtk::Label,
    pub(super) spinner: gtk::Spinner,
    pub(super) preview_status: gtk::Label,
    pub(super) preview_details: preview_diagnostics_view::Controls,
    pub(super) status: gtk::Label,
    pub(super) breadcrumb: gtk::Label,
    pub(super) page: gtk::Box,
    pub(super) back: gtk::Button,
    pub(super) review: gtk::Button,
    pub(super) cancel: gtk::Button,
    pub(super) edit: gtk::Button,
    pub(super) new: gtk::Button,
    pub(super) undo: gtk::Button,
    pub(super) redo: gtk::Button,
    pub(super) apply: gtk::Button,
    pub(super) route: Vec<WizardRoutePage>,
    pub(super) route_index: usize,
    pub(super) transition: Option<VariantTransitionDraft>,
    pub(super) transition_invalid_control: Option<gtk::Widget>,
    pub(super) text_inputs: Vec<WizardTextInput>,
    pub(super) replacing_page: bool,
    pub(super) site_use_filter: Option<WizardSiteUseFilterDraft>,
    pub(super) ordered_output_focus: Option<PatternOutputLayerId>,
    pub(super) recipe_control_focus: Option<WizardRecipeControlFocus>,
    pub(super) dropdown_action_generation: u64,
    pub(super) restoring_dropdown_selection: bool,
    pub(super) nested_focus_controls: BTreeMap<NestedEditorFocusToken, gtk::Widget>,
    pub(super) scheduler: Arc<EvaluationScheduler>,
    pub(super) preview_submission: Option<u64>,
    pub(super) preview_session: Option<DocumentSession>,
    pub(super) preview_bridge_stop: Arc<AtomicBool>,
    pub(super) preview_bridge: Option<thread::JoinHandle<()>>,
    pub(super) invoking_edit: gtk::Button,
    pub(super) gallery: gtk::FlowBox,
    pub(super) calibration_task: Option<WizardCalibrationTask>,
}

/// Retains one terminal Wizard calibration and its private publication candidate.
pub(super) struct WizardCalibrationTask {
    pub(super) id: calibration_preparation::TaskId,
    pub(super) epoch: u64,
    pub(super) workspace_generation: u64,
    pub(super) base_document: Document,
    pub(super) base_revision: Revision,
    pub(super) candidate_document: Document,
    pub(super) candidate_revision: Revision,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) publication: WizardCalibrationPublication,
}

/// Selects which already captured private candidate consumes one accepted calibration result.
///
/// Large owned history snapshots stay boxed so this short-lived routing tag remains compact.
pub(super) enum WizardCalibrationPublication {
    DraftApply,
    GalleryApply {
        target: InspectorTarget,
        candidate_id: String,
        captured_document: Box<Document>,
        draft: Box<DocumentHistory>,
    },
    PatternSave {
        draft: Box<PatternSaveDraft>,
        action: PatternSaveAction,
        name: String,
        dialog: gtk::Window,
        status: gtk::Label,
        actions: gtk::Box,
    },
}

impl Drop for PatternWizardSurface {
    /// Cancels private evaluation and its event bridge without waiting on GTK.
    ///
    /// The application retains the dedicated worker, but no accepted cache or old bridge crosses
    /// this modal lifetime. Already queued GTK events retain their old epoch and remain stale.
    fn drop(&mut self) {
        self.preview_bridge_stop.store(true, Ordering::Release);
        self.scheduler.cancel_and_clear();
        if let Some(task) = self.calibration_task.take() {
            task.cancelled.store(true, Ordering::Release);
        }
        if let Some(bridge) = self
            .preview_bridge
            .take()
            .filter(|bridge| bridge.is_finished())
        {
            let _ = bridge.join();
        }
    }
}

/// Identifies how one live wizard text entry projects into existing domain command authority.
///
/// Descriptor inputs are probed against a disposable private history before publication. Compound
/// transition values remain frontend proposals until their complete transition is finalized by the
/// domain. The optional switch is GTK presentation state and never becomes a second persisted value.
#[derive(Clone)]
pub(super) enum WizardTextInputKind {
    DescriptorFinite(PropertyDescriptor),
    DescriptorU32(PropertyDescriptor),
    DescriptorOptionalFinite {
        descriptor: PropertyDescriptor,
        enabled: gtk::Switch,
    },
    TransitionFinite {
        field: PropertyFieldId,
        target: PropertyTarget,
    },
    TransitionU32 {
        field: PropertyFieldId,
        target: PropertyTarget,
    },
}

/// Retains one current-card text control and its local accessible error presentation.
///
/// Entries are discarded before their page widgets are removed, which disarms delayed focus-leave
/// callbacks from stale controls. Raw text stays in the live entry until a validated commit succeeds.
#[derive(Clone)]
pub(super) struct WizardTextInput {
    pub(super) label: gtk::Label,
    pub(super) entry: gtk::Entry,
    pub(super) displayed_text: String,
    pub(super) error: gtk::Label,
    pub(super) description: String,
    pub(super) kind: WizardTextInputKind,
}

/// Captures one wizard draft and its personal-library identity at Save Pattern
/// dialog creation time.
///
/// The recipe is cloned from the private wizard history. The captured root and
/// fingerprint are never replaced by a later scan; an explicit Reload action
/// must create a new capture before Save Changes can target the record again.
#[derive(Clone)]
pub(super) struct PatternSaveDraft {
    pub(super) epoch: u64,
    pub(super) recipe: PatternDefinitionRecipe,
    pub(super) calibration_document: Document,
    pub(super) calibration_channel: Option<ChannelId>,
    pub(super) saved_calibration: Option<toniator_domain::SavedCalibration>,
    pub(super) workspace_generation: u64,
    pub(super) base_document: Document,
    pub(super) base_revision: Revision,
    pub(super) candidate_revision: Revision,
    pub(super) candidate: Option<String>,
    pub(super) origin: Option<PresetOrigin>,
    pub(super) current_name: Option<String>,
    pub(super) captured_root: Option<PathBuf>,
    pub(super) captured_fingerprint: Option<PersonalLibraryFingerprint>,
}

/// Identifies one recipe-structural control across a capability-driven card rebuild.
///
/// This transient focus token carries no recipe value or command authority. It prevents the key
/// event that changes a rebuilt dropdown from falling through to the footer's Next/Review button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WizardRecipeControlFocus {
    GuideCount,
    SiteGeneration,
    Construction(usize),
    ConstructionMethod(usize),
    Descriptor(PropertyTarget, PropertyFieldId),
    TangentTone(PropertyTarget),
    ReferenceCollection(PropertyTarget, PropertyFieldId, usize),
    AppendReferenceCollection(PropertyTarget, PropertyFieldId),
    SiteUseFilter(PropertyTarget),
    SiteUseFilterTarget(PropertyTarget),
}

/// Identifies the latest deferred dropdown action on one stable wizard card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WizardDropdownActionToken {
    pub(super) generation: u64,
    pub(super) route_index: usize,
}

/// Holds one incomplete site-use filter selection outside document and history authority.
///
/// A dependent filter is not materialized until the artist explicitly chooses one domain-advertised
/// compatible output, so the wizard never fabricates a reference or publishes partial filter state.
#[derive(Clone, Debug)]
pub(super) struct WizardSiteUseFilterDraft {
    pub(super) descriptor: PropertyDescriptor,
    pub(super) kind: SiteUseFilterKind,
    pub(super) target: Option<PatternOutputLayerId>,
}

/// Names one stable capability-derived private editing page.
///
/// This presentation enum never contains a preset identity, document ID, command, or mutable
/// value. The route calculator alone maps current capability and recipe facts to this ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WizardRoutePage {
    /// Presents the domain-owned construction family choice for a new private recipe.
    PatternFamily,
    /// Presents family-specific construction, transforms, and coverage controls.
    FamilySettings,
    /// Presents site-product, cadence, collection, and site-use controls.
    SiteGeneration,
    /// Presents output response, resource, paint, visibility, and ordered-output controls.
    Rendering,
    GridArrangement,
    GuideLayout,
    Distribution,
    ParametricForm,
    SiteSource,
    SiteUse,
    Marks,
    ConnectionsMaze,
    Paths,
    Regions,
    Review,
}

/// Names the one visible wizard surface state for action and button-sensitivity projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WizardNavigationPage {
    Gallery,
    Route(WizardRoutePage),
    Review,
}

/// Holds the only source admitted to a Pattern Wizard preview evaluation.
///
/// A ready value holds the immutable neutral SVG with the captured source ID. An unavailable value
/// is visible only inside the private modal and never causes a live-artwork fallback.
#[derive(Clone)]
pub(super) enum WizardPreviewSource {
    Ready { source: ResolvedSource },
    Unavailable(String),
}

impl PatternWizardSurface {
    /// Replaces unpublished history and clears route proposals at a deliberate new workflow boundary.
    /// The caller supplies a fresh clone of the captured main history. Scroll/widget changes are
    /// private presentation; source proxy, target, main history and savepoint remain unchanged.
    pub(super) fn reset_private_history(&mut self, draft: Rc<RefCell<DocumentHistory>>) {
        self.draft = draft;
        self.editing_started = false;
        self.starting_new = false;
        self.route.clear();
        self.route_index = 0;
        self.transition = None;
        self.site_use_filter = None;
        self.ordered_output_focus = None;
        self.content_scroll.vadjustment().set_value(0.0);
        self.page_scroll.vadjustment().set_value(0.0);
    }
}
