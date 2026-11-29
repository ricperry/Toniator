#![forbid(unsafe_code)]

//! The portable, versioned `.toniator` filesystem boundary.
//!
//! Archive JSON is deliberately represented by the private version-specific
//! DTOs below. Domain structures neither derive archive serde nor know about
//! ZIP/filesystem details.

#[cfg(unix)]
use std::fs::OpenOptions;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toniator_domain::{
    ConnectionSelectionIntent, ToneSampleSpacing, AttachedCalibration, CALIBRATION_PROFILE_MEAN,
    CalibrationBinding, CalibrationKnot, CalibrationVariation, SavedCalibration,
    UniformCalibration, ArtworkWeightResponse, AuthoredCurveSegment, AuthoredPoint2,
    AuthoredStructure, AuthoredStructureDraft, AuthoredStructureId, AuthoredStructureKind,
    CanvasSpec, ChannelAppearance, ChannelGeometryResponseDelta, ChannelId, ChannelOutputResponse,
    ChannelPaint, ChannelPatternInstance, ChannelPatternLayoutDelta, ChannelResponseOverride,
    ChannelSourceMapping, ChannelState, ChannelTopology, ColorValue, ConnectedGeometryResponse,
    ConnectedGeometryResponseDelta, CoveragePolicy, CurveWinding, DensityMetric2D,
    DensityMetricDelta2D, Document, DocumentConfiguration, DocumentId, DocumentPatternSettings,
    DocumentResponseSettings, PendingRawPresetImport, PropertyFieldId, TemporalEndOverride,
    GeneralizedSiteProductDraft, GenericGuideDimensionDraft,
    GenericGuidePrototypeDraft, GuideDimension, GuideDimensionDraft, GuideDimensionId,
    GuidePrototype, GuideRepetition, HalftoneChannelModel, HalftoneChannelRole, MarkDensityMode,
    MarkGeometryResponse, MarkGeometryResponseDelta, MarkOrientation, MarkOrientationDraft,
    MarkPrototype, MazeProgram, ModeledChannelState, ParametricCurve, ParametricCurveSiteDraft,
    PathStrokeStyle, PatternDefinition, PatternDefinitionBundle, PatternDefinitionDraft,
    PatternDefinitionId, PatternDefinitionRecipe, PatternGeometryResponse, PatternMechanismId,
    PatternOutputLayerId, PatternOutputRealizationRecipe, PatternOutputResponseDelta,
    PatternOutputSettings, PatternOutputSettingsRecipe, PatternStructureRecipe,
    PhysicalPrintSizeMm, PresetMetadata, PresetRecord, PrintPreparationSettings,
    RandomSiteCharacter, RegionGeometryResponse, RegionGeometryResponseDelta,
    RegionResizeAlgorithm, RegionSamplingStrategy, RegionSourceIntent, SiteDensityModulation,
    SiteExclusionPolicy, SiteUseFilterRecipe, SourceComponent, SourceMapping,
    SourceMappingComponent, SourcePlacement, SourceReference, SourceReferenceId, SourceTone,
    SourceWeighting, SpiralCoveragePolicy, SpiralCurve, SpiralShape, StraightGuideDimension,
    StraightGuideRepetition, ValidationError,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

/// Source-free document Preset archives and guarded publication.
mod builtin_document_presets;
mod document_presets;
pub use builtin_document_presets::{
    BuiltinDocumentPreset, builtin_document_preset, builtin_document_presets,
};
/// Current-only XDG personal preset and authored-resource library authority.
pub mod personal_library;
pub use document_presets::{
    DocumentPresetError, DocumentPresetSaveOutcome, DocumentPresetWriteGuard, StagedDocumentPreset,
    capture_document_preset_destination, load_document_preset, load_document_preset_staged,
    save_document_preset,
};
pub mod export_defaults;
/// Recent source/project metadata for frontend startup navigation.
pub mod recent;

/// Project timing and End-only configuration persistence.
mod temporal;
use temporal::{EndOverrideDto, ProjectTimingDto};
/// Retained native filesystem operations; publication and cleanup policy stay with callers.
mod filesystem;
/// Caller-owned still-output encoding with atomic adjacent-file publication.
pub mod atomic_output;
mod media;
pub mod sequence;
pub mod video_output;
use media::MediaManifestDto;
pub use media::SourceMediaManifest;

pub const CONTAINER_VERSION: u32 = 2;
pub const DOCUMENT_SCHEMA_VERSION: u32 = 19;
/// Frozen schema for the source-free v3 document Preset field shape.
pub const DOCUMENT_PRESET_CONFIGURATION_SCHEMA_VERSION: u32 = 18;
/// Current source-free document Preset archive envelope version.
pub const DOCUMENT_PRESET_FORMAT_VERSION: u32 = 3;
/// Standalone pure-schema preset JSON format version. It is deliberately
/// independent from the `.toniator` container and document schema versions.
pub const PRESET_FORMAT_VERSION: u32 = 10;
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_UNCOMPRESSED_BYTES: u64 = 132 * 1024 * 1024;
/// Caps unique embedded entries independently of aggregate compressed bytes and JSON size.
pub const MAX_SOURCE_ENTRIES: usize = 10_000;

/// Failure at the standalone preset serialization boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetIoError {
    context: String,
}

impl PresetIoError {
    /// Returns the precise serialization or validation context.
    pub fn context(&self) -> &str {
        &self.context
    }
}

impl std::fmt::Display for PresetIoError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.context)
    }
}

impl std::error::Error for PresetIoError {}

/// Saves a standalone versioned preset without changing the document container.
pub fn save_preset(path: &Path, preset: &PresetRecord) -> Result<(), PresetIoError> {
    toniator_domain::validate_preset_record(preset).map_err(|error| PresetIoError {
        context: error.to_string(),
    })?;
    let bytes =
        serde_json::to_vec_pretty(&PresetEnvelopeDto::from_domain(preset)).map_err(|error| {
            PresetIoError {
                context: error.to_string(),
            }
        })?;
    fs::write(path, bytes).map_err(|error| PresetIoError {
        context: format!("{}: {error}", path.display()),
    })
}

/// Loads one current-format Preset, dropping only recognized obsolete optional numeric caches.
///
/// Authored recipe and source bytes remain untouched; unknown numeric profiles still reject.
///
/// # Errors
/// Returns file, format, recipe, or unsupported-artifact diagnostics without modifying the file.
pub fn load_preset(path: &Path) -> Result<PresetRecord, PresetIoError> {
    let bytes = fs::read(path).map_err(|error| PresetIoError {
        context: format!("{}: {error}", path.display()),
    })?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(PresetIoError {
            context: "preset JSON exceeds the 4 MiB limit".into(),
        });
    }
    let mut envelope: PresetEnvelopeDto =
        serde_json::from_slice(&bytes).map_err(|error| PresetIoError {
            context: error.to_string(),
        })?;
    if envelope.preset_format_version != PRESET_FORMAT_VERSION {
        return Err(PresetIoError {
            context: format!(
                "unsupported preset format version {}",
                envelope.preset_format_version
            ),
        });
    }
    // A current-format source-free Pattern keeps authored variation even when its optional
    // former seed-specific numeric companion is obsolete under the seed-neutral contract.
    if envelope.saved_calibration.is_some() {
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| PresetIoError {
            context: error.to_string(),
        })?;
        if value.get("saved_calibration").is_some_and(|companion| {
            obsolete_seeded_v4_companion(companion)
                || obsolete_guide_faces_v4_companion(companion)
                || obsolete_geometry_companion(companion)
        }) {
            envelope.saved_calibration = None;
        }
    }
    let preset = envelope.into_domain()?;
    toniator_domain::validate_preset_record(&preset).map_err(|error| PresetIoError {
        context: error.to_string(),
    })?;
    Ok(preset)
}

/// Recognizes only former v4 measurements whose typed recipe contains variation seeds.
///
/// Invalid or unknown payloads remain untouched so strict current artifact validation rejects
/// them. This helper never changes the authored Pattern recipe or an on-disk Preset byte.
fn obsolete_seeded_v4_companion(value: &serde_json::Value) -> bool {
    const SEED_SPECIFIC_V4: [&str; 3] = [
        "ton018-reference-fixed-canvas1024-spacings32-v4",
        "ton018-reference-fixed-canvas1024-spacings64-v4",
        "ton018-reference-fixed-canvas1024-spacings32-64-mean-v4",
    ];
    if !value.get("profile").and_then(serde_json::Value::as_str)
        .is_some_and(|profile| SEED_SPECIFIC_V4.contains(&profile)) {
        return false;
    }
    former_companion_binding(value).is_some_and(|binding| binding.has_variation_seed())
}

/// Recognizes only former generic v4 measurements of a typed Guide Faces output.
///
/// Malformed and future artifacts remain untouched for strict current-domain rejection.
fn obsolete_guide_faces_v4_companion(value: &serde_json::Value) -> bool {
    const FORMER_GUIDE_FACES: [&str; 2] = [
        "ton018-reference-fixed-canvas1024-spacings32-v4",
        "ton018-reference-fixed-canvas1024-spacings64-v4",
    ];
    value
        .get("profile")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|profile| FORMER_GUIDE_FACES.contains(&profile))
        && former_companion_binding(value).is_some_and(|binding| binding.uses_guide_faces())
}

/// Recognizes only known unmarked companions affected by corrected typed geometry producers.
///
/// Malformed identities and unknown future or partial markers remain strict artifact errors.
fn obsolete_geometry_companion(value: &serde_json::Value) -> bool {
    value
        .get("profile")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|profile| {
            former_companion_binding(value)
                .is_some_and(|binding| binding.is_obsolete_geometry_profile(profile))
        })
}

/// Decodes only the complete typed identity needed to classify an obsolete optional cache.
///
/// Failure never authorizes deletion; normal strict artifact parsing will report the error.
fn former_companion_binding(value: &serde_json::Value) -> Option<CalibrationBinding> {
    let recipe = value.get("binding_recipe")?;
    let recipe = serde_json::from_value::<PresetRecipeDto>(recipe.clone()).ok()?;
    let recipe = recipe.into_domain().ok()?;
    let aspect = value.get("density_aspect")?.as_f64()?;
    let rotation = value.get("shape_rotation_degrees")?.as_f64()?;
    CalibrationBinding::new(recipe, aspect, rotation).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedSourceFormat {
    Png,
    Svg,
    Jpeg,
    Webp,
    Bmp,
    Tiff,
    OpenExr,
    Avif,
    JpegXl,
    Gif,
    Video,
}

impl EmbeddedSourceFormat {
    /// Returns the canonical suffix used for one embedded source entry name.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::OpenExr => "exr",
            Self::Avif => "avif",
            Self::JpegXl => "jxl",
            Self::Gif => "gif",
            Self::Video => "video",
        }
    }

    /// Resolves a supported local media suffix to its persisted encoded format.
    pub fn from_extension(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "svg" => Some(Self::Svg),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "bmp" => Some(Self::Bmp),
            "tif" | "tiff" => Some(Self::Tiff),
            "exr" => Some(Self::OpenExr),
            "avif" => Some(Self::Avif),
            "jxl" => Some(Self::JpegXl),
            "gif" => Some(Self::Gif),
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "ogv" | "mpeg" | "mpg" | "ts"
            | "m2ts" | "video" => Some(Self::Video),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedSource {
    id: SourceReferenceId,
    format: EmbeddedSourceFormat,
    bytes: Arc<[u8]>,
    display_name: Option<String>,
}

impl EmbeddedSource {
    /// Retains one bounded nonempty encoded entry with a safe ID and optional display label.
    ///
    /// # Errors
    /// Rejects unsafe identifiers, control characters, empty input, or input above 128 MiB.
    pub fn new(
        id: SourceReferenceId,
        format: EmbeddedSourceFormat,
        bytes: impl Into<Arc<[u8]>>,
        display_name: Option<String>,
    ) -> Result<Self, SourceBundleError> {
        validate_source_id(&id)?;
        let bytes = bytes.into();
        if bytes.is_empty() || bytes.len() as u64 > MAX_SOURCE_BYTES {
            return Err(SourceBundleError::new(
                "source.bytes",
                "source bytes must contain 1 byte through 128 MiB",
            ));
        }
        if display_name
            .as_ref()
            .is_some_and(|name| name.chars().any(char::is_control))
        {
            return Err(SourceBundleError::new(
                "source.display_name",
                "display name contains a control character",
            ));
        }
        Ok(Self {
            id,
            format,
            bytes,
            display_name,
        })
    }

    pub fn id(&self) -> &SourceReferenceId {
        &self.id
    }
    pub const fn format(&self) -> EmbeddedSourceFormat {
        self.format
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    /// Shares immutable compressed media with a worker without copying the source payload.
    pub fn shared_bytes(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }
    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBundle {
    entries: BTreeMap<SourceReferenceId, EmbeddedSource>,
    media: Option<SourceMediaManifest>,
}

impl SourceBundle {
    /// Collects uniquely identified source entries under the aggregate byte and entry bounds.
    ///
    /// A single entry defaults to its corresponding still, GIF, or video manifest. Empty bundles
    /// support source-less drafts; multiple entries require an explicit ordered media manifest.
    ///
    /// # Errors
    /// Rejects duplicate IDs, aggregate source bytes above 128 MiB, or excessive entry counts.
    pub fn new(
        entries: impl IntoIterator<Item = EmbeddedSource>,
    ) -> Result<Self, SourceBundleError> {
        let mut mapped = BTreeMap::new();
        let mut bytes = 0_u64;
        for entry in entries {
            bytes = bytes.checked_add(entry.bytes.len() as u64).ok_or_else(|| {
                SourceBundleError::new("source.bytes", "aggregate source size overflowed")
            })?;
            if bytes > MAX_SOURCE_BYTES || mapped.len() >= MAX_SOURCE_ENTRIES {
                return Err(SourceBundleError::new(
                    "source.limits",
                    "source bundle exceeds aggregate byte or entry limits",
                ));
            }
            if mapped.insert(entry.id.clone(), entry).is_some() {
                return Err(SourceBundleError::new(
                    "source.id",
                    "source IDs must be unique",
                ));
            }
        }
        let media = if mapped.len() == 1 {
            let source = mapped.values().next().expect("one entry");
            Some(match source.format {
                EmbeddedSourceFormat::Gif => SourceMediaManifest::AnimatedImage {
                    source_id: source.id.clone(),
                },
                EmbeddedSourceFormat::Video => SourceMediaManifest::Video {
                    source_id: source.id.clone(),
                },
                _ => SourceMediaManifest::StillImage {
                    source_id: source.id.clone(),
                },
            })
        } else {
            None
        };
        Ok(Self {
            entries: mapped,
            media,
        })
    }
    /// Binds explicit ordered media ownership to a bounded set of encoded entries.
    ///
    /// # Errors
    /// Rejects missing or unreferenced entries, incompatible formats, or invalid sequence order.
    pub fn new_media(
        entries: impl IntoIterator<Item = EmbeddedSource>,
        media: SourceMediaManifest,
    ) -> Result<Self, SourceBundleError> {
        let mut bundle = Self::new(entries)?;
        media.validate(&bundle)?;
        bundle.media = Some(media);
        Ok(bundle)
    }
    /// Returns the source container and authored sequence order, independent of document settings.
    pub fn media(&self) -> Option<&SourceMediaManifest> {
        self.media.as_ref()
    }
    pub fn get(&self, id: &SourceReferenceId) -> Option<&EmbeddedSource> {
        self.entries.get(id)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn entries(&self) -> impl ExactSizeIterator<Item = &EmbeddedSource> {
        self.entries.values()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredVersions {
    container: u32,
    document: u32,
}
impl StoredVersions {
    pub const fn new(container: u32, document: u32) -> Self {
        Self {
            container,
            document,
        }
    }
    pub const fn container(&self) -> u32 {
        self.container
    }
    pub const fn document(&self) -> u32 {
        self.document
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedDocument {
    document: Document,
    sources: SourceBundle,
    versions: StoredVersions,
}
impl LoadedDocument {
    pub fn document(&self) -> &Document {
        &self.document
    }
    pub fn sources(&self) -> &SourceBundle {
        &self.sources
    }
    pub const fn versions(&self) -> StoredVersions {
        self.versions
    }
}

#[derive(Debug)]
pub enum LoadError {
    Filesystem { path: PathBuf, context: String },
    Archive { context: String },
    Json { context: String },
    Version { context: String },
    EntryTopology { context: String },
    Limits { context: String },
    Integrity { context: String },
    SourceDocumentMismatch { context: String },
    DomainValidation { context: String },
}

#[derive(Debug)]
pub enum SaveError {
    Filesystem { path: PathBuf, context: String },
    EntryTopology { context: String },
    Limits { context: String },
    SourceDocumentMismatch { context: String },
    DomainValidation { context: String },
    Archive { context: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBundleError {
    path: &'static str,
    context: &'static str,
}
impl SourceBundleError {
    const fn new(path: &'static str, context: &'static str) -> Self {
        Self { path, context }
    }
    pub const fn path(&self) -> &'static str {
        self.path
    }
    pub const fn context(&self) -> &'static str {
        self.context
    }
}
impl std::fmt::Display for SourceBundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.context)
    }
}
impl std::error::Error for SourceBundleError {}

macro_rules! error_accessors {
    ($name:ident) => {
        impl $name {
            pub const fn path(&self) -> &'static str {
                match self {
                    Self::Filesystem { .. } => "filesystem",
                    Self::Archive { .. } => "archive",
                    Self::Json { .. } => "document.json",
                    Self::Version { .. } => "version",
                    Self::EntryTopology { .. } => "archive.entries",
                    Self::Limits { .. } => "archive.limits",
                    Self::Integrity { .. } => "source.integrity",
                    Self::SourceDocumentMismatch { .. } => "source.document",
                    Self::DomainValidation { .. } => "document.validation",
                }
            }
            pub fn context(&self) -> &str {
                match self {
                    Self::Filesystem { context, .. }
                    | Self::Archive { context }
                    | Self::Json { context }
                    | Self::Version { context }
                    | Self::EntryTopology { context }
                    | Self::Limits { context }
                    | Self::Integrity { context }
                    | Self::SourceDocumentMismatch { context }
                    | Self::DomainValidation { context } => context,
                }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}: {}", self.path(), self.context())
            }
        }
        impl std::error::Error for $name {}
    };
}
error_accessors!(LoadError);

impl SaveError {
    pub const fn path(&self) -> &'static str {
        match self {
            Self::Filesystem { .. } => "filesystem",
            Self::EntryTopology { .. } => "archive.entries",
            Self::Limits { .. } => "archive.limits",
            Self::SourceDocumentMismatch { .. } => "source.document",
            Self::DomainValidation { .. } => "document.validation",
            Self::Archive { .. } => "archive",
        }
    }
    pub fn context(&self) -> &str {
        match self {
            Self::Filesystem { context, .. }
            | Self::EntryTopology { context }
            | Self::Limits { context }
            | Self::SourceDocumentMismatch { context }
            | Self::DomainValidation { context }
            | Self::Archive { context } => context,
        }
    }
}
impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path(), self.context())
    }
}
impl std::error::Error for SaveError {}

/// Validates ordinary ZIP32 central-directory topology from the bounded end-record search tail.
///
/// Container 2 writes bounded source entries. The raw directory span and every record boundary are
/// checked before the ZIP reader can ignore records beyond the end record's declared cardinality or
/// collapse duplicate names in its internal map.
///
/// # Errors
///
/// Returns an archive diagnostic for missing, truncated, multidisk, inconsistent, or ZIP64 end
/// records; the current container writer emits none of those forms.
fn declared_zip_entry_count<R: Read + Seek>(file: &mut R, length: u64) -> Result<usize, LoadError> {
    const END_RECORD_BYTES: u64 = 22;
    const MAX_COMMENT_BYTES: u64 = u16::MAX as u64;
    let tail_start = length.saturating_sub(END_RECORD_BYTES + MAX_COMMENT_BYTES);
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|error| LoadError::Archive {
            context: error.to_string(),
        })?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)
        .map_err(|error| LoadError::Archive {
            context: error.to_string(),
        })?;
    let end = tail
        .windows(4)
        .rposition(|value| value == b"PK\x05\x06")
        .ok_or_else(|| LoadError::Archive {
            context: "ZIP end-of-central-directory record is missing".into(),
        })?;
    if end + END_RECORD_BYTES as usize > tail.len() {
        return Err(LoadError::Archive {
            context: "ZIP end-of-central-directory record is truncated".into(),
        });
    }
    let disk = u16::from_le_bytes([tail[end + 4], tail[end + 5]]);
    let central_disk = u16::from_le_bytes([tail[end + 6], tail[end + 7]]);
    let disk_entries = u16::from_le_bytes([tail[end + 8], tail[end + 9]]);
    let total_entries = u16::from_le_bytes([tail[end + 10], tail[end + 11]]);
    let central_size = u32::from_le_bytes([
        tail[end + 12],
        tail[end + 13],
        tail[end + 14],
        tail[end + 15],
    ]) as u64;
    let central_offset = u32::from_le_bytes([
        tail[end + 16],
        tail[end + 17],
        tail[end + 18],
        tail[end + 19],
    ]) as u64;
    let comment_length = u16::from_le_bytes([tail[end + 20], tail[end + 21]]) as usize;
    if end + END_RECORD_BYTES as usize + comment_length != tail.len() {
        return Err(LoadError::Archive {
            context: "ZIP end-of-central-directory comment length is inconsistent".into(),
        });
    }
    if disk != 0 || central_disk != 0 || disk_entries != total_entries {
        return Err(LoadError::Archive {
            context: "multidisk ZIP containers are unsupported".into(),
        });
    }
    if total_entries == u16::MAX {
        return Err(LoadError::Archive {
            context: "ZIP64 entry cardinality is unsupported by container 2".into(),
        });
    }
    let end_offset = tail_start + end as u64;
    if central_offset.checked_add(central_size) != Some(end_offset) {
        return Err(LoadError::Archive {
            context: "ZIP central-directory offset or size is inconsistent".into(),
        });
    }
    file.seek(SeekFrom::Start(central_offset))
        .map_err(|error| LoadError::Archive {
            context: error.to_string(),
        })?;
    let central_end = central_offset + central_size;
    let mut cursor = central_offset;
    let mut scanned_entries = 0_usize;
    while cursor < central_end {
        const CENTRAL_HEADER_BYTES: u64 = 46;
        if central_end - cursor < CENTRAL_HEADER_BYTES {
            return Err(LoadError::Archive {
                context: "ZIP central-directory record is truncated".into(),
            });
        }
        let mut header = [0_u8; CENTRAL_HEADER_BYTES as usize];
        file.read_exact(&mut header)
            .map_err(|error| LoadError::Archive {
                context: error.to_string(),
            })?;
        if &header[..4] != b"PK\x01\x02" {
            return Err(LoadError::Archive {
                context: "ZIP central-directory record signature is invalid".into(),
            });
        }
        let name_length = u16::from_le_bytes([header[28], header[29]]) as u64;
        let extra_length = u16::from_le_bytes([header[30], header[31]]) as u64;
        let comment_length = u16::from_le_bytes([header[32], header[33]]) as u64;
        let record_length = CENTRAL_HEADER_BYTES + name_length + extra_length + comment_length;
        let record_end = cursor
            .checked_add(record_length)
            .ok_or_else(|| LoadError::Archive {
                context: "ZIP central-directory record length overflows".into(),
            })?;
        if record_end > central_end {
            return Err(LoadError::Archive {
                context: "ZIP central-directory record exceeds its declared span".into(),
            });
        }
        file.seek(SeekFrom::Start(record_end))
            .map_err(|error| LoadError::Archive {
                context: error.to_string(),
            })?;
        cursor = record_end;
        scanned_entries += 1;
    }
    if scanned_entries != total_entries as usize {
        return Err(LoadError::EntryTopology {
            context: "duplicate or conflicting central-directory entry names".into(),
        });
    }
    Ok(scanned_entries)
}

/// Loads the current project schema with portable media from container 2; other schema versions are rejected.
///
/// Raw central-directory cardinality is retained before `zip` can collapse duplicate names;
/// topology, limits, integrity, and current-domain validation then complete transactionally.
///
/// # Errors
///
/// Returns a stable filesystem, archive, topology, limit, JSON, integrity, or domain error without
/// publishing a partial document or source bundle.
pub fn load(path: &Path) -> Result<LoadedDocument, LoadError> {
    let file = File::open(path).map_err(|error| LoadError::Filesystem {
        path: path.to_owned(),
        context: error.to_string(),
    })?;
    load_opened(path, file)
}

/// Loads a project with the current strict schema from an opened file.
///
/// This internal seam lets archive-kind dispatch retain the exact no-follow
/// file identity it inspected instead of reopening a potentially replaced
/// path. Ordinary `load` delegates here after its existing path open.
///
/// # Errors
///
/// Returns the same bounded archive, topology, version, integrity, source, and
/// domain diagnostics as `load` without publishing partial state.
fn load_opened(path: &Path, mut file: File) -> Result<LoadedDocument, LoadError> {
    let metadata = file.metadata().map_err(|error| LoadError::Filesystem {
        path: path.to_owned(),
        context: error.to_string(),
    })?;
    if !metadata.file_type().is_file() {
        return Err(LoadError::Filesystem {
            path: path.to_owned(),
            context: "project input must be a regular file".into(),
        });
    }
    if metadata.len() > MAX_ARCHIVE_BYTES {
        return Err(LoadError::Limits {
            context: "archive exceeds the 256 MiB limit".into(),
        });
    }
    let declared_entry_count = declared_zip_entry_count(&mut file, metadata.len())?;
    let mut archive = ZipArchive::new(file).map_err(|error| LoadError::Archive {
        context: error.to_string(),
    })?;
    if archive.len() != declared_entry_count {
        return Err(LoadError::EntryTopology {
            context: "duplicate or conflicting central-directory entry names".into(),
        });
    }
    if !(2..=MAX_SOURCE_ENTRIES + 2).contains(&archive.len()) {
        return Err(LoadError::EntryTopology {
            context: "archive must contain document.json and bounded source entries, with an optional empty sources/ marker".into(),
        });
    }

    let mut names = HashSet::new();
    let mut uncompressed = 0_u64;
    let mut document_index = None;
    let mut source_indices = BTreeMap::new();
    let mut sources_marker = false;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| LoadError::Archive {
                context: error.to_string(),
            })?;
        let name = entry.name().to_owned();
        if !safe_archive_name(&name) {
            return Err(LoadError::EntryTopology {
                context: format!("unsafe archive entry name: {name:?}"),
            });
        }
        if !names.insert(name.clone()) {
            return Err(LoadError::EntryTopology {
                context: format!("duplicate archive entry: {name}"),
            });
        }
        if entry.encrypted() {
            return Err(LoadError::Archive {
                context: format!("encrypted entry is unsupported: {name}"),
            });
        }
        uncompressed = uncompressed
            .checked_add(entry.size())
            .ok_or_else(|| LoadError::Limits {
                context: "uncompressed size overflow".into(),
            })?;
        if uncompressed > MAX_UNCOMPRESSED_BYTES {
            return Err(LoadError::Limits {
                context: "total uncompressed data exceeds the 132 MiB limit".into(),
            });
        }
        match name.as_str() {
            "sources/" => {
                if !entry.is_dir() || entry.size() != 0 {
                    return Err(LoadError::EntryTopology {
                        context: "sources/ must be an empty directory marker".into(),
                    });
                }
                if sources_marker {
                    return Err(LoadError::EntryTopology {
                        context: "duplicate sources/ directory marker".into(),
                    });
                }
                sources_marker = true;
            }
            "document.json" if entry.is_file() => {
                if document_index.replace(index).is_some() {
                    return Err(LoadError::EntryTopology {
                        context: "multiple document.json file entries".into(),
                    });
                }
                ensure_supported_file_compression(&name, entry.compression())?;
            }
            _ if name.starts_with("sources/") && entry.is_file() => {
                source_indices.insert(name.clone(), index);
                ensure_supported_file_compression(&name, entry.compression())?;
            }
            _ => {
                return Err(LoadError::EntryTopology {
                    context: format!("unexpected archive entry: {name}"),
                });
            }
        }
    }
    let document_index = document_index.ok_or_else(|| LoadError::EntryTopology {
        context: "missing document.json".into(),
    })?;
    let document_bytes = read_limited(
        &mut archive,
        document_index,
        MAX_DOCUMENT_BYTES,
        "document.json",
    )?;
    let envelope: VersionEnvelope =
        serde_json::from_slice(&document_bytes).map_err(|error| LoadError::Json {
            context: error.to_string(),
        })?;
    if envelope.container_version != CONTAINER_VERSION {
        return Err(LoadError::Version {
            context: format!(
                "unsupported container version {}",
                envelope.container_version
            ),
        });
    }
    let (document, manifests, media_manifest) = match envelope.document_schema_version {
        DOCUMENT_SCHEMA_VERSION => {
            let mut ignored = Vec::new();
            let mut deserializer = serde_json::Deserializer::from_slice(&document_bytes);
            let stored: StoredDocumentDtoV13 =
                serde_ignored::deserialize(&mut deserializer, |path| {
                    ignored.push(path.to_string())
                })
                .map_err(|error| LoadError::Json {
                    context: error.to_string(),
                })?;
            deserializer.end().map_err(|error| LoadError::Json {
                context: error.to_string(),
            })?;
            if !ignored.is_empty() {
                return Err(LoadError::Json {
                    context: format!("unknown field at {}", ignored.join(", ")),
                });
            }
            (
                stored.document.into_domain().map_err(domain_error)?,
                stored.sources,
                stored.media,
            )
        }
        value => {
            return Err(LoadError::Version {
                context: format!("unsupported document schema version {value}"),
            });
        }
    };
    let sources = media::read_bundle(&mut archive, &source_indices, manifests, media_manifest)?;
    let source_id = sources
        .media()
        .and_then(SourceMediaManifest::primary_source_id)
        .expect("validated media has a primary source");
    match document.source() {
        SourceReference::Assigned(id) if id == source_id => {}
        _ => {
            return Err(LoadError::SourceDocumentMismatch {
                context: "document source reference must match the primary media source".into(),
            });
        }
    }
    Ok(LoadedDocument {
        document,
        sources,
        versions: StoredVersions::new(CONTAINER_VERSION, envelope.document_schema_version),
    })
}

fn ensure_supported_file_compression(
    name: &str,
    method: CompressionMethod,
) -> Result<(), LoadError> {
    if matches!(
        method,
        CompressionMethod::Stored | CompressionMethod::Deflated
    ) {
        return Ok(());
    }
    Err(LoadError::Archive {
        context: format!(
            "unsupported compression method {method:?} for entry {name}; only Stored or Deflated file entries are accepted"
        ),
    })
}

/// Saves one fully source-backed document with the current schema and a deterministic
/// container-2 media manifest.
///
/// # Errors
/// Rejects invalid documents, mismatched source ownership, oversized JSON, and filesystem/archive
/// failures. Atomic replacement publishes only a fully written and synchronized archive.
pub fn save(path: &Path, document: &Document, sources: &SourceBundle) -> Result<(), SaveError> {
    document.validate().map_err(save_domain_error)?;
    let source_id = match document.source() {
        SourceReference::Assigned(id) => id,
        SourceReference::Unassigned => {
            return Err(SaveError::SourceDocumentMismatch {
                context: "saving requires an assigned document source".into(),
            });
        }
    };
    let media = sources
        .media()
        .ok_or_else(|| SaveError::SourceDocumentMismatch {
            context: "source media manifest is missing".into(),
        })?;
    media
        .validate(sources)
        .map_err(|error| SaveError::SourceDocumentMismatch {
            context: error.to_string(),
        })?;
    if media.primary_source_id() != Some(source_id) {
        return Err(SaveError::SourceDocumentMismatch {
            context: "document must reference the primary media source".into(),
        });
    }
    let dto = StoredDocumentDtoV13::from_domain(document, sources)?;
    let mut document_json = serde_json::to_vec(&dto).map_err(|error| SaveError::Archive {
        context: error.to_string(),
    })?;
    document_json.push(b'\n');
    if document_json.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(SaveError::Limits {
            context: "document.json exceeds the 4 MiB container limit".into(),
        });
    }
    #[cfg(windows)]
    {
        let mut staging =
            filesystem::Staging::create(path).map_err(|error| SaveError::Filesystem {
                path: path.to_owned(),
                context: error.to_string(),
            })?;
        let file = staging.file().map_err(|error| SaveError::Filesystem {
            path: path.to_owned(),
            context: error.to_string(),
        })?;
        write_archive(file, &document_json, sources)?;
        staging
            .rename(filesystem::PublishMode::Replace)
            .map_err(|error| SaveError::Filesystem {
                path: path.to_owned(),
                context: error.to_string(),
            })
    }
    #[cfg(unix)]
    {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let (temporary_path, file) = create_temp(parent, path)?;
        let result = write_archive(file, &document_json, sources);
        match result.and_then(|()| {
            fs::rename(&temporary_path, path).map_err(|error| SaveError::Filesystem {
                path: path.to_owned(),
                context: error.to_string(),
            })
        }) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary_path);
                Err(error)
            }
        }
    }
}

/// Writes and synchronizes all declared media entries in stable ID order.
///
/// # Errors
/// Returns the first archive/write/synchronization failure without publishing the temporary file.
fn write_archive(
    file: File,
    document_json: &[u8],
    sources: &SourceBundle,
) -> Result<(), SaveError> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o100644);
    let mut writer = ZipWriter::new(file);
    writer
        .start_file("document.json", options)
        .map_err(|error| SaveError::Archive {
            context: error.to_string(),
        })?;
    writer
        .write_all(document_json)
        .map_err(|error| SaveError::Archive {
            context: error.to_string(),
        })?;
    for (index, source) in sources.entries().enumerate() {
        writer
            .start_file(media::entry_name(index, source.format()), options)
            .map_err(|error| SaveError::Archive {
                context: error.to_string(),
            })?;
        writer
            .write_all(source.bytes())
            .map_err(|error| SaveError::Archive {
                context: error.to_string(),
            })?;
    }
    let file = writer.finish().map_err(|error| SaveError::Archive {
        context: error.to_string(),
    })?;
    file.sync_all().map_err(|error| SaveError::Filesystem {
        path: PathBuf::new(),
        context: error.to_string(),
    })
}

/// Allocates one exclusive adjacent Unix temporary file without replacing existing entries.
/// # Errors
/// Returns create failures or exhausted bounded candidate names before destination publication.
#[cfg(unix)]
fn create_temp(parent: &Path, destination: &Path) -> Result<(PathBuf, File), SaveError> {
    for attempt in 0..128_u32 {
        let candidate = parent.join(format!(
            ".{}.toniator-{}-{}.tmp",
            destination
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document"),
            std::process::id(),
            attempt
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(SaveError::Filesystem {
                    path: candidate,
                    context: error.to_string(),
                });
            }
        }
    }
    Err(SaveError::Filesystem {
        path: destination.to_owned(),
        context: "could not allocate a unique temporary file".into(),
    })
}

/// Reads one bounded ZIP entry and checks both advertised and actual expanded length.
///
/// # Errors
/// Returns archive/read failures or a limit diagnostic before returning any oversized payload.
fn read_limited<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    limit: u64,
    name: &str,
) -> Result<Vec<u8>, LoadError> {
    let mut entry = archive
        .by_index(index)
        .map_err(|error| LoadError::Archive {
            context: error.to_string(),
        })?;
    if entry.size() > limit {
        return Err(LoadError::Limits {
            context: format!("{name} exceeds its current size limit"),
        });
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| LoadError::Archive {
            context: error.to_string(),
        })?;
    if bytes.len() as u64 > limit {
        return Err(LoadError::Limits {
            context: format!("{name} exceeds its current size limit"),
        });
    }
    Ok(bytes)
}

fn safe_archive_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains(':')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(char::is_control)
}
fn validate_source_id(id: &SourceReferenceId) -> Result<(), SourceBundleError> {
    let value = id.as_str();
    if value == "."
        || value == ".."
        || value.contains(':')
        || value.contains("..")
        || value.chars().any(char::is_control)
    {
        return Err(SourceBundleError::new(
            "source.id",
            "source ID is not a safe archive component",
        ));
    }
    Ok(())
}
fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn dto_source_id(value: &str) -> Result<SourceReferenceId, ValidationError> {
    SourceReferenceId::new(value.to_owned())
}
fn domain_error(error: ValidationError) -> LoadError {
    LoadError::DomainValidation {
        context: error.to_string(),
    }
}
fn save_domain_error(error: ValidationError) -> SaveError {
    SaveError::DomainValidation {
        context: error.to_string(),
    }
}

#[derive(Deserialize)]
struct VersionEnvelope {
    container_version: u32,
    document_schema_version: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetEnvelopeDto {
    preset_format_version: u32,
    metadata: PresetMetadataDto,
    recipe: PresetRecipeDto,
    #[serde(default)]
    saved_calibration: Option<SavedCalibrationDto>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetMetadataDto {
    id: String,
    name: String,
    category: String,
    description: String,
    thumbnail: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetRecipeDto {
    structure: PresetStructureRecipeDto,
    output_settings: Vec<PatternOutputSettingsRecipeDtoV3>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternOutputSettingsRecipeDtoV3 {
    source_filter: SiteUseFilterRecipeDtoV3,
    response: PatternGeometryResponseDto,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SiteUseFilterRecipeDtoV3 {
    All,
    SitesUsedBy { output_index: usize },
    SitesUnusedBy { output_index: usize },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PresetStructureRecipeDto {
    StraightGrid {
        name: String,
        coverage: CoverageDtoV6,
    },
    GeneralizedStraightGuides {
        name: String,
        coverage: CoverageDtoV6,
        dimensions: Vec<GuideDimensionDraftDto>,
        product: GeneralizedSiteProductDraftDto,
        orientation: MarkOrientationDraftDto,
    },
    GenericGuides {
        name: String,
        coverage: CoverageDtoV6,
        dimensions: Vec<GenericGuideDimensionDraftDtoV4>,
        product: GeneralizedSiteProductDraftDto,
        orientation: MarkOrientationDraftDto,
    },
    RandomSites {
        name: String,
        coverage: CoverageDtoV6,
        character: RandomSiteCharacterDtoV6,
        nominal_spacing: Option<f64>,
        seed: u32,
        density_modulation: SiteDensityModulationDtoV6,
        exclusion: SiteExclusionPolicyDtoV6,
        maximum_attempts: u32,
        maximum_neighbor_checks: u32,
        refinement: RandomSiteRefinementDtoV6,
    },
    ParametricCurve {
        name: String,
        coverage: CoverageDtoV6,
        curve: ParametricCurveDtoV6,
        spiral_coverage: SpiralCoveragePolicyDtoV3,
        repetition: GuideRepetitionDtoV6,
        sites: Option<ParametricCurveSiteRecipeDtoV3>,
    },
    ConnectionPaths {
        selection: ConnectionSelectionIntent,
        definition: Box<PresetStructureRecipeDto>,
        program: ConnectionProgramDtoV6,
        style: PathStrokeStyle,
    },
    MazeWalls {
        definition: Box<PresetStructureRecipeDto>,
        program: MazeProgramDtoV6,
        style: PathStrokeStyle,
    },
    AuthoredClosedShapeMarks {
        definition: Box<PresetStructureRecipeDto>,
        resource_index: usize,
    },
    CurveMotifPaths {
        tone_sample_spacing: ToneSampleSpacing,
        definition: Box<PresetStructureRecipeDto>,
        resource_index: usize,
        style: PathStrokeStyle,
        mirror_alternate_rows: bool,
        alternate_row_phase: Option<f64>,
    },
    VoronoiRegions {
        definition: Box<PresetStructureRecipeDto>,
    },
    GuideFaceRegions {
        definition: Box<PresetStructureRecipeDto>,
        dimension_indices: Vec<usize>,
    },
    OrderedOutputs {
        definition: Box<PresetStructureRecipeDto>,
        outputs: Vec<PatternOutputRealizationRecipeDtoV3>,
    },
    AuthoredResources {
        resources: Vec<AuthoredStructureDraftDtoV4>,
        definition: Box<PresetStructureRecipeDto>,
    },
}

/// Required current tagged spiral extent intent shared by recipes and document mechanisms.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SpiralCoveragePolicyDtoV3 {
    Fixed,
    CoverCanvas,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ParametricCurveSiteRecipeDtoV3 {
    interval: f64,
    phase: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PatternOutputRealizationRecipeDtoV3 {
    Marks,
    AdaptiveSquareMarks,
    AdaptiveSquareBlueNoiseMarks,
    AuthoredClosedShapeMarks {
        resource_index: usize,
        orientation: MarkOrientationDraftDto,
    },
    StructuralPaths {
        tone_sample_spacing: ToneSampleSpacing,
        style: PathStrokeStyle,
    },
    CurveMotifPaths {
        tone_sample_spacing: ToneSampleSpacing,
        resource_index: usize,
        style: PathStrokeStyle,
        mirror_alternate_rows: bool,
        alternate_row_phase: Option<f64>,
    },
    ConnectionPaths {
        selection: ConnectionSelectionIntent,
        program: ConnectionProgramDtoV6,
        style: PathStrokeStyle,
    },
    MazeWalls {
        program: MazeProgramDtoV6,
        style: PathStrokeStyle,
    },
    VoronoiRegions,
    GuideFaceRegions {
        dimension_indices: Vec<usize>,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuideDimensionDraftDto {
    baseline_angle_degrees: f64,
    phase: f64,
    spacing_multiplier: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenericGuideDimensionDraftDtoV4 {
    baseline_angle_degrees: f64,
    phase: f64,
    prototype: GenericGuidePrototypeDraftDtoV4,
    repetition: GuideRepetitionDtoV6,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GenericGuidePrototypeDraftDtoV4 {
    AuthoredOpenPathReference {
        resource_index: usize,
    },
    CircularArc {
        center: AuthoredPointDtoV6,
        radius: f64,
        start_angle_degrees: f64,
        sweep_angle_degrees: f64,
    },
}

/// Current preset-v4 ID-free authored resource retained by the root recipe table.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthoredStructureDraftDtoV4 {
    kind: AuthoredStructureKindDtoV6,
    segments: Vec<AuthoredCurveSegmentDtoV6>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GeneralizedSiteProductDraftDto {
    Intersections {
        dimension_indices: Vec<usize>,
        merge_epsilon: f64,
    },
    AlongGuides {
        dimension_indices: Vec<usize>,
        interval_multiplier: f64,
        phase: f64,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum MarkOrientationDraftDto {
    Fixed,
    GuideTangent { dimension_index: usize },
    GuideNormal { dimension_index: usize },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceManifestDto {
    id: String,
    entry_name: String,
    format: EmbeddedSourceFormatDto,
    byte_length: u64,
    sha256: String,
    display_name: Option<String>,
}
/// Unpublished shared project fields projected before the schema-versioned envelope.
struct StoredDocumentParts {
    document: DocumentDtoBase,
    sources: Vec<SourceManifestDto>,
    media: MediaManifestDto,
}

/// The current project envelope stores last-ALL Appearance and channel response intent.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDocumentDtoV13 {
    container_version: u32,
    document_schema_version: u32,
    document: DocumentDtoV13,
    sources: Vec<SourceManifestDto>,
    media: MediaManifestDto,
}

impl StoredDocumentDtoV13 {
    /// Projects current document authority and source identity into the strict project envelope.
    ///
    /// # Errors
    /// Returns a save error before publication if source, configuration, or media projection fails.
    fn from_domain(document: &Document, sources: &SourceBundle) -> Result<Self, SaveError> {
        let parts = StoredDocumentParts::from_domain(document, sources)?;
        Ok(Self {
            container_version: CONTAINER_VERSION,
            document_schema_version: DOCUMENT_SCHEMA_VERSION,
            document: DocumentDtoV13::from_base(document, parts.document),
            sources: parts.sources,
            media: parts.media,
        })
    }
}

impl StoredDocumentParts {
    /// Projects common document fields and the source manifest before current-schema packaging.
    ///
    /// # Errors
    ///
    /// Returns a save error when the document cannot be represented by current persistence.
    fn from_domain(document: &Document, sources: &SourceBundle) -> Result<Self, SaveError> {
        Ok(Self {
            document: DocumentDtoBase::from_domain(document)?,
            sources: sources
                .entries()
                .enumerate()
                .map(|(index, source)| SourceManifestDto {
                    id: source.id().as_str().into(),
                    entry_name: media::entry_name(index, source.format()),
                    format: source.format().into(),
                    byte_length: source.bytes().len() as u64,
                    sha256: sha256_hex(source.bytes()),
                    display_name: source.display_name().map(str::to_owned),
                })
                .collect(),
            media: MediaManifestDto::from_media(sources.media().ok_or_else(|| {
                SaveError::SourceDocumentMismatch {
                    context: "source media manifest is missing".into(),
                }
            })?),
        })
    }
}

/// Shared current project fields before project-only print intent is attached.
struct DocumentDtoBase {
    id: u64,
    canvas: CanvasDto,
    source_reference_id: String,
    project_timing: ProjectTimingDto,
    configuration: DocumentConfigurationDtoV12,
}

impl DocumentDtoBase {
    /// Projects current authored configuration without runtime frame state.
    ///
    /// # Errors
    /// Rejects an unassigned source or incoherent channel configuration before an archive is written.
    fn from_domain(document: &Document) -> Result<Self, SaveError> {
        let source_reference_id = match document.source() {
            SourceReference::Assigned(id) => id.as_str().to_owned(),
            SourceReference::Unassigned => {
                return Err(SaveError::SourceDocumentMismatch {
                    context: "saving requires an assigned document source".into(),
                });
            }
        };
        Ok(Self {
            id: document.id().0,
            canvas: CanvasDto {
                width: document.canvas().width,
                height: document.canvas().height,
            },
            source_reference_id,
            project_timing: ProjectTimingDto::from_domain(document.project_timing()),
            configuration: DocumentConfigurationDtoV12::from_domain(document)?,
        })
    }
}

/// Required project-only print intent accompanies the current shared configuration.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentDtoV13 {
    id: u64,
    canvas: CanvasDto,
    source_reference_id: String,
    project_timing: ProjectTimingDto,
    print_preparation: PrintPreparationDto,
    #[serde(flatten)]
    configuration: DocumentConfigurationDtoV12,
}

impl DocumentDtoV13 {
    /// Adds project print intent to the validated current shared configuration fields.
    fn from_base(document: &Document, base: DocumentDtoBase) -> Self {
        Self {
            id: base.id,
            canvas: base.canvas,
            source_reference_id: base.source_reference_id,
            project_timing: base.project_timing,
            print_preparation: PrintPreparationDto::from_domain(document.print_preparation()),
            configuration: base.configuration,
        }
    }

    /// Rebuilds the current strict-schema document before a loaded archive commits.
    ///
    /// # Errors
    /// Returns source, configuration, temporal, or print-intent validation diagnostics without publishing partial state.
    fn into_domain(self) -> Result<Document, ValidationError> {
        let source = SourceReference::Assigned(dto_source_id(&self.source_reference_id)?);
        let timing = self.project_timing.into_domain()?;
        let document = self.configuration.into_document(
            DocumentId(self.id),
            CanvasSpec {
                width: self.canvas.width,
                height: self.canvas.height,
            },
            source,
        )?;
        let overrides = document.temporal_end_overrides().to_vec();
        document
            .with_temporal_authority(timing, overrides)?
            .with_print_preparation(self.print_preparation.into_domain()?)
    }
}

/// Project-only physical placement and advisory thresholds in canonical millimetres.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrintPreparationDto {
    #[serde(deserialize_with = "deserialize_required_option")]
    physical_size_mm: Option<PhysicalPrintSizeDto>,
    minimum_positive_feature_width_mm: f64,
    minimum_negative_gap_width_mm: f64,
}

/// Requires an explicit nullable field so current project archives cannot omit placement intent.
///
/// # Errors
/// Returns the field decoder's error for a non-object or malformed placement.
fn deserialize_required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

impl PrintPreparationDto {
    /// Projects validated project intent without persisting a UI display unit.
    fn from_domain(settings: &PrintPreparationSettings) -> Self {
        Self {
            physical_size_mm: settings.size_mm().map(PhysicalPrintSizeDto::from_domain),
            minimum_positive_feature_width_mm: settings.minimum_positive_feature_width_mm(),
            minimum_negative_gap_width_mm: settings.minimum_negative_gap_width_mm(),
        }
    }

    /// Validates archive values at the domain boundary.
    ///
    /// # Errors
    /// Rejects absent required values, negative or non-finite thresholds, and invalid size.
    fn into_domain(self) -> Result<PrintPreparationSettings, ValidationError> {
        PrintPreparationSettings::new(
            self.physical_size_mm
                .map(PhysicalPrintSizeDto::into_domain)
                .transpose()?,
            self.minimum_positive_feature_width_mm,
            self.minimum_negative_gap_width_mm,
        )
    }
}

/// Explicit dimensions of the complete final output placement.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PhysicalPrintSizeDto {
    width_mm: f64,
    height_mm: f64,
}

impl PhysicalPrintSizeDto {
    /// Projects canonical dimensions without rounding or unit conversion.
    fn from_domain(size: PhysicalPrintSizeMm) -> Self {
        let (width_mm, height_mm) = size.millimetres();
        Self {
            width_mm,
            height_mm,
        }
    }

    /// Revalidates persisted physical dimensions before document restoration.
    ///
    /// # Errors
    /// Rejects nonpositive or non-finite dimensions.
    fn into_domain(self) -> Result<PhysicalPrintSizeMm, ValidationError> {
        PhysicalPrintSizeMm::new(self.width_mm, self.height_mm)
    }
}

/// The shared current-v11 configuration stores Start intent and End overrides without project timing.
#[derive(Serialize, Deserialize)]
struct DocumentConfigurationDtoV12 {
    #[serde(default)]
    cmyk_black_generation: toniator_domain::CmykBlackGeneration,
    pattern_definition_bundles: Vec<PatternDefinitionBundleDtoV6>,
    pattern_settings: DocumentPatternSettingsDto,
    response_settings: DocumentResponseSettingsDto,
    channel_response_overrides: Vec<ChannelResponseOverrideDto>,
    appearance_baseline: DocumentAppearanceBaselineDto,
    channel_configuration: ChannelConfigurationDto,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    authored_structures: Vec<AuthoredStructureDtoV6>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    end_overrides: Vec<EndOverrideDto>,
    saved_calibrations: Vec<AttachedCalibrationDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline_saved_calibration: Option<SavedCalibrationDto>,
}

/// Current-only persisted calibration for one modeled channel.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachedCalibrationDto {
    channel_id: u64,
    #[serde(flatten)]
    calibration: SavedCalibrationDto,
}

/// Standalone or channel-attached source-independent measurement payload.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedCalibrationDto {
    profile: String,
    binding_recipe: PresetRecipeDto,
    density_aspect: f64,
    shape_rotation_degrees: f64,
    raw: Vec<CalibrationKnotDto>,
    uniform: Option<UniformCalibrationDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    variation: Option<CalibrationVariationDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispersion: Option<DispersionCalibrationDto>,
}

/// Fixed source-independent measurement provenance for the intrinsic layout transfer.
#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct DispersionCalibrationDto {
    profile: String,
    observations: Vec<CalibrationKnotDto>,
}

/// Typed empirical transfer maxima required only by the stochastic mean profile.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CalibrationVariationDto {
    raw_absolute: f64,
    raw_fraction_of_span: f64,
    normalized_tone_absolute: f64,
    low_tone_relative: f64,
    uniform_tone_absolute: Option<f64>,
    uniform_low_tone_relative: Option<f64>,
}

/// One exact numeric response observation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CalibrationKnotDto { input: f64, coverage: f64 }

/// Optional Uniform footprint and probability-to-coverage observations.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UniformCalibrationDto {
    radius_per_nominal_spacing: f64,
    inverse: Vec<CalibrationKnotDto>,
}

impl AttachedCalibrationDto {
    /// Projects a validated domain artifact without reinterpreting its structural binding.
    fn from_domain(value: &AttachedCalibration) -> Self {
        Self {
            channel_id: value.channel_id.0,
            calibration: SavedCalibrationDto::from_domain(&value.artifact),
        }
    }

    /// Restores one channel association with a validated standalone measurement.
    ///
    /// # Errors
    /// Rejects invalid binding or measured payloads before publication.
    fn into_domain(self) -> Result<AttachedCalibration, ValidationError> {
        Ok(AttachedCalibration {
            channel_id: ChannelId(self.channel_id),
            artifact: self.calibration.into_domain()?,
        })
    }
}

impl SavedCalibrationDto {
    /// Serializes the exact typed binding and immutable numeric observations.
    fn from_domain(value: &SavedCalibration) -> Self {
        let binding = value.binding();
        Self {
            profile: value.profile().to_owned(),
            binding_recipe: PresetRecipeDto::from_domain(binding.recipe()),
            density_aspect: binding.density_aspect(),
            shape_rotation_degrees: binding.shape_rotation_degrees(),
            raw: value.raw().iter().map(CalibrationKnotDto::from_domain).collect(),
            uniform: value.uniform().map(|uniform| UniformCalibrationDto {
                radius_per_nominal_spacing: uniform.radius_per_nominal_spacing(),
                inverse: uniform.inverse().iter().map(CalibrationKnotDto::from_domain).collect(),
            }),
            dispersion: value.dispersion().map(|value| DispersionCalibrationDto {
                profile: "flat-layout-binary-2048-32-low128-v3".into(),
                observations: value
                    .observations()
                    .iter()
                    .map(CalibrationKnotDto::from_domain)
                    .collect(),
            }),
            variation: value.variation().map(|variation| CalibrationVariationDto {
                raw_absolute: variation.raw_absolute(),
                raw_fraction_of_span: variation.raw_fraction_of_span(),
                normalized_tone_absolute: variation.normalized_tone_absolute(),
                low_tone_relative: variation.low_tone_relative(),
                uniform_tone_absolute: variation.uniform_tone_absolute(),
                uniform_low_tone_relative: variation.uniform_low_tone_relative(),
            }),
        }
    }

    /// Revalidates saved numbers and typed recipe before exposing a measurement.
    ///
    /// # Errors
    /// Rejects invalid recipe, binding, or numeric payload without returning a partial entry.
    fn into_domain(self) -> Result<SavedCalibration, ValidationError> {
        let recipe = self.binding_recipe.into_domain().map_err(|_| ValidationError::new("calibration.recipe", "saved calibration recipe is invalid"))?;
        let binding = CalibrationBinding::new(recipe, self.density_aspect, self.shape_rotation_degrees)?;
        if binding.is_obsolete_geometry_profile(&self.profile) {
            return Err(ValidationError::new("calibration.profile", "saved calibration geometry producer is obsolete; Recalibrate"));
        }
        let uniform = self.uniform.map(|uniform| UniformCalibration::new(
            uniform.radius_per_nominal_spacing,
            uniform.inverse.into_iter().map(CalibrationKnotDto::into_domain).collect(),
        )).transpose()?;
        let raw = self.raw.into_iter().map(CalibrationKnotDto::into_domain).collect();
        let artifact = match self.variation {
            Some(variation) if self.profile == binding.profile_for_reference(CALIBRATION_PROFILE_MEAN) => {
                let variation = CalibrationVariation::new(
                    variation.raw_absolute, variation.raw_fraction_of_span,
                    variation.normalized_tone_absolute, variation.low_tone_relative,
                    variation.uniform_tone_absolute, variation.uniform_low_tone_relative,
                )?;
                SavedCalibration::with_mean_profile(binding, raw, uniform, variation)
            }
            Some(_) => Err(ValidationError::new("calibration.variation",
                "deterministic profile cannot carry stochastic variation")),
            None => SavedCalibration::with_profile(self.profile, binding, raw, uniform),
        }?;
        let artifact = if let Some(dispersion) = self.dispersion {
            if dispersion.profile != "flat-layout-binary-2048-32-low128-v3" {
                return Err(ValidationError::new(
                    "calibration.dispersion.profile",
                    "unsupported dispersion measurement profile; Recalibrate",
                ));
            }
            artifact.with_dispersion(toniator_domain::DispersionCalibration::new(
                dispersion
                    .observations
                    .into_iter()
                    .map(CalibrationKnotDto::into_domain)
                    .collect(),
            )?)?
        } else {
            artifact
        };
        artifact.require_complete()?;
        Ok(artifact)
    }
}

impl CalibrationKnotDto {
    /// Copies one validated numeric observation into its current archive field pair.
    fn from_domain(value: &CalibrationKnot) -> Self { Self { input: value.input, coverage: value.coverage } }
    /// Restores one numeric pair for aggregate monotonic validation.
    fn into_domain(self) -> CalibrationKnot { CalibrationKnot { input: self.input, coverage: self.coverage } }
}

/// Current reusable ALL response intent, including dormant output kinds.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentResponseSettingsDto {
    marks_minimum_fill: f64,
    marks_maximum_fill: f64,
    mark_density_mode: MarkDensityModeDto,
    mark_size_scale: f64,
    connected_minimum_thickness: f64,
    connected_maximum_thickness: f64,
    regions_minimum_fill: f64,
    regions_maximum_fill: f64,
    region_sampling: RegionSamplingStrategyDtoV6,
}

/// One named channel's absolute response intent, independent of Pattern preset data.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelResponseOverrideDto {
    channel_id: u64,
    output_layer_id: u64,
    response: ChannelOutputResponseDto,
}

/// Typed response values; structural alignment and resize stay in the Pattern bundle.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ChannelOutputResponseDto {
    Marks {
        minimum_fill: Option<f64>,
        maximum_fill: Option<f64>,
        density_mode: Option<MarkDensityModeDto>,
        size_scale: Option<f64>,
    },
    Connected {
        minimum_thickness: Option<f64>,
        maximum_thickness: Option<f64>,
    },
    Regions {
        minimum_fill: Option<f64>,
        maximum_fill: Option<f64>,
        sampling: Option<RegionSamplingStrategyDtoV6>,
    },
}

/// Current document-owned mark-density vocabulary; old schemas are rejected by version gate.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MarkDensityModeDto {
    Contextual,
    Uniform,
    Variable,
}

impl MarkDensityModeDto {
    /// Converts one domain density choice without consulting a Pattern recipe.
    fn from_domain(value: MarkDensityMode) -> Self {
        match value {
            MarkDensityMode::Contextual => Self::Contextual,
            MarkDensityMode::Uniform => Self::Uniform,
            MarkDensityMode::Variable => Self::Variable,
        }
    }

    /// Restores a current-schema density choice for domain validation.
    fn into_domain(self) -> MarkDensityMode {
        match self {
            Self::Contextual => MarkDensityMode::Contextual,
            Self::Uniform => MarkDensityMode::Uniform,
            Self::Variable => MarkDensityMode::Variable,
        }
    }
}

impl DocumentResponseSettingsDto {
    /// Projects all typed ALL intent without consulting the active Pattern kind.
    fn from_domain(value: &DocumentResponseSettings) -> Self {
        Self {
            marks_minimum_fill: value.marks.minimum_fill,
            marks_maximum_fill: value.marks.maximum_fill,
            mark_density_mode: MarkDensityModeDto::from_domain(value.mark_density_mode),
            mark_size_scale: value.mark_size_scale,
            connected_minimum_thickness: value.connected_minimum_thickness,
            connected_maximum_thickness: value.connected_maximum_thickness,
            regions_minimum_fill: value.regions_minimum_fill,
            regions_maximum_fill: value.regions_maximum_fill,
            region_sampling: RegionSamplingStrategyDtoV6::from_domain(value.region_sampling),
        }
    }

    /// Rebuilds stored ALL intent for domain-owned range validation.
    fn into_domain(self) -> DocumentResponseSettings {
        DocumentResponseSettings {
            marks: MarkGeometryResponse {
                minimum_fill: self.marks_minimum_fill,
                maximum_fill: self.marks_maximum_fill,
            },
            mark_density_mode: self.mark_density_mode.into_domain(),
            mark_size_scale: self.mark_size_scale,
            connected_minimum_thickness: self.connected_minimum_thickness,
            connected_maximum_thickness: self.connected_maximum_thickness,
            regions_minimum_fill: self.regions_minimum_fill,
            regions_maximum_fill: self.regions_maximum_fill,
            region_sampling: self.region_sampling.into_domain(),
        }
    }
}

impl ChannelResponseOverrideDto {
    /// Projects one named response without storing a Pattern recipe response.
    fn from_domain(value: &ChannelResponseOverride) -> Self {
        Self {
            channel_id: value.channel_id.0,
            output_layer_id: value.output_layer_id.0,
            response: ChannelOutputResponseDto::from_domain(&value.response),
        }
    }

    /// Rebuilds a named response for document-wide ID and kind validation.
    fn into_domain(self) -> ChannelResponseOverride {
        ChannelResponseOverride {
            channel_id: ChannelId(self.channel_id),
            output_layer_id: PatternOutputLayerId(self.output_layer_id),
            response: self.response.into_domain(),
        }
    }
}

impl ChannelOutputResponseDto {
    /// Projects only the response fields of a named channel.
    fn from_domain(value: &ChannelOutputResponse) -> Self {
        match value {
            ChannelOutputResponse::Marks {
                minimum_fill,
                maximum_fill,
                density_mode,
                size_scale,
            } => Self::Marks {
                minimum_fill: *minimum_fill,
                maximum_fill: *maximum_fill,
                density_mode: density_mode.map(MarkDensityModeDto::from_domain),
                size_scale: *size_scale,
            },
            ChannelOutputResponse::Connected {
                minimum_thickness,
                maximum_thickness,
            } => Self::Connected {
                minimum_thickness: *minimum_thickness,
                maximum_thickness: *maximum_thickness,
            },
            ChannelOutputResponse::Regions {
                minimum_fill,
                maximum_fill,
                sampling,
            } => Self::Regions {
                minimum_fill: *minimum_fill,
                maximum_fill: *maximum_fill,
                sampling: sampling.map(RegionSamplingStrategyDtoV6::from_domain),
            },
        }
    }

    /// Rebuilds the typed named intent without deriving a structural response.
    fn into_domain(self) -> ChannelOutputResponse {
        match self {
            Self::Marks {
                minimum_fill,
                maximum_fill,
                density_mode,
                size_scale,
            } => ChannelOutputResponse::Marks {
                minimum_fill,
                maximum_fill,
                density_mode: density_mode.map(MarkDensityModeDto::into_domain),
                size_scale,
            },
            Self::Connected {
                minimum_thickness,
                maximum_thickness,
            } => ChannelOutputResponse::Connected {
                minimum_thickness,
                maximum_thickness,
            },
            Self::Regions {
                minimum_fill,
                maximum_fill,
                sampling,
            } => ChannelOutputResponse::Regions {
                minimum_fill,
                maximum_fill,
                sampling: sampling.map(RegionSamplingStrategyDtoV6::into_domain),
            },
        }
    }
}

/// Current-v7 persistence representation of one document-owned authored structure.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthoredStructureDtoV6 {
    id: u64,
    kind: AuthoredStructureKindDtoV6,
    segments: Vec<AuthoredCurveSegmentDtoV6>,
}

/// Current-v7 persistence representation of declared authored-structure topology.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum AuthoredStructureKindDtoV6 {
    OpenPath,
    ClosedShape,
}

/// Current-v7 persistence representation of one explicit authored construction segment.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum AuthoredCurveSegmentDtoV6 {
    Line {
        start: AuthoredPointDtoV6,
        end: AuthoredPointDtoV6,
    },
    CubicBezier {
        start: AuthoredPointDtoV6,
        control_1: AuthoredPointDtoV6,
        control_2: AuthoredPointDtoV6,
        end: AuthoredPointDtoV6,
    },
}

/// Current-v7 persistence representation of one authored finite coordinate pair.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthoredPointDtoV6 {
    x: f64,
    y: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanvasDto {
    width: f64,
    height: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternDefinitionDtoV6 {
    id: u64,
    name: String,
    family: PatternFamilyDtoV6,
    mechanisms: Vec<PatternMechanismDtoV6>,
    output_layers: Vec<PatternOutputLayerDtoV6>,
    modulation: PatternModulationDtoV6,
    coverage: CoverageDtoV6,
}

/// Current-v7 atomic structural definition and ordered response authority.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternDefinitionBundleDtoV6 {
    definition: PatternDefinitionDtoV6,
    output_settings: Vec<PatternOutputSettingsDtoV6>,
}

/// Current-v7 persisted base response keyed to one structural output layer.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternOutputSettingsDtoV6 {
    output_layer_id: u64,
    response: PatternGeometryResponseDto,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PatternFamilyDtoV6 {
    GuideIntersections {
        guide_mechanism_id: u64,
        site_mechanism_id: u64,
    },
    RandomSites {
        base_site_process_id: u64,
        density_modulation_id: u64,
        exclusion_id: u64,
        site_product_id: u64,
    },
    ParametricCurve {
        curve_mechanism_id: u64,
        site_mechanism_id: Option<u64>,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PatternMechanismDtoV6 {
    StraightGuides {
        id: u64,
    },
    GuideIntersections {
        id: u64,
        guide_mechanism_id: u64,
    },
    StraightGuideDimensions {
        id: u64,
        dimensions: Vec<StraightGuideDimensionDtoV6>,
    },
    GuideDimensions {
        id: u64,
        dimensions: Vec<GuideDimensionDtoV6>,
    },
    SelectedGuideIntersections {
        id: u64,
        guide_mechanism_id: u64,
        dimensions: Vec<u64>,
        merge_epsilon: f64,
    },
    AlongGuideSites {
        id: u64,
        guide_mechanism_id: u64,
        dimensions: Vec<u64>,
        interval_multiplier: f64,
        phase: f64,
    },
    ParametricCurveSource {
        id: u64,
        curve: ParametricCurveDtoV6,
        spiral_coverage: SpiralCoveragePolicyDtoV3,
        repetition: GuideRepetitionDtoV6,
    },
    AlongParametricCurveSites {
        id: u64,
        curve_mechanism_id: u64,
        interval: f64,
        phase: f64,
    },
    RandomSiteProcess {
        id: u64,
        character: RandomSiteCharacterDtoV6,
        nominal_spacing: Option<f64>,
        seed: u32,
    },
    SiteDensityModulation {
        id: u64,
        base_site_process_id: u64,
        modulation: SiteDensityModulationDtoV6,
    },
    SiteExclusion {
        id: u64,
        density_modulation_id: u64,
        policy: SiteExclusionPolicyDtoV6,
    },
    RandomSiteProduct {
        id: u64,
        exclusion_id: u64,
        maximum_attempts: u32,
        maximum_neighbor_checks: u32,
        refinement: RandomSiteRefinementDtoV6,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RandomSiteRefinementDtoV6 {
    enabled: bool,
    density_weighted: bool,
    iterations: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum RandomSiteCharacterDtoV6 {
    Dispersion {
        layout: toniator_domain::DispersionLayout,
    },
    RawUniform,
    Even {
        minimum_center_distance: f64,
    },
    Clustered {
        cluster_density: f64,
        cluster_spread: f64,
        cluster_strength: f64,
    },
    Stratified {
        jitter: f64,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SiteDensityModulationDtoV6 {
    Uniform,
    ArtworkWeighted,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum ArtworkWeightResponseDtoV6 {
    Linear,
    Smoothstep,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SiteExclusionPolicyDtoV6 {
    None,
    MinimumCenterDistance { minimum: f64 },
    VisibleMarkMargin { margin: f64 },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StraightGuideDimensionDtoV6 {
    id: u64,
    baseline_angle_degrees: f64,
    phase: f64,
    spacing_multiplier: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuideDimensionDtoV6 {
    id: u64,
    baseline_angle_degrees: f64,
    phase: f64,
    prototype: GuidePrototypeDtoV6,
    repetition: GuideRepetitionDtoV6,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GuidePrototypeDtoV6 {
    AuthoredOpenPath {
        structure_id: u64,
    },
    CircularArc {
        center: AuthoredPointDtoV6,
        radius: f64,
        start_angle_degrees: f64,
        sweep_angle_degrees: f64,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GuideRepetitionDtoV6 {
    Single,
    TransformStack {
        direction_degrees: f64,
        spacing_multiplier: f64,
    },
    NormalOffset {
        spacing: f64,
        sides: OffsetSidesDtoV6,
        cleanup: OffsetCleanupDtoV6,
    },
}

/// Current-v7 analytic intent for the bounded parametric source vocabulary.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum ParametricCurveDtoV6 {
    Spiral {
        shape: SpiralShapeDtoV6,
        turns: f64,
        radial_spacing: f64,
        phase_degrees: f64,
        winding: CurveWindingDtoV6,
    },
}

/// Current-v7 round/square discriminant for one spiral source.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SpiralShapeDtoV6 {
    Round,
    Square,
}

/// Current-v7 winding discriminant for one spiral source.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum CurveWindingDtoV6 {
    Clockwise,
    CounterClockwise,
}

/// Retains the current-v7 field shape after normal-offset construction became bilateral.
///
/// Writers emit `Both`; readers accept the two superseded spellings but project every value into
/// the same canonical bilateral domain construction. This keeps document-v7 unchanged without
/// preserving a misleading editable side authority.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum OffsetSidesDtoV6 {
    Left,
    Right,
    Both,
}

/// Persisted current-v7 cleanup discriminant for normal-offset guide repetition.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum OffsetCleanupDtoV6 {
    DissolveCrossings,
}

impl GuideDimensionDtoV6 {
    /// Projects one generic guide dimension into persisted intent without resolving resources.
    fn from_domain(value: &GuideDimension) -> Self {
        Self {
            id: value.id.0,
            baseline_angle_degrees: value.baseline_angle_degrees,
            phase: value.phase,
            prototype: GuidePrototypeDtoV6::from_domain(&value.prototype),
            repetition: GuideRepetitionDtoV6::from_domain(&value.repetition),
        }
    }

    /// Rebuilds one generic guide dimension for later complete-document validation.
    fn into_domain(self) -> GuideDimension {
        GuideDimension {
            id: GuideDimensionId(self.id),
            baseline_angle_degrees: self.baseline_angle_degrees,
            phase: self.phase,
            prototype: self.prototype.into_domain(),
            repetition: self.repetition.into_domain(),
        }
    }
}

impl GenericGuideDimensionDraftDtoV4 {
    /// Converts one ID-free generic guide without allocating document resource IDs.
    fn from_domain(value: &GenericGuideDimensionDraft) -> Self {
        Self {
            baseline_angle_degrees: value.baseline_angle_degrees,
            phase: value.phase,
            prototype: GenericGuidePrototypeDraftDtoV4::from_domain(&value.prototype),
            repetition: GuideRepetitionDtoV6::from_domain(&value.repetition),
        }
    }

    /// Restores one ID-free generic guide without allocating document-owned resources.
    fn into_domain(self) -> Result<GenericGuideDimensionDraft, PresetIoError> {
        Ok(GenericGuideDimensionDraft {
            baseline_angle_degrees: self.baseline_angle_degrees,
            phase: self.phase,
            prototype: self.prototype.into_domain()?,
            repetition: self.repetition.into_domain(),
        })
    }
}

impl GenericGuidePrototypeDraftDtoV4 {
    /// Converts one recipe-local generic guide prototype without retaining stable document IDs.
    fn from_domain(value: &GenericGuidePrototypeDraft) -> Self {
        match value {
            GenericGuidePrototypeDraft::AuthoredOpenPathReference { resource_index } => {
                Self::AuthoredOpenPathReference {
                    resource_index: *resource_index,
                }
            }
            GenericGuidePrototypeDraft::CircularArc {
                center,
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            } => Self::CircularArc {
                center: AuthoredPointDtoV6::from_domain(*center),
                radius: *radius,
                start_angle_degrees: *start_angle_degrees,
                sweep_angle_degrees: *sweep_angle_degrees,
            },
        }
    }

    /// Restores one recipe-local generic guide prototype without document-owned references.
    fn into_domain(self) -> Result<GenericGuidePrototypeDraft, PresetIoError> {
        match self {
            Self::AuthoredOpenPathReference { resource_index } => {
                Ok(GenericGuidePrototypeDraft::AuthoredOpenPathReference { resource_index })
            }
            Self::CircularArc {
                center,
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            } => Ok(GenericGuidePrototypeDraft::CircularArc {
                center: center.into_domain(),
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            }),
        }
    }
}

impl GuidePrototypeDtoV6 {
    /// Projects a persisted generic-guide prototype into deterministic current-v7 fields.
    fn from_domain(value: &GuidePrototype) -> Self {
        match value {
            GuidePrototype::AuthoredOpenPath { structure_id } => Self::AuthoredOpenPath {
                structure_id: structure_id.0,
            },
            GuidePrototype::CircularArc {
                center,
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            } => Self::CircularArc {
                center: AuthoredPointDtoV6::from_domain(*center),
                radius: *radius,
                start_angle_degrees: *start_angle_degrees,
                sweep_angle_degrees: *sweep_angle_degrees,
            },
        }
    }

    /// Rebuilds generic-guide prototype intent for authoritative domain validation.
    fn into_domain(self) -> GuidePrototype {
        match self {
            Self::AuthoredOpenPath { structure_id } => GuidePrototype::AuthoredOpenPath {
                structure_id: AuthoredStructureId(structure_id),
            },
            Self::CircularArc {
                center,
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            } => GuidePrototype::CircularArc {
                center: center.into_domain(),
                radius,
                start_angle_degrees,
                sweep_angle_degrees,
            },
        }
    }
}

impl GuideRepetitionDtoV6 {
    /// Projects a bounded generic-guide repetition variant into current-v7 intent fields.
    fn from_domain(value: &GuideRepetition) -> Self {
        match value {
            GuideRepetition::Single => Self::Single,
            GuideRepetition::TransformStack {
                direction_degrees,
                spacing_multiplier,
            } => Self::TransformStack {
                direction_degrees: *direction_degrees,
                spacing_multiplier: *spacing_multiplier,
            },
            GuideRepetition::NormalOffset { spacing, cleanup } => Self::NormalOffset {
                spacing: *spacing,
                sides: OffsetSidesDtoV6::Both,
                cleanup: match cleanup {
                    toniator_domain::OffsetCleanup::DissolveCrossings => {
                        OffsetCleanupDtoV6::DissolveCrossings
                    }
                },
            },
        }
    }

    /// Rebuilds one repetition variant for authoritative domain validation.
    fn into_domain(self) -> GuideRepetition {
        match self {
            Self::Single => GuideRepetition::Single,
            Self::TransformStack {
                direction_degrees,
                spacing_multiplier,
            } => GuideRepetition::TransformStack {
                direction_degrees,
                spacing_multiplier,
            },
            Self::NormalOffset {
                spacing,
                sides: _,
                cleanup,
            } => GuideRepetition::NormalOffset {
                spacing,
                cleanup: match cleanup {
                    OffsetCleanupDtoV6::DissolveCrossings => {
                        toniator_domain::OffsetCleanup::DissolveCrossings
                    }
                },
            },
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternOutputLayerDtoV6 {
    id: u64,
    source_filter: SiteUseFilterDtoV6,
    realization: PatternOutputRealizationDtoV6,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum SiteUseFilterDtoV6 {
    All,
    SitesUsedBy { output_layer_id: u64 },
    SitesUnusedBy { output_layer_id: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PatternOutputRealizationDtoV6 {
    CircularMarks {
        site_mechanism_id: u64,
    },
    MarkPrototype {
        site_mechanism_id: u64,
        prototype: MarkPrototypeDtoV6,
        orientation: MarkOrientationDtoV6,
    },
    GuidePaths {
        tone_sample_spacing: ToneSampleSpacing,
        guide_mechanism_id: u64,
        style: PathStrokeStyle,
    },
    ParametricPaths {
        tone_sample_spacing: ToneSampleSpacing,
        curve_mechanism_id: u64,
        style: PathStrokeStyle,
    },
    CurveMotifPaths {
        tone_sample_spacing: ToneSampleSpacing,
        site_mechanism_id: u64,
        structure_id: u64,
        style: PathStrokeStyle,
        mirror_alternate_rows: bool,
        alternate_row_phase: Option<f64>,
    },
    ConnectionPaths {
        selection: ConnectionSelectionIntent,
        site_mechanism_id: u64,
        program: ConnectionProgramDtoV6,
        style: PathStrokeStyle,
    },
    MazeWalls {
        site_mechanism_id: u64,
        program: MazeProgramDtoV6,
        style: PathStrokeStyle,
    },
    Regions {
        source: RegionSourceIntentDtoV6,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum RegionSourceIntentDtoV6 {
    VoronoiSites {
        site_mechanism_id: u64,
    },
    GuideFaces {
        guide_mechanism_id: u64,
        dimensions: Vec<u64>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum ConnectionProgramDtoV6 {
    NearestLinks {
        adjacency: ConnectionAdjacencyIntentDtoV6,
    },
    RandomLinks {
        adjacency: ConnectionAdjacencyIntentDtoV6,
        minimum_degree: u32,
        seed: u32,
    },
    GridSpanningTree {
        adjacency: ConnectionAdjacencyIntentDtoV6,
        algorithm: GridSpanningTreeAlgorithmDtoV6,
        seed: u32,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectionAdjacencyIntentDtoV6 {
    maximum_degree: u32,
    maximum_distance: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GridMazeAlgorithmDtoV6 {
    RecursiveBacktracker,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MazeProgramDtoV6 {
    algorithm: GridMazeAlgorithmDtoV6,
    seed: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum GridSpanningTreeAlgorithmDtoV6 {
    RandomizedPrim,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum MarkPrototypeDtoV6 {
    Circle,
    AdaptiveSquare,
    AdaptiveSquareBlueNoise,
    AuthoredClosedShape { structure_id: u64 },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum MarkOrientationDtoV6 {
    Fixed,
    GuideTangent { dimension_id: u64 },
    GuideNormal { dimension_id: u64 },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternModulationDtoV6 {}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageDtoV6 {
    guard_steps: u32,
    additional_margin: f64,
}

impl PresetEnvelopeDto {
    /// Converts a pure-schema preset record into the current standalone v3 DTO.
    fn from_domain(value: &PresetRecord) -> Self {
        Self {
            preset_format_version: PRESET_FORMAT_VERSION,
            metadata: PresetMetadataDto {
                id: value.metadata.id.clone(),
                name: value.metadata.name.clone(),
                category: value.metadata.category.clone(),
                description: value.metadata.description.clone(),
                thumbnail: value.metadata.thumbnail.clone(),
            },
            recipe: PresetRecipeDto::from_domain(&value.recipe),
            saved_calibration: value.saved_calibration.as_ref().map(SavedCalibrationDto::from_domain),
        }
    }

    /// Converts a validated-format DTO into ordinary domain schema data.
    ///
    /// # Errors
    ///
    /// Returns stable metadata or embedded-recipe validation context without
    /// allocating any document-owned identities.
    fn into_domain(self) -> Result<PresetRecord, PresetIoError> {
        let metadata = PresetMetadata {
            id: self.metadata.id,
            name: self.metadata.name,
            category: self.metadata.category,
            description: self.metadata.description,
            thumbnail: self.metadata.thumbnail,
        };
        for value in [
            &metadata.id,
            &metadata.name,
            &metadata.category,
            &metadata.description,
        ] {
            if value.trim().is_empty() || value.chars().any(char::is_control) {
                return Err(PresetIoError {
                    context: "preset metadata must be nonempty printable text".into(),
                });
            }
        }
        if metadata
            .thumbnail
            .as_deref()
            .is_some_and(|value| value.trim().is_empty() || value.chars().any(char::is_control))
        {
            return Err(PresetIoError {
                context: "preset thumbnail must be printable text when present".into(),
            });
        }
        Ok(PresetRecord {
            saved_calibration: self.saved_calibration.map(SavedCalibrationDto::into_domain).transpose().map_err(|error| PresetIoError { context: error.to_string() })?,
            metadata,
            recipe: self.recipe.into_domain()?,
        })
    }
}

impl PresetRecipeDto {
    /// Converts the complete v3 ID-free recipe, including ordered output responses.
    fn from_domain(value: &PatternDefinitionRecipe) -> Self {
        Self {
            structure: PresetStructureRecipeDto::from_domain(&value.structure),
            output_settings: value
                .output_settings
                .iter()
                .map(|setting| PatternOutputSettingsRecipeDtoV3 {
                    source_filter: match setting.source_filter {
                        SiteUseFilterRecipe::All => SiteUseFilterRecipeDtoV3::All,
                        SiteUseFilterRecipe::SitesUsedBy { output_index } => {
                            SiteUseFilterRecipeDtoV3::SitesUsedBy { output_index }
                        }
                        SiteUseFilterRecipe::SitesUnusedBy { output_index } => {
                            SiteUseFilterRecipeDtoV3::SitesUnusedBy { output_index }
                        }
                    },
                    response: PatternGeometryResponseDto::from_domain(&setting.response),
                })
                .collect(),
        }
    }

    /// Rebuilds the complete v3 recipe without allocating document IDs.
    fn into_domain(self) -> Result<PatternDefinitionRecipe, PresetIoError> {
        Ok(PatternDefinitionRecipe {
            structure: self.structure.into_domain()?,
            output_settings: self
                .output_settings
                .into_iter()
                .map(|setting| PatternOutputSettingsRecipe {
                    source_filter: match setting.source_filter {
                        SiteUseFilterRecipeDtoV3::All => SiteUseFilterRecipe::All,
                        SiteUseFilterRecipeDtoV3::SitesUsedBy { output_index } => {
                            SiteUseFilterRecipe::SitesUsedBy { output_index }
                        }
                        SiteUseFilterRecipeDtoV3::SitesUnusedBy { output_index } => {
                            SiteUseFilterRecipe::SitesUnusedBy { output_index }
                        }
                    },
                    response: setting.response.into_domain(),
                })
                .collect(),
        })
    }
}

impl PresetStructureRecipeDto {
    /// Converts an ID-free recipe into its stable standalone representation.
    fn from_domain(value: &PatternStructureRecipe) -> Self {
        let coverage = |coverage: &CoveragePolicy| CoverageDtoV6 {
            guard_steps: coverage.guard_steps,
            additional_margin: coverage.additional_margin,
        };
        match value {
            PatternStructureRecipe::StraightGrid(draft) => Self::StraightGrid {
                name: draft.name.clone(),
                coverage: coverage(&draft.coverage),
            },
            PatternStructureRecipe::GeneralizedStraightGuides {
                name,
                coverage: definition_coverage,
                dimensions,
                product,
                orientation,
            } => Self::GeneralizedStraightGuides {
                name: name.clone(),
                coverage: coverage(definition_coverage),
                dimensions: dimensions
                    .iter()
                    .map(|dimension| GuideDimensionDraftDto {
                        baseline_angle_degrees: dimension.baseline_angle_degrees,
                        phase: dimension.phase,
                        spacing_multiplier: dimension.spacing_multiplier,
                    })
                    .collect(),
                product: GeneralizedSiteProductDraftDto::from_domain(product),
                orientation: MarkOrientationDraftDto::from_domain(orientation),
            },
            PatternStructureRecipe::GenericGuides {
                name,
                coverage: definition_coverage,
                dimensions,
                product,
                orientation,
            } => Self::GenericGuides {
                name: name.clone(),
                coverage: coverage(definition_coverage),
                dimensions: dimensions
                    .iter()
                    .map(GenericGuideDimensionDraftDtoV4::from_domain)
                    .collect(),
                product: GeneralizedSiteProductDraftDto::from_domain(product),
                orientation: MarkOrientationDraftDto::from_domain(orientation),
            },
            PatternStructureRecipe::RandomSites {
                name,
                coverage: definition_coverage,
                character,
                nominal_spacing,
                seed,
                density_modulation,
                exclusion,
                maximum_attempts,
                maximum_neighbor_checks,
                refinement,
            } => Self::RandomSites {
                name: name.clone(),
                coverage: coverage(definition_coverage),
                character: RandomSiteCharacterDtoV6::from_domain(character),
                nominal_spacing: *nominal_spacing,
                seed: *seed,
                density_modulation: SiteDensityModulationDtoV6::from_domain(density_modulation),
                exclusion: SiteExclusionPolicyDtoV6::from_domain(exclusion),
                maximum_attempts: *maximum_attempts,
                maximum_neighbor_checks: *maximum_neighbor_checks,
                refinement: RandomSiteRefinementDtoV6::from_domain(refinement),
            },
            PatternStructureRecipe::ParametricCurve {
                name,
                coverage: definition_coverage,
                curve,
                spiral_coverage,
                repetition,
                sites,
            } => Self::ParametricCurve {
                name: name.clone(),
                coverage: coverage(definition_coverage),
                curve: ParametricCurveDtoV6::from_domain(curve),
                spiral_coverage: match spiral_coverage {
                    SpiralCoveragePolicy::Fixed => SpiralCoveragePolicyDtoV3::Fixed,
                    SpiralCoveragePolicy::CoverCanvas => SpiralCoveragePolicyDtoV3::CoverCanvas,
                },
                repetition: GuideRepetitionDtoV6::from_domain(repetition),
                sites: sites.as_ref().map(|sites| ParametricCurveSiteRecipeDtoV3 {
                    interval: sites.interval,
                    phase: sites.phase,
                }),
            },
            PatternStructureRecipe::ConnectionPaths {
                selection,
                definition,
                program,
                style,
            } => Self::ConnectionPaths {
                selection: *selection,
                definition: Box::new(Self::from_domain(definition)),
                program: ConnectionProgramDtoV6::from_domain(program),
                style: *style,
            },
            PatternStructureRecipe::MazeWalls {
                definition,
                program,
                style,
            } => Self::MazeWalls {
                definition: Box::new(Self::from_domain(definition)),
                program: MazeProgramDtoV6::from_domain(program),
                style: *style,
            },
            PatternStructureRecipe::AuthoredClosedShapeMarks {
                definition,
                resource_index,
            } => Self::AuthoredClosedShapeMarks {
                definition: Box::new(Self::from_domain(definition)),
                resource_index: *resource_index,
            },
            PatternStructureRecipe::CurveMotifPaths {
                tone_sample_spacing,
                definition,
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => Self::CurveMotifPaths {
                tone_sample_spacing: *tone_sample_spacing,
                definition: Box::new(Self::from_domain(definition)),
                resource_index: *resource_index,
                style: *style,
                mirror_alternate_rows: *mirror_alternate_rows,
                alternate_row_phase: *alternate_row_phase,
            },
            PatternStructureRecipe::VoronoiRegions { definition } => Self::VoronoiRegions {
                definition: Box::new(Self::from_domain(definition)),
            },
            PatternStructureRecipe::GuideFaceRegions {
                definition,
                dimension_indices,
            } => Self::GuideFaceRegions {
                definition: Box::new(Self::from_domain(definition)),
                dimension_indices: dimension_indices.clone(),
            },
            PatternStructureRecipe::OrderedOutputs {
                definition,
                outputs,
            } => Self::OrderedOutputs {
                definition: Box::new(Self::from_domain(definition)),
                outputs: outputs
                    .iter()
                    .map(PatternOutputRealizationRecipeDtoV3::from_domain)
                    .collect(),
            },
            PatternStructureRecipe::AuthoredResources {
                resources,
                definition,
            } => Self::AuthoredResources {
                resources: resources
                    .iter()
                    .map(AuthoredStructureDraftDtoV4::from_domain)
                    .collect(),
                definition: Box::new(Self::from_domain(definition)),
            },
        }
    }

    /// Rebuilds an ID-free recipe without allocating document-owned IDs.
    ///
    /// # Errors
    ///
    /// Returns stable preset validation context when an embedded authored shape is invalid.
    fn into_domain(self) -> Result<PatternStructureRecipe, PresetIoError> {
        let coverage_from = |value: CoverageDtoV6| CoveragePolicy {
            guard_steps: value.guard_steps,
            additional_margin: value.additional_margin,
        };
        match self {
            Self::StraightGrid { name, coverage } => Ok(PatternStructureRecipe::StraightGrid(
                PatternDefinitionDraft {
                    name,
                    coverage: coverage_from(coverage),
                },
            )),
            Self::GeneralizedStraightGuides {
                name,
                coverage: stored_coverage,
                dimensions,
                product,
                orientation,
            } => Ok(PatternStructureRecipe::GeneralizedStraightGuides {
                name,
                coverage: coverage_from(stored_coverage),
                dimensions: dimensions
                    .into_iter()
                    .map(|dimension| GuideDimensionDraft {
                        baseline_angle_degrees: dimension.baseline_angle_degrees,
                        phase: dimension.phase,
                        spacing_multiplier: dimension.spacing_multiplier,
                    })
                    .collect(),
                product: product.into_domain(),
                orientation: orientation.into_domain(),
            }),
            Self::GenericGuides {
                name,
                coverage: stored_coverage,
                dimensions,
                product,
                orientation,
            } => Ok(PatternStructureRecipe::GenericGuides {
                name,
                coverage: coverage_from(stored_coverage),
                dimensions: dimensions
                    .into_iter()
                    .map(GenericGuideDimensionDraftDtoV4::into_domain)
                    .collect::<Result<Vec<_>, _>>()?,
                product: product.into_domain(),
                orientation: orientation.into_domain(),
            }),
            Self::RandomSites {
                name,
                coverage: stored_coverage,
                character,
                nominal_spacing,
                seed,
                density_modulation,
                exclusion,
                maximum_attempts,
                maximum_neighbor_checks,
                refinement,
            } => Ok(PatternStructureRecipe::RandomSites {
                name,
                coverage: coverage_from(stored_coverage),
                character: character.into_domain(),
                nominal_spacing,
                seed,
                density_modulation: density_modulation.into_domain(),
                exclusion: exclusion.into_domain(),
                maximum_attempts,
                maximum_neighbor_checks,
                refinement: refinement.into_domain(),
            }),
            Self::ParametricCurve {
                name,
                coverage: stored_coverage,
                curve,
                spiral_coverage,
                repetition,
                sites,
            } => Ok(PatternStructureRecipe::ParametricCurve {
                name,
                coverage: coverage_from(stored_coverage),
                curve: curve.into_domain(),
                spiral_coverage: match spiral_coverage {
                    SpiralCoveragePolicyDtoV3::Fixed => SpiralCoveragePolicy::Fixed,
                    SpiralCoveragePolicyDtoV3::CoverCanvas => SpiralCoveragePolicy::CoverCanvas,
                },
                repetition: repetition.into_domain(),
                sites: sites.map(|sites| ParametricCurveSiteDraft {
                    interval: sites.interval,
                    phase: sites.phase,
                }),
            }),
            Self::ConnectionPaths {
                selection,
                definition,
                program,
                style,
            } => Ok(PatternStructureRecipe::ConnectionPaths {
                selection,
                definition: Box::new(definition.into_domain()?),
                program: program.into_domain(),
                style,
            }),
            Self::MazeWalls {
                definition,
                program,
                style,
            } => Ok(PatternStructureRecipe::MazeWalls {
                definition: Box::new(definition.into_domain()?),
                program: program.into_domain(),
                style,
            }),
            Self::AuthoredClosedShapeMarks {
                definition,
                resource_index,
            } => Ok(PatternStructureRecipe::AuthoredClosedShapeMarks {
                definition: Box::new(definition.into_domain()?),
                resource_index,
            }),
            Self::CurveMotifPaths {
                tone_sample_spacing,
                definition,
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => Ok(PatternStructureRecipe::CurveMotifPaths {
                tone_sample_spacing,
                definition: Box::new(definition.into_domain()?),
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            }),
            Self::VoronoiRegions { definition } => Ok(PatternStructureRecipe::VoronoiRegions {
                definition: Box::new(definition.into_domain()?),
            }),
            Self::GuideFaceRegions {
                definition,
                dimension_indices,
            } => Ok(PatternStructureRecipe::GuideFaceRegions {
                definition: Box::new(definition.into_domain()?),
                dimension_indices,
            }),
            Self::OrderedOutputs {
                definition,
                outputs,
            } => Ok(PatternStructureRecipe::OrderedOutputs {
                definition: Box::new(definition.into_domain()?),
                outputs: outputs
                    .into_iter()
                    .map(PatternOutputRealizationRecipeDtoV3::into_domain)
                    .collect::<Result<_, _>>()?,
            }),
            Self::AuthoredResources {
                resources,
                definition,
            } => Ok(PatternStructureRecipe::AuthoredResources {
                resources: resources
                    .into_iter()
                    .map(AuthoredStructureDraftDtoV4::into_domain)
                    .collect::<Result<_, _>>()?,
                definition: Box::new(definition.into_domain()?),
            }),
        }
    }
}

impl PatternOutputRealizationRecipeDtoV3 {
    /// Converts one ordered ID-free output recipe without allocating document references.
    fn from_domain(value: &PatternOutputRealizationRecipe) -> Self {
        match value {
            PatternOutputRealizationRecipe::Marks => Self::Marks,
            PatternOutputRealizationRecipe::AdaptiveSquareMarks => Self::AdaptiveSquareMarks,
            PatternOutputRealizationRecipe::AdaptiveSquareBlueNoiseMarks => Self::AdaptiveSquareBlueNoiseMarks,
            PatternOutputRealizationRecipe::AuthoredClosedShapeMarks {
                resource_index,
                orientation,
            } => Self::AuthoredClosedShapeMarks {
                resource_index: *resource_index,
                orientation: MarkOrientationDraftDto::from_domain(orientation),
            },
            PatternOutputRealizationRecipe::StructuralPaths {
                tone_sample_spacing,
                style,
            } => Self::StructuralPaths {
                tone_sample_spacing: *tone_sample_spacing,
                style: *style,
            },
            PatternOutputRealizationRecipe::CurveMotifPaths {
                tone_sample_spacing,
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => Self::CurveMotifPaths {
                tone_sample_spacing: *tone_sample_spacing,
                resource_index: *resource_index,
                style: *style,
                mirror_alternate_rows: *mirror_alternate_rows,
                alternate_row_phase: *alternate_row_phase,
            },
            PatternOutputRealizationRecipe::ConnectionPaths {
                selection,
                program,
                style,
            } => Self::ConnectionPaths {
                selection: *selection,
                program: ConnectionProgramDtoV6::from_domain(program),
                style: *style,
            },
            PatternOutputRealizationRecipe::MazeWalls { program, style } => Self::MazeWalls {
                program: MazeProgramDtoV6::from_domain(program),
                style: *style,
            },
            PatternOutputRealizationRecipe::VoronoiRegions => Self::VoronoiRegions,
            PatternOutputRealizationRecipe::GuideFaceRegions { dimension_indices } => {
                Self::GuideFaceRegions {
                    dimension_indices: dimension_indices.clone(),
                }
            }
        }
    }

    /// Restores one ID-free output recipe without accepting derived output state.
    ///
    /// # Errors
    ///
    /// Returns the recipe-local output conversion diagnostic for malformed v4 payloads.
    fn into_domain(self) -> Result<PatternOutputRealizationRecipe, PresetIoError> {
        Ok(match self {
            Self::Marks => PatternOutputRealizationRecipe::Marks,
            Self::AdaptiveSquareMarks => PatternOutputRealizationRecipe::AdaptiveSquareMarks,
            Self::AdaptiveSquareBlueNoiseMarks => PatternOutputRealizationRecipe::AdaptiveSquareBlueNoiseMarks,
            Self::AuthoredClosedShapeMarks {
                resource_index,
                orientation,
            } => PatternOutputRealizationRecipe::AuthoredClosedShapeMarks {
                resource_index,
                orientation: orientation.into_domain(),
            },
            Self::StructuralPaths {
                tone_sample_spacing,
                style,
            } => PatternOutputRealizationRecipe::StructuralPaths {
                tone_sample_spacing,
                style,
            },
            Self::CurveMotifPaths {
                tone_sample_spacing,
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => PatternOutputRealizationRecipe::CurveMotifPaths {
                tone_sample_spacing,
                resource_index,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            },
            Self::ConnectionPaths {
                selection,
                program,
                style,
            } => PatternOutputRealizationRecipe::ConnectionPaths {
                selection,
                program: program.into_domain(),
                style,
            },
            Self::MazeWalls { program, style } => PatternOutputRealizationRecipe::MazeWalls {
                program: program.into_domain(),
                style,
            },
            Self::VoronoiRegions => PatternOutputRealizationRecipe::VoronoiRegions,
            Self::GuideFaceRegions { dimension_indices } => {
                PatternOutputRealizationRecipe::GuideFaceRegions { dimension_indices }
            }
        })
    }
}

impl GeneralizedSiteProductDraftDto {
    /// Converts typed index references into standalone DTO form.
    fn from_domain(value: &GeneralizedSiteProductDraft) -> Self {
        match value {
            GeneralizedSiteProductDraft::Intersections {
                dimension_indices,
                merge_epsilon,
            } => Self::Intersections {
                dimension_indices: dimension_indices.clone(),
                merge_epsilon: *merge_epsilon,
            },
            GeneralizedSiteProductDraft::AlongGuides {
                dimension_indices,
                interval_multiplier,
                phase,
            } => Self::AlongGuides {
                dimension_indices: dimension_indices.clone(),
                interval_multiplier: *interval_multiplier,
                phase: *phase,
            },
        }
    }

    /// Converts standalone index references back to typed recipe data.
    fn into_domain(self) -> GeneralizedSiteProductDraft {
        match self {
            Self::Intersections {
                dimension_indices,
                merge_epsilon,
            } => GeneralizedSiteProductDraft::Intersections {
                dimension_indices,
                merge_epsilon,
            },
            Self::AlongGuides {
                dimension_indices,
                interval_multiplier,
                phase,
            } => GeneralizedSiteProductDraft::AlongGuides {
                dimension_indices,
                interval_multiplier,
                phase,
            },
        }
    }
}

impl MarkOrientationDraftDto {
    /// Converts typed orientation selection into standalone DTO form.
    fn from_domain(value: &MarkOrientationDraft) -> Self {
        match value {
            MarkOrientationDraft::Fixed => Self::Fixed,
            MarkOrientationDraft::GuideTangent { dimension_index } => Self::GuideTangent {
                dimension_index: *dimension_index,
            },
            MarkOrientationDraft::GuideNormal { dimension_index } => Self::GuideNormal {
                dimension_index: *dimension_index,
            },
        }
    }

    /// Converts standalone orientation selection back to typed recipe data.
    fn into_domain(self) -> MarkOrientationDraft {
        match self {
            Self::Fixed => MarkOrientationDraft::Fixed,
            Self::GuideTangent { dimension_index } => {
                MarkOrientationDraft::GuideTangent { dimension_index }
            }
            Self::GuideNormal { dimension_index } => {
                MarkOrientationDraft::GuideNormal { dimension_index }
            }
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum ChannelConfigurationDto {
    Legacy {
        channels: Vec<LegacyChannelDto>,
    },
    Topology {
        model: HalftoneChannelModelDto,
        channels: Vec<ModeledChannelDto>,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyChannelDto {
    id: u64,
    pattern_instance: ChannelPatternInstanceDto,
    appearance: AppearanceDto,
    source_mapping: LegacySourceMappingDto,
    weighting: SourceWeightingDto,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeledChannelDto {
    role: HalftoneChannelRoleDto,
    id: u64,
    pattern_instance: ChannelPatternInstanceDto,
    mapping: SourceMappingDto,
    weighting: SourceWeightingDto,
    paint: PaintDto,
    visible: bool,
    opacity: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentPatternSettingsDto {
    definition_id: u64,
    density: DensityDto,
    pattern_rotation_degrees: f64,
    shape_rotation_degrees: f64,
}

/// Sparse persisted effective Start values retained as last-ALL authoring intent.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentAppearanceBaselineDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    density: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    density_aspect: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pattern_rotation_degrees: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    translation_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    translation_y: Option<f64>,
}

impl DocumentAppearanceBaselineDto {
    /// Copies validated domain-owned optional values without deriving them from channels.
    fn from_domain(value: &toniator_domain::DocumentAppearanceBaseline) -> Self {
        Self {
            density: value.density,
            density_aspect: value.density_aspect,
            pattern_rotation_degrees: value.pattern_rotation_degrees,
            translation_x: value.translation_x,
            translation_y: value.translation_y,
        }
    }

    /// Rebuilds the sparse domain value; the complete document validates its numeric bounds.
    fn into_domain(self) -> toniator_domain::DocumentAppearanceBaseline {
        toniator_domain::DocumentAppearanceBaseline {
            density: self.density,
            density_aspect: self.density_aspect,
            pattern_rotation_degrees: self.pattern_rotation_degrees,
            translation_x: self.translation_x,
            translation_y: self.translation_y,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelPatternInstanceDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    definition_override: Option<u64>,
    layout_delta: LayoutDeltaDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    shape_rotation_delta_degrees: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    output_response_deltas: Vec<PatternOutputResponseDeltaDtoV6>,
}

/// Current-v7 optional channel response intent keyed to a structural output.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatternOutputResponseDeltaDtoV6 {
    output_layer_id: u64,
    delta: ChannelGeometryResponseDeltaDto,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PatternGeometryResponseDto {
    Marks,
    Connected {
        bias: f64,
    },
    Regions {
        algorithm: RegionResizeAlgorithmDtoV6,
    },
}

/// Current-v7 positive-geometry region resize selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum RegionResizeAlgorithmDtoV6 {
    Scale,
    UniformOffset,
}

/// Current v7 sampling selector; absence is intentionally rejected by serde.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum RegionSamplingStrategyDtoV6 {
    ReferencePoint,
    AreaAverage,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ChannelGeometryResponseDeltaDto {
    Marks { delta: MarkResponseDeltaDto },
    Connected { delta: ConnectedResponseDeltaDto },
    Regions { delta: RegionResponseDeltaDtoV6 },
}

/// Current-v7 additive fill-endpoint delta record shared by both algorithms.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionResponseDeltaDtoV6 {
    minimum_fill_delta: Option<f64>,
    maximum_fill_delta: Option<f64>,
}

impl PatternGeometryResponseDto {
    /// Projects only Pattern-owned alignment or resize construction.
    fn from_domain(value: &PatternGeometryResponse) -> Self {
        match value {
            PatternGeometryResponse::Marks(_) => Self::Marks,
            PatternGeometryResponse::Connected(value) => Self::Connected { bias: value.bias },
            PatternGeometryResponse::Regions(value) => Self::Regions {
                algorithm: RegionResizeAlgorithmDtoV6::from_domain(value.algorithm),
            },
        }
    }

    /// Rebuilds a neutral response shell for structural bundle validation.
    fn into_domain(self) -> PatternGeometryResponse {
        match self {
            Self::Marks => PatternGeometryResponse::Marks(MarkGeometryResponse {
                minimum_fill: 0.0,
                maximum_fill: 1.0,
            }),
            Self::Connected { bias } => {
                PatternGeometryResponse::Connected(ConnectedGeometryResponse {
                    minimum_thickness: 0.0,
                    maximum_thickness: 1.0,
                    bias,
                })
            }
            Self::Regions { algorithm } => {
                PatternGeometryResponse::Regions(RegionGeometryResponse {
                    algorithm: algorithm.into_domain(),
                    sampling: RegionSamplingStrategy::AreaAverage,
                    minimum_fill: 0.0,
                    maximum_fill: 1.0,
                })
            }
        }
    }
}

impl ChannelGeometryResponseDeltaDto {
    /// Projects one typed channel delta without materializing an effective response.
    fn from_domain(value: &ChannelGeometryResponseDelta) -> Self {
        match value {
            ChannelGeometryResponseDelta::Marks(delta) => Self::Marks {
                delta: MarkResponseDeltaDto::from_domain(delta),
            },
            ChannelGeometryResponseDelta::Connected(delta) => Self::Connected {
                delta: ConnectedResponseDeltaDto::from_domain(delta),
            },
            ChannelGeometryResponseDelta::Regions(delta) => Self::Regions {
                delta: RegionResponseDeltaDtoV6::from_domain(delta),
            },
        }
    }

    /// Rebuilds one typed channel delta for domain-owned alignment validation.
    fn into_domain(self) -> ChannelGeometryResponseDelta {
        match self {
            Self::Marks { delta } => ChannelGeometryResponseDelta::Marks(delta.into_domain()),
            Self::Connected { delta } => {
                ChannelGeometryResponseDelta::Connected(delta.into_domain())
            }
            Self::Regions { delta } => ChannelGeometryResponseDelta::Regions(delta.into_domain()),
        }
    }
}

impl RegionResizeAlgorithmDtoV6 {
    /// Projects the stable algorithm tag without evaluating region geometry.
    fn from_domain(value: RegionResizeAlgorithm) -> Self {
        match value {
            RegionResizeAlgorithm::Scale => Self::Scale,
            RegionResizeAlgorithm::UniformOffset => Self::UniformOffset,
        }
    }

    /// Rebuilds the stable algorithm tag without evaluating region geometry.
    fn into_domain(self) -> RegionResizeAlgorithm {
        match self {
            Self::Scale => RegionResizeAlgorithm::Scale,
            Self::UniformOffset => RegionResizeAlgorithm::UniformOffset,
        }
    }
}

impl RegionSamplingStrategyDtoV6 {
    /// Projects the stable sampling tag without deriving a sample.
    fn from_domain(value: RegionSamplingStrategy) -> Self {
        match value {
            RegionSamplingStrategy::ReferencePoint => Self::ReferencePoint,
            RegionSamplingStrategy::AreaAverage => Self::AreaAverage,
        }
    }
    /// Rebuilds the stable sampling tag without deriving a sample.
    fn into_domain(self) -> RegionSamplingStrategy {
        match self {
            Self::ReferencePoint => RegionSamplingStrategy::ReferencePoint,
            Self::AreaAverage => RegionSamplingStrategy::AreaAverage,
        }
    }
}

impl RegionResponseDeltaDtoV6 {
    /// Projects algorithm-compatible fill endpoint delta intent without materialization.
    fn from_domain(value: &RegionGeometryResponseDelta) -> Self {
        Self {
            minimum_fill_delta: value.minimum_fill_delta,
            maximum_fill_delta: value.maximum_fill_delta,
        }
    }
    /// Rebuilds algorithm-compatible fill endpoint delta intent without materialization.
    fn into_domain(self) -> RegionGeometryResponseDelta {
        RegionGeometryResponseDelta {
            minimum_fill_delta: self.minimum_fill_delta,
            maximum_fill_delta: self.maximum_fill_delta,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutDeltaDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    density: Option<DensityDeltaDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation_degrees: Option<f64>,
    translation_x: f64,
    translation_y: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DensityDeltaDto {
    density_delta: f64,
    aspect_delta: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkResponseDeltaDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum_fill_delta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum_fill_delta: Option<f64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectedResponseDeltaDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum_thickness_delta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum_thickness_delta: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bias_delta: Option<f64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DensityDto {
    density: f64,
    aspect: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppearanceDto {
    visible: bool,
    color: ColorDto,
    opacity: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySourceMappingDto {
    component: SourceComponentDto,
    placement: SourcePlacementDto,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceMappingDto {
    component: SourceMappingComponentDto,
    placement: SourcePlacementDto,
    inverted: bool,
    gain: f64,
    bias: f64,
    tone: SourceToneDto,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceWeightingDto {
    mapping: SourceMappingDto,
    strength: f64,
    response: ArtworkWeightResponseDtoV6,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceToneDto {
    black_point: f64,
    white_point: f64,
    gamma: f64,
    contrast: f64,
    cutoff: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ColorDto {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum PaintDto {
    Solid { color: ColorDto },
    SampledSource,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum EmbeddedSourceFormatDto {
    Png,
    Svg,
    Jpeg,
    Webp,
    Bmp,
    Tiff,
    OpenExr,
    Avif,
    JpegXl,
    Gif,
    Video,
}
impl From<EmbeddedSourceFormat> for EmbeddedSourceFormatDto {
    /// Projects each supported encoded format without conflating media kind and image sampling.
    fn from(value: EmbeddedSourceFormat) -> Self {
        match value {
            EmbeddedSourceFormat::Png => Self::Png,
            EmbeddedSourceFormat::Svg => Self::Svg,
            EmbeddedSourceFormat::Jpeg => Self::Jpeg,
            EmbeddedSourceFormat::Webp => Self::Webp,
            EmbeddedSourceFormat::Bmp => Self::Bmp,
            EmbeddedSourceFormat::Tiff => Self::Tiff,
            EmbeddedSourceFormat::OpenExr => Self::OpenExr,
            EmbeddedSourceFormat::Avif => Self::Avif,
            EmbeddedSourceFormat::JpegXl => Self::JpegXl,
            EmbeddedSourceFormat::Gif => Self::Gif,
            EmbeddedSourceFormat::Video => Self::Video,
        }
    }
}
impl From<EmbeddedSourceFormatDto> for EmbeddedSourceFormat {
    /// Reconstructs the exact stored encoded format for subsequent media-provider validation.
    fn from(value: EmbeddedSourceFormatDto) -> Self {
        match value {
            EmbeddedSourceFormatDto::Png => Self::Png,
            EmbeddedSourceFormatDto::Svg => Self::Svg,
            EmbeddedSourceFormatDto::Jpeg => Self::Jpeg,
            EmbeddedSourceFormatDto::Webp => Self::Webp,
            EmbeddedSourceFormatDto::Bmp => Self::Bmp,
            EmbeddedSourceFormatDto::Tiff => Self::Tiff,
            EmbeddedSourceFormatDto::OpenExr => Self::OpenExr,
            EmbeddedSourceFormatDto::Avif => Self::Avif,
            EmbeddedSourceFormatDto::JpegXl => Self::JpegXl,
            EmbeddedSourceFormatDto::Gif => Self::Gif,
            EmbeddedSourceFormatDto::Video => Self::Video,
        }
    }
}
macro_rules! dto_enum { ($dto:ident, $domain:ident { $($variant:ident),+ $(,)? }) => {
    #[derive(Clone, Copy, Serialize, Deserialize)] #[serde(rename_all = "snake_case")] enum $dto { $($variant),+ }
    impl From<$domain> for $dto { fn from(value: $domain) -> Self { match value { $($domain::$variant => Self::$variant),+ } } }
    impl From<$dto> for $domain { fn from(value: $dto) -> Self { match value { $($dto::$variant => Self::$variant),+ } } }
}; }
dto_enum!(
    HalftoneChannelModelDto,
    HalftoneChannelModel {
        Rgb,
        Cmyk,
        SourceColorAlpha
    }
);
dto_enum!(
    HalftoneChannelRoleDto,
    HalftoneChannelRole {
        Red,
        Green,
        Blue,
        Cyan,
        Magenta,
        Yellow,
        Black,
        SourceColor
    }
);
dto_enum!(SourceComponentDto, SourceComponent { Luminance, Alpha });
dto_enum!(SourcePlacementDto, SourcePlacement { StretchToCanvas });
dto_enum!(
    SourceMappingComponentDto,
    SourceMappingComponent {
        Red,
        Green,
        Blue,
        Cyan,
        Magenta,
        Yellow,
        Black,
        Alpha,
        Luminance
    }
);

impl DocumentConfigurationDtoV12 {
    /// Separates former raw response authority from a current, neutral calibration shell.
    ///
    /// The shell can be bound for exact structural calibration but is never returned as a
    /// publishable configuration. Inactive response kinds receive current coverage defaults;
    /// the former values remain typed in the pending record until engine conversion.
    ///
    /// # Errors
    /// Rejects invalid raw fields, malformed End tracks, or an invalid neutral shell.
    fn into_pending_raw_import(
        mut self,
        destination: &Document,
    ) -> Result<PendingRawPresetImport, ValidationError> {
        let raw_start = self.response_settings.into_domain();
        let raw_named = std::mem::take(&mut self.channel_response_overrides)
            .into_iter().map(ChannelResponseOverrideDto::into_domain).collect::<Vec<_>>();
        let raw_end = std::mem::take(&mut self.end_overrides)
            .into_iter().map(EndOverrideDto::into_domain)
            .collect::<Result<Vec<_>, _>>()?;

        let mut neutral = raw_start.clone();
        let default = DocumentResponseSettings::default();
        neutral.marks = default.marks;
        neutral.connected_minimum_thickness = default.connected_minimum_thickness;
        neutral.connected_maximum_thickness = default.connected_maximum_thickness;
        neutral.regions_minimum_fill = default.regions_minimum_fill;
        neutral.regions_maximum_fill = default.regions_maximum_fill;
        self.response_settings = DocumentResponseSettingsDto::from_domain(&neutral);
        self.channel_response_overrides = raw_named.iter().filter_map(|entry| {
            let mut entry = entry.clone();
            match &mut entry.response {
                ChannelOutputResponse::Marks { minimum_fill, maximum_fill, .. }
                | ChannelOutputResponse::Regions { minimum_fill, maximum_fill, .. } => {
                    *minimum_fill = None;
                    *maximum_fill = None;
                }
                ChannelOutputResponse::Connected { minimum_thickness, maximum_thickness } => {
                    *minimum_thickness = None;
                    *maximum_thickness = None;
                }
            }
            let empty = match &entry.response {
                ChannelOutputResponse::Marks { minimum_fill, maximum_fill, density_mode, size_scale } =>
                    minimum_fill.is_none() && maximum_fill.is_none() && density_mode.is_none() && size_scale.is_none(),
                ChannelOutputResponse::Connected { minimum_thickness, maximum_thickness } =>
                    minimum_thickness.is_none() && maximum_thickness.is_none(),
                ChannelOutputResponse::Regions { minimum_fill, maximum_fill, sampling } =>
                    minimum_fill.is_none() && maximum_fill.is_none() && sampling.is_none(),
            };
            (!empty).then(|| ChannelResponseOverrideDto::from_domain(&entry))
        }).collect();
        self.end_overrides = raw_end.iter().filter(|entry| !matches!(entry,
            TemporalEndOverride::Scalar(value) if matches!(value.field,
                PropertyFieldId::MarkMinimumFill | PropertyFieldId::MarkMaximumFill
                | PropertyFieldId::ConnectedMinimumThickness | PropertyFieldId::ConnectedMaximumThickness
                | PropertyFieldId::RegionMinimumFill | PropertyFieldId::RegionMaximumFill)
        )).map(|entry| EndOverrideDto::from_domain(entry).map_err(|_| ValidationError::new(
            "preset.raw_end", "former non-response End track could not be preserved"
        ))).collect::<Result<Vec<_>, _>>()?;
        let neutral = self.into_domain_configuration(destination)?;
        PendingRawPresetImport::new(neutral, raw_start, raw_named, raw_end)
    }

    /// Projects reusable Start settings, last-ALL Appearance, channel response, and End intent using current authority.
    ///
    /// # Errors
    ///
    /// Returns a domain persistence diagnostic when the document exposes an
    /// incoherent legacy/modeled channel representation.
    fn from_domain(document: &Document) -> Result<Self, SaveError> {
        Self::from_configuration(&DocumentConfiguration::capture(document))
    }

    /// Projects source-free Start settings, last-ALL Appearance, channel response, and End intent into the current configuration schema.
    ///
    /// # Errors
    ///
    /// Returns a domain persistence diagnostic when configuration channel
    /// authority is neither a coherent legacy list nor a modeled topology.
    fn from_configuration(configuration: &DocumentConfiguration) -> Result<Self, SaveError> {
        let channel_configuration = match (
            configuration.channels(),
            configuration.channel_model(),
            configuration.channel_topology(),
        ) {
            (Some(channels), None, None) => ChannelConfigurationDto::Legacy {
                channels: channels.iter().map(LegacyChannelDto::from_domain).collect(),
            },
            (None, Some(model), Some(topology)) => ChannelConfigurationDto::Topology {
                model: model.into(),
                channels: topology
                    .channels()
                    .iter()
                    .map(ModeledChannelDto::from_domain)
                    .collect(),
            },
            _ => {
                return Err(SaveError::DomainValidation {
                    context: "document has an incoherent channel configuration".into(),
                });
            }
        };
        Ok(Self {
            cmyk_black_generation: configuration.cmyk_black_generation(),
            pattern_definition_bundles: configuration
                .pattern_definition_bundles()
                .iter()
                .map(PatternDefinitionBundleDtoV6::from_domain)
                .collect(),
            pattern_settings: DocumentPatternSettingsDto::from_domain(
                configuration.pattern_settings(),
            ),
            response_settings: DocumentResponseSettingsDto::from_domain(
                configuration.response_settings(),
            ),
            channel_response_overrides: configuration
                .channel_response_overrides()
                .iter()
                .map(ChannelResponseOverrideDto::from_domain)
                .collect(),
            appearance_baseline: DocumentAppearanceBaselineDto::from_domain(
                configuration.appearance_baseline(),
            ),
            channel_configuration,
            authored_structures: configuration
                .authored_structures()
                .iter()
                .map(AuthoredStructureDtoV6::from_domain)
                .collect(),
            end_overrides: configuration
                .temporal_end_overrides()
                .iter()
                .map(EndOverrideDto::from_domain)
                .collect::<Result<_, _>>()?,
            saved_calibrations: configuration.saved_calibrations()
                .iter().map(AttachedCalibrationDto::from_domain).collect(),
            baseline_saved_calibration: configuration.baseline_saved_calibration()
                .map(SavedCalibrationDto::from_domain),
        })
    }

    /// Rebuilds one shared configuration against explicit project-specific authority.
    ///
    /// # Errors
    ///
    /// Returns current domain diagnostics for malformed authored resources,
    /// definitions, channel topology, mappings, or destination-dependent values.
    fn into_document(
        self,
        id: DocumentId,
        canvas: CanvasSpec,
        source: SourceReference,
    ) -> Result<Document, ValidationError> {
        let appearance_baseline = self.appearance_baseline.into_domain();
        let response_settings = self.response_settings.into_domain();
        let channel_response_overrides = self
            .channel_response_overrides
            .into_iter()
            .map(ChannelResponseOverrideDto::into_domain)
            .collect();
        let definitions = self
            .pattern_definition_bundles
            .into_iter()
            .map(PatternDefinitionBundleDtoV6::into_domain)
            .collect::<Result<Vec<_>, _>>()?;
        let authored_structures = self
            .authored_structures
            .into_iter()
            .map(AuthoredStructureDtoV6::into_domain)
            .collect::<Result<Vec<_>, _>>()?;
        let end_overrides = self
            .end_overrides
            .into_iter()
            .map(EndOverrideDto::into_domain)
            .collect::<Result<Vec<_>, _>>()?;
        let document = match self.channel_configuration {
            ChannelConfigurationDto::Legacy { channels } => {
                Document::with_source_and_authored_structures(
                    id,
                    canvas,
                    source,
                    definitions,
                    self.pattern_settings.into_domain(),
                    channels
                        .into_iter()
                        .map(LegacyChannelDto::into_domain)
                        .collect(),
                    authored_structures,
                )
            }
            ChannelConfigurationDto::Topology { model, channels } => {
                Document::with_source_topology_and_authored_structures(
                    id,
                    canvas,
                    source,
                    definitions,
                    self.pattern_settings.into_domain(),
                    model.into(),
                    ChannelTopology::new(
                        channels
                            .into_iter()
                            .map(ModeledChannelDto::into_domain)
                            .collect(),
                    ),
                    authored_structures,
                )
            }
        }?
        .with_appearance_baseline(appearance_baseline)?
        .with_cmyk_black_generation(self.cmyk_black_generation)?
        .with_response_authority(response_settings, channel_response_overrides)?;
        let document = document.with_temporal_authority(toniator_domain::ProjectTiming::default(), end_overrides)?;
        let calibrations = self.saved_calibrations.into_iter()
            .map(AttachedCalibrationDto::into_domain).collect::<Result<Vec<_>, _>>()?;
        let baseline = self.baseline_saved_calibration
            .map(SavedCalibrationDto::into_domain).transpose()?;
        document.with_saved_calibration_authority(calibrations, baseline)
    }

    /// Rebuilds and captures one reusable configuration against a destination's validation context.
    ///
    /// # Errors
    ///
    /// Returns current complete-document validation diagnostics without
    /// publishing any document or filesystem state.
    fn into_domain_configuration(
        self,
        destination: &Document,
    ) -> Result<DocumentConfiguration, ValidationError> {
        let document = self.into_document(
            destination.id(),
            destination.canvas().clone(),
            destination.source().clone(),
        )?;
        Ok(DocumentConfiguration::capture(&document))
    }
}

impl AuthoredStructureDtoV6 {
    /// Projects one validated domain-owned structure into deterministic current-v7 persistence fields.
    fn from_domain(value: &AuthoredStructure) -> Self {
        Self {
            id: value.id().0,
            kind: AuthoredStructureKindDtoV6::from_domain(value.kind()),
            segments: value
                .segments()
                .iter()
                .map(AuthoredCurveSegmentDtoV6::from_domain)
                .collect(),
        }
    }

    /// Rebuilds one validated domain-owned structure before the document can commit loaded data.
    ///
    /// # Errors
    ///
    /// Returns the stable domain validation diagnostic for invalid IDs, coordinates, topology, or bounds.
    fn into_domain(self) -> Result<AuthoredStructure, ValidationError> {
        AuthoredStructure::new(
            AuthoredStructureId(self.id),
            self.kind.into_domain(),
            self.segments
                .into_iter()
                .map(AuthoredCurveSegmentDtoV6::into_domain)
                .collect(),
        )
    }
}

impl AuthoredStructureDraftDtoV4 {
    /// Projects one recipe-local authored resource without assigning a document-stable ID.
    fn from_domain(value: &AuthoredStructureDraft) -> Self {
        Self {
            kind: AuthoredStructureKindDtoV6::from_domain(value.kind()),
            segments: value
                .segments()
                .iter()
                .map(AuthoredCurveSegmentDtoV6::from_domain)
                .collect(),
        }
    }

    /// Rebuilds one recipe-local authored resource before root-table validation.
    ///
    /// # Errors
    ///
    /// Returns the stable domain topology diagnostic when the typed payload is invalid.
    fn into_domain(self) -> Result<AuthoredStructureDraft, PresetIoError> {
        AuthoredStructureDraft::new(
            self.kind.into_domain(),
            self.segments
                .into_iter()
                .map(AuthoredCurveSegmentDtoV6::into_domain)
                .collect(),
        )
        .map_err(|error| PresetIoError {
            context: error.to_string(),
        })
    }
}

impl AuthoredStructureKindDtoV6 {
    /// Converts declared domain topology into its stable current-v7 string representation.
    fn from_domain(value: AuthoredStructureKind) -> Self {
        match value {
            AuthoredStructureKind::OpenPath => Self::OpenPath,
            AuthoredStructureKind::ClosedShape => Self::ClosedShape,
        }
    }

    /// Converts stable current-v7 topology into its domain-owned enum.
    fn into_domain(self) -> AuthoredStructureKind {
        match self {
            Self::OpenPath => AuthoredStructureKind::OpenPath,
            Self::ClosedShape => AuthoredStructureKind::ClosedShape,
        }
    }
}

impl AuthoredCurveSegmentDtoV6 {
    /// Projects one explicit domain segment into the matching tagged current-v7 representation.
    fn from_domain(value: &AuthoredCurveSegment) -> Self {
        match value {
            AuthoredCurveSegment::Line { start, end } => Self::Line {
                start: AuthoredPointDtoV6::from_domain(*start),
                end: AuthoredPointDtoV6::from_domain(*end),
            },
            AuthoredCurveSegment::CubicBezier {
                start,
                control_1,
                control_2,
                end,
            } => Self::CubicBezier {
                start: AuthoredPointDtoV6::from_domain(*start),
                control_1: AuthoredPointDtoV6::from_domain(*control_1),
                control_2: AuthoredPointDtoV6::from_domain(*control_2),
                end: AuthoredPointDtoV6::from_domain(*end),
            },
        }
    }

    /// Converts one tagged current-v7 segment without inferring closure, winding, or render semantics.
    fn into_domain(self) -> AuthoredCurveSegment {
        match self {
            Self::Line { start, end } => AuthoredCurveSegment::Line {
                start: start.into_domain(),
                end: end.into_domain(),
            },
            Self::CubicBezier {
                start,
                control_1,
                control_2,
                end,
            } => AuthoredCurveSegment::CubicBezier {
                start: start.into_domain(),
                control_1: control_1.into_domain(),
                control_2: control_2.into_domain(),
                end: end.into_domain(),
            },
        }
    }
}

impl AuthoredPointDtoV6 {
    /// Projects one authored coordinate pair into deterministic current-v7 numeric fields.
    fn from_domain(value: AuthoredPoint2) -> Self {
        Self {
            x: value.x,
            y: value.y,
        }
    }

    /// Converts one stored coordinate pair for authoritative domain validation.
    fn into_domain(self) -> AuthoredPoint2 {
        AuthoredPoint2 {
            x: self.x,
            y: self.y,
        }
    }
}

impl PatternDefinitionDtoV6 {
    fn from_domain(value: &PatternDefinition) -> Self {
        Self {
            id: value.id.0,
            name: value.name.clone(),
            family: PatternFamilyDtoV6::from_domain(&value.family),
            mechanisms: value
                .mechanisms
                .iter()
                .map(PatternMechanismDtoV6::from_domain)
                .collect(),
            output_layers: value
                .output_layers
                .iter()
                .map(PatternOutputLayerDtoV6::from_domain)
                .collect(),
            modulation: PatternModulationDtoV6 {},
            coverage: CoverageDtoV6 {
                guard_steps: value.coverage.guard_steps,
                additional_margin: value.coverage.additional_margin,
            },
        }
    }
    fn into_domain(self) -> PatternDefinition {
        PatternDefinition {
            id: PatternDefinitionId(self.id),
            name: self.name,
            family: self.family.into_domain(),
            mechanisms: self
                .mechanisms
                .into_iter()
                .map(PatternMechanismDtoV6::into_domain)
                .collect(),
            output_layers: self
                .output_layers
                .into_iter()
                .map(PatternOutputLayerDtoV6::into_domain)
                .collect(),
            modulation: toniator_domain::PatternModulation,
            coverage: CoveragePolicy {
                guard_steps: self.coverage.guard_steps,
                additional_margin: self.coverage.additional_margin,
            },
        }
    }
}

impl PatternDefinitionBundleDtoV6 {
    /// Projects one complete v7 structural-and-response bundle without derived state.
    fn from_domain(value: &PatternDefinitionBundle) -> Self {
        Self {
            definition: PatternDefinitionDtoV6::from_domain(&value.definition),
            output_settings: value
                .output_settings
                .iter()
                .map(|setting| PatternOutputSettingsDtoV6 {
                    output_layer_id: setting.output_layer_id.0,
                    response: PatternGeometryResponseDto::from_domain(&setting.response),
                })
                .collect(),
        }
    }

    /// Rebuilds one complete v7 bundle for domain-owned alignment validation.
    fn into_domain(self) -> Result<PatternDefinitionBundle, ValidationError> {
        Ok(PatternDefinitionBundle {
            definition: self.definition.into_domain(),
            output_settings: self
                .output_settings
                .into_iter()
                .map(|setting| PatternOutputSettings {
                    output_layer_id: PatternOutputLayerId(setting.output_layer_id),
                    response: setting.response.into_domain(),
                })
                .collect(),
        })
    }
}
impl PatternFamilyDtoV6 {
    fn from_domain(value: &toniator_domain::PatternFamily) -> Self {
        match value {
            toniator_domain::PatternFamily::GuideIntersections {
                guide_mechanism_id,
                site_mechanism_id,
            } => Self::GuideIntersections {
                guide_mechanism_id: guide_mechanism_id.0,
                site_mechanism_id: site_mechanism_id.0,
            },
            toniator_domain::PatternFamily::RandomSites {
                base_site_process_id,
                density_modulation_id,
                exclusion_id,
                site_product_id,
            } => Self::RandomSites {
                base_site_process_id: base_site_process_id.0,
                density_modulation_id: density_modulation_id.0,
                exclusion_id: exclusion_id.0,
                site_product_id: site_product_id.0,
            },
            toniator_domain::PatternFamily::ParametricCurve {
                curve_mechanism_id,
                site_mechanism_id,
            } => Self::ParametricCurve {
                curve_mechanism_id: curve_mechanism_id.0,
                site_mechanism_id: site_mechanism_id.map(|id| id.0),
            },
        }
    }
    fn into_domain(self) -> toniator_domain::PatternFamily {
        match self {
            Self::GuideIntersections {
                guide_mechanism_id,
                site_mechanism_id,
            } => toniator_domain::PatternFamily::GuideIntersections {
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
            },
            Self::RandomSites {
                base_site_process_id,
                density_modulation_id,
                exclusion_id,
                site_product_id,
            } => toniator_domain::PatternFamily::RandomSites {
                base_site_process_id: PatternMechanismId(base_site_process_id),
                density_modulation_id: PatternMechanismId(density_modulation_id),
                exclusion_id: PatternMechanismId(exclusion_id),
                site_product_id: PatternMechanismId(site_product_id),
            },
            Self::ParametricCurve {
                curve_mechanism_id,
                site_mechanism_id,
            } => toniator_domain::PatternFamily::ParametricCurve {
                curve_mechanism_id: PatternMechanismId(curve_mechanism_id),
                site_mechanism_id: site_mechanism_id.map(PatternMechanismId),
            },
        }
    }
}
impl PatternMechanismDtoV6 {
    /// Serializes exact authored mechanism identity, including persistent extent policy, without deriving geometry.
    fn from_domain(value: &toniator_domain::PatternMechanism) -> Self {
        match value {
            toniator_domain::PatternMechanism::StraightGuides { id } => {
                Self::StraightGuides { id: id.0 }
            }
            toniator_domain::PatternMechanism::GuideIntersections {
                id,
                guide_mechanism_id,
            } => Self::GuideIntersections {
                id: id.0,
                guide_mechanism_id: guide_mechanism_id.0,
            },
            toniator_domain::PatternMechanism::StraightGuideDimensions { id, dimensions } => {
                Self::StraightGuideDimensions {
                    id: id.0,
                    dimensions: dimensions
                        .iter()
                        .map(StraightGuideDimensionDtoV6::from_domain)
                        .collect(),
                }
            }
            toniator_domain::PatternMechanism::GuideDimensions { id, dimensions } => {
                Self::GuideDimensions {
                    id: id.0,
                    dimensions: dimensions
                        .iter()
                        .map(GuideDimensionDtoV6::from_domain)
                        .collect(),
                }
            }
            toniator_domain::PatternMechanism::SelectedGuideIntersections {
                id,
                guide_mechanism_id,
                dimensions,
                merge_epsilon,
            } => Self::SelectedGuideIntersections {
                id: id.0,
                guide_mechanism_id: guide_mechanism_id.0,
                dimensions: dimensions.iter().map(|id| id.0).collect(),
                merge_epsilon: *merge_epsilon,
            },
            toniator_domain::PatternMechanism::AlongGuideSites {
                id,
                guide_mechanism_id,
                dimensions,
                interval_multiplier,
                phase,
            } => Self::AlongGuideSites {
                id: id.0,
                guide_mechanism_id: guide_mechanism_id.0,
                dimensions: dimensions.iter().map(|id| id.0).collect(),
                interval_multiplier: *interval_multiplier,
                phase: *phase,
            },
            toniator_domain::PatternMechanism::ParametricCurveSource {
                id,
                curve,
                spiral_coverage,
                repetition,
            } => Self::ParametricCurveSource {
                id: id.0,
                curve: ParametricCurveDtoV6::from_domain(curve),
                spiral_coverage: match spiral_coverage {
                    SpiralCoveragePolicy::Fixed => SpiralCoveragePolicyDtoV3::Fixed,
                    SpiralCoveragePolicy::CoverCanvas => SpiralCoveragePolicyDtoV3::CoverCanvas,
                },
                repetition: GuideRepetitionDtoV6::from_domain(repetition),
            },
            toniator_domain::PatternMechanism::AlongParametricCurveSites {
                id,
                curve_mechanism_id,
                interval,
                phase,
            } => Self::AlongParametricCurveSites {
                id: id.0,
                curve_mechanism_id: curve_mechanism_id.0,
                interval: *interval,
                phase: *phase,
            },
            toniator_domain::PatternMechanism::RandomSiteProcess {
                id,
                character,
                nominal_spacing,
                seed,
            } => Self::RandomSiteProcess {
                id: id.0,
                character: RandomSiteCharacterDtoV6::from_domain(character),
                nominal_spacing: *nominal_spacing,
                seed: *seed,
            },
            toniator_domain::PatternMechanism::SiteDensityModulation {
                id,
                base_site_process_id,
                modulation,
            } => Self::SiteDensityModulation {
                id: id.0,
                base_site_process_id: base_site_process_id.0,
                modulation: SiteDensityModulationDtoV6::from_domain(modulation),
            },
            toniator_domain::PatternMechanism::SiteExclusion {
                id,
                density_modulation_id,
                policy,
            } => Self::SiteExclusion {
                id: id.0,
                density_modulation_id: density_modulation_id.0,
                policy: SiteExclusionPolicyDtoV6::from_domain(policy),
            },
            toniator_domain::PatternMechanism::RandomSiteProduct {
                id,
                exclusion_id,
                maximum_attempts,
                maximum_neighbor_checks,
                refinement,
            } => Self::RandomSiteProduct {
                id: id.0,
                exclusion_id: exclusion_id.0,
                maximum_attempts: *maximum_attempts,
                maximum_neighbor_checks: *maximum_neighbor_checks,
                refinement: RandomSiteRefinementDtoV6::from_domain(refinement),
            },
        }
    }
    /// Restores required current mechanism fields; document validation remains the publication gate.
    fn into_domain(self) -> toniator_domain::PatternMechanism {
        match self {
            Self::StraightGuides { id } => toniator_domain::PatternMechanism::StraightGuides {
                id: PatternMechanismId(id),
            },
            Self::GuideIntersections {
                id,
                guide_mechanism_id,
            } => toniator_domain::PatternMechanism::GuideIntersections {
                id: PatternMechanismId(id),
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
            },
            Self::StraightGuideDimensions { id, dimensions } => {
                toniator_domain::PatternMechanism::StraightGuideDimensions {
                    id: PatternMechanismId(id),
                    dimensions: dimensions
                        .into_iter()
                        .map(StraightGuideDimensionDtoV6::into_domain)
                        .collect(),
                }
            }
            Self::GuideDimensions { id, dimensions } => {
                toniator_domain::PatternMechanism::GuideDimensions {
                    id: PatternMechanismId(id),
                    dimensions: dimensions
                        .into_iter()
                        .map(GuideDimensionDtoV6::into_domain)
                        .collect(),
                }
            }
            Self::SelectedGuideIntersections {
                id,
                guide_mechanism_id,
                dimensions,
                merge_epsilon,
            } => toniator_domain::PatternMechanism::SelectedGuideIntersections {
                id: PatternMechanismId(id),
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
                dimensions: dimensions.into_iter().map(GuideDimensionId).collect(),
                merge_epsilon,
            },
            Self::AlongGuideSites {
                id,
                guide_mechanism_id,
                dimensions,
                interval_multiplier,
                phase,
            } => toniator_domain::PatternMechanism::AlongGuideSites {
                id: PatternMechanismId(id),
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
                dimensions: dimensions.into_iter().map(GuideDimensionId).collect(),
                interval_multiplier,
                phase,
            },
            Self::ParametricCurveSource {
                id,
                curve,
                spiral_coverage,
                repetition,
            } => toniator_domain::PatternMechanism::ParametricCurveSource {
                id: PatternMechanismId(id),
                curve: curve.into_domain(),
                spiral_coverage: match spiral_coverage {
                    SpiralCoveragePolicyDtoV3::Fixed => SpiralCoveragePolicy::Fixed,
                    SpiralCoveragePolicyDtoV3::CoverCanvas => SpiralCoveragePolicy::CoverCanvas,
                },
                repetition: repetition.into_domain(),
            },
            Self::AlongParametricCurveSites {
                id,
                curve_mechanism_id,
                interval,
                phase,
            } => toniator_domain::PatternMechanism::AlongParametricCurveSites {
                id: PatternMechanismId(id),
                curve_mechanism_id: PatternMechanismId(curve_mechanism_id),
                interval,
                phase,
            },
            Self::RandomSiteProcess {
                id,
                character,
                nominal_spacing,
                seed,
            } => toniator_domain::PatternMechanism::RandomSiteProcess {
                id: PatternMechanismId(id),
                character: character.into_domain(),
                nominal_spacing,
                seed,
            },
            Self::SiteDensityModulation {
                id,
                base_site_process_id,
                modulation,
            } => toniator_domain::PatternMechanism::SiteDensityModulation {
                id: PatternMechanismId(id),
                base_site_process_id: PatternMechanismId(base_site_process_id),
                modulation: modulation.into_domain(),
            },
            Self::SiteExclusion {
                id,
                density_modulation_id,
                policy,
            } => toniator_domain::PatternMechanism::SiteExclusion {
                id: PatternMechanismId(id),
                density_modulation_id: PatternMechanismId(density_modulation_id),
                policy: policy.into_domain(),
            },
            Self::RandomSiteProduct {
                id,
                exclusion_id,
                maximum_attempts,
                maximum_neighbor_checks,
                refinement,
            } => toniator_domain::PatternMechanism::RandomSiteProduct {
                id: PatternMechanismId(id),
                exclusion_id: PatternMechanismId(exclusion_id),
                maximum_attempts,
                maximum_neighbor_checks,
                refinement: refinement.into_domain(),
            },
        }
    }
}

impl RandomSiteCharacterDtoV6 {
    /// Persists the active typed process without rewriting dormant independent mechanisms.
    fn from_domain(value: &RandomSiteCharacter) -> Self {
        match value {
            RandomSiteCharacter::Dispersion { layout } => Self::Dispersion { layout: *layout },
            RandomSiteCharacter::RawUniform => Self::RawUniform,
            RandomSiteCharacter::Even {
                minimum_center_distance,
            } => Self::Even {
                minimum_center_distance: *minimum_center_distance,
            },
            RandomSiteCharacter::Clustered {
                cluster_density,
                cluster_spread,
                cluster_strength,
            } => Self::Clustered {
                cluster_density: *cluster_density,
                cluster_spread: *cluster_spread,
                cluster_strength: *cluster_strength,
            },
            RandomSiteCharacter::Stratified { jitter } => Self::Stratified { jitter: *jitter },
        }
    }
    /// Restores the authored process; aggregate domain validation owns all numeric bounds.
    fn into_domain(self) -> RandomSiteCharacter {
        match self {
            Self::Dispersion { layout } => RandomSiteCharacter::Dispersion { layout },
            Self::RawUniform => RandomSiteCharacter::RawUniform,
            Self::Even {
                minimum_center_distance,
            } => RandomSiteCharacter::Even {
                minimum_center_distance,
            },
            Self::Clustered {
                cluster_density,
                cluster_spread,
                cluster_strength,
            } => RandomSiteCharacter::Clustered {
                cluster_density,
                cluster_spread,
                cluster_strength,
            },
            Self::Stratified { jitter } => RandomSiteCharacter::Stratified { jitter },
        }
    }
}

impl RandomSiteRefinementDtoV6 {
    /// Projects current random-site refinement into the current archive schema.
    fn from_domain(value: &toniator_domain::RandomSiteRefinement) -> Self {
        Self {
            enabled: value.enabled,
            density_weighted: value.density_weighted,
            iterations: value.iterations,
        }
    }

    /// Restores current random-site refinement without migration or fallback behavior.
    fn into_domain(self) -> toniator_domain::RandomSiteRefinement {
        toniator_domain::RandomSiteRefinement {
            enabled: self.enabled,
            density_weighted: self.density_weighted,
            iterations: self.iterations,
        }
    }
}

impl SiteDensityModulationDtoV6 {
    /// Projects authored density modulation into the current flat archive representation.
    fn from_domain(value: &SiteDensityModulation) -> Self {
        match value {
            SiteDensityModulation::Uniform => Self::Uniform,
            SiteDensityModulation::ArtworkWeighted => Self::ArtworkWeighted,
        }
    }

    /// Restores authored density modulation without resolving channel-dependent source intent.
    fn into_domain(self) -> SiteDensityModulation {
        match self {
            Self::Uniform => SiteDensityModulation::Uniform,
            Self::ArtworkWeighted => SiteDensityModulation::ArtworkWeighted,
        }
    }
}

impl ArtworkWeightResponseDtoV6 {
    fn from_domain(value: &ArtworkWeightResponse) -> Self {
        match value {
            ArtworkWeightResponse::Linear => Self::Linear,
            ArtworkWeightResponse::Smoothstep => Self::Smoothstep,
        }
    }
    fn into_domain(self) -> ArtworkWeightResponse {
        match self {
            Self::Linear => ArtworkWeightResponse::Linear,
            Self::Smoothstep => ArtworkWeightResponse::Smoothstep,
        }
    }
}

impl SiteExclusionPolicyDtoV6 {
    /// Projects current exclusion intent into the persisted schema without derived support.
    fn from_domain(value: &SiteExclusionPolicy) -> Self {
        match value {
            SiteExclusionPolicy::None => Self::None,
            SiteExclusionPolicy::MinimumCenterDistance { minimum } => {
                Self::MinimumCenterDistance { minimum: *minimum }
            }
            SiteExclusionPolicy::VisibleMarkMargin { margin } => {
                Self::VisibleMarkMargin { margin: *margin }
            }
        }
    }
    /// Restores current exclusion intent while leaving active-support resolution to evaluation.
    fn into_domain(self) -> SiteExclusionPolicy {
        match self {
            Self::None => SiteExclusionPolicy::None,
            Self::MinimumCenterDistance { minimum } => {
                SiteExclusionPolicy::MinimumCenterDistance { minimum }
            }
            Self::VisibleMarkMargin { margin } => SiteExclusionPolicy::VisibleMarkMargin { margin },
        }
    }
}
impl PatternOutputLayerDtoV6 {
    /// Serializes one authored output layer, including its explicit site-use filter.
    fn from_domain(value: &toniator_domain::PatternOutputLayer) -> Self {
        let source_filter = match value.source_filter {
            toniator_domain::SiteUseFilter::All => SiteUseFilterDtoV6::All,
            toniator_domain::SiteUseFilter::SitesUsedBy { output_layer_id } => {
                SiteUseFilterDtoV6::SitesUsedBy {
                    output_layer_id: output_layer_id.0,
                }
            }
            toniator_domain::SiteUseFilter::SitesUnusedBy { output_layer_id } => {
                SiteUseFilterDtoV6::SitesUnusedBy {
                    output_layer_id: output_layer_id.0,
                }
            }
        };
        let realization = match &value.realization {
            toniator_domain::PatternOutputRealization::CircularMarks { site_mechanism_id } => {
                PatternOutputRealizationDtoV6::CircularMarks {
                    site_mechanism_id: site_mechanism_id.0,
                }
            }
            toniator_domain::PatternOutputRealization::MarkPrototype {
                site_mechanism_id,
                prototype,
                orientation,
            } => PatternOutputRealizationDtoV6::MarkPrototype {
                site_mechanism_id: site_mechanism_id.0,
                prototype: MarkPrototypeDtoV6::from_domain(prototype),
                orientation: MarkOrientationDtoV6::from_domain(orientation),
            },
            toniator_domain::PatternOutputRealization::GuidePaths {
                tone_sample_spacing,
                guide_mechanism_id,
                style,
            } => PatternOutputRealizationDtoV6::GuidePaths {
                tone_sample_spacing: *tone_sample_spacing,
                guide_mechanism_id: guide_mechanism_id.0,
                style: *style,
            },
            toniator_domain::PatternOutputRealization::ParametricPaths {
                tone_sample_spacing,
                curve_mechanism_id,
                style,
            } => PatternOutputRealizationDtoV6::ParametricPaths {
                tone_sample_spacing: *tone_sample_spacing,
                curve_mechanism_id: curve_mechanism_id.0,
                style: *style,
            },
            toniator_domain::PatternOutputRealization::CurveMotifPaths {
                tone_sample_spacing,
                site_mechanism_id,
                structure_id,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => PatternOutputRealizationDtoV6::CurveMotifPaths {
                tone_sample_spacing: *tone_sample_spacing,
                site_mechanism_id: site_mechanism_id.0,
                structure_id: structure_id.0,
                style: *style,
                mirror_alternate_rows: *mirror_alternate_rows,
                alternate_row_phase: *alternate_row_phase,
            },
            toniator_domain::PatternOutputRealization::ConnectionPaths {
                selection,
                site_mechanism_id,
                program,
                style,
            } => PatternOutputRealizationDtoV6::ConnectionPaths {
                selection: *selection,
                site_mechanism_id: site_mechanism_id.0,
                program: ConnectionProgramDtoV6::from_domain(program),
                style: *style,
            },
            toniator_domain::PatternOutputRealization::MazeWalls {
                site_mechanism_id,
                program,
                style,
            } => PatternOutputRealizationDtoV6::MazeWalls {
                site_mechanism_id: site_mechanism_id.0,
                program: MazeProgramDtoV6::from_domain(program),
                style: *style,
            },
            toniator_domain::PatternOutputRealization::Regions { source } => {
                PatternOutputRealizationDtoV6::Regions {
                    source: RegionSourceIntentDtoV6::from_domain(source),
                }
            }
        };
        Self {
            id: value.id.0,
            source_filter,
            realization,
        }
    }

    /// Restores one authored output layer and rejects no derived realization state.
    fn into_domain(self) -> toniator_domain::PatternOutputLayer {
        let source_filter = match self.source_filter {
            SiteUseFilterDtoV6::All => toniator_domain::SiteUseFilter::All,
            SiteUseFilterDtoV6::SitesUsedBy { output_layer_id } => {
                toniator_domain::SiteUseFilter::SitesUsedBy {
                    output_layer_id: PatternOutputLayerId(output_layer_id),
                }
            }
            SiteUseFilterDtoV6::SitesUnusedBy { output_layer_id } => {
                toniator_domain::SiteUseFilter::SitesUnusedBy {
                    output_layer_id: PatternOutputLayerId(output_layer_id),
                }
            }
        };
        let realization = match self.realization {
            PatternOutputRealizationDtoV6::CircularMarks { site_mechanism_id } => {
                toniator_domain::PatternOutputRealization::CircularMarks {
                    site_mechanism_id: PatternMechanismId(site_mechanism_id),
                }
            }
            PatternOutputRealizationDtoV6::MarkPrototype {
                site_mechanism_id,
                prototype,
                orientation,
            } => toniator_domain::PatternOutputRealization::MarkPrototype {
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
                prototype: prototype.into_domain(),
                orientation: orientation.into_domain(),
            },
            PatternOutputRealizationDtoV6::GuidePaths {
                tone_sample_spacing,
                guide_mechanism_id,
                style,
            } => toniator_domain::PatternOutputRealization::GuidePaths {
                tone_sample_spacing,
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
                style,
            },
            PatternOutputRealizationDtoV6::ParametricPaths {
                tone_sample_spacing,
                curve_mechanism_id,
                style,
            } => toniator_domain::PatternOutputRealization::ParametricPaths {
                tone_sample_spacing,
                curve_mechanism_id: PatternMechanismId(curve_mechanism_id),
                style,
            },
            PatternOutputRealizationDtoV6::CurveMotifPaths {
                tone_sample_spacing,
                site_mechanism_id,
                structure_id,
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            } => toniator_domain::PatternOutputRealization::CurveMotifPaths {
                tone_sample_spacing,
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
                structure_id: toniator_domain::AuthoredStructureId(structure_id),
                style,
                mirror_alternate_rows,
                alternate_row_phase,
            },
            PatternOutputRealizationDtoV6::ConnectionPaths {
                selection,
                site_mechanism_id,
                program,
                style,
            } => toniator_domain::PatternOutputRealization::ConnectionPaths {
                selection,
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
                program: program.into_domain(),
                style,
            },
            PatternOutputRealizationDtoV6::MazeWalls {
                site_mechanism_id,
                program,
                style,
            } => toniator_domain::PatternOutputRealization::MazeWalls {
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
                program: program.into_domain(),
                style,
            },
            PatternOutputRealizationDtoV6::Regions { source } => {
                toniator_domain::PatternOutputRealization::Regions {
                    source: source.into_domain(),
                }
            }
        };
        toniator_domain::PatternOutputLayer {
            id: PatternOutputLayerId(self.id),
            source_filter,
            realization,
        }
    }
}

impl RegionSourceIntentDtoV6 {
    /// Serializes authored region intent without derived topology.
    fn from_domain(value: &RegionSourceIntent) -> Self {
        match value {
            RegionSourceIntent::VoronoiSites { site_mechanism_id } => Self::VoronoiSites {
                site_mechanism_id: site_mechanism_id.0,
            },
            RegionSourceIntent::GuideFaces {
                guide_mechanism_id,
                dimensions,
            } => Self::GuideFaces {
                guide_mechanism_id: guide_mechanism_id.0,
                dimensions: dimensions.iter().map(|dimension| dimension.0).collect(),
            },
        }
    }

    /// Restores authored region intent without accepting derived cells.
    fn into_domain(self) -> RegionSourceIntent {
        match self {
            Self::VoronoiSites { site_mechanism_id } => RegionSourceIntent::VoronoiSites {
                site_mechanism_id: PatternMechanismId(site_mechanism_id),
            },
            Self::GuideFaces {
                guide_mechanism_id,
                dimensions,
            } => RegionSourceIntent::GuideFaces {
                guide_mechanism_id: PatternMechanismId(guide_mechanism_id),
                dimensions: dimensions.into_iter().map(GuideDimensionId).collect(),
            },
        }
    }
}

impl ConnectionProgramDtoV6 {
    /// Serializes authored program intent without materializing a graph or path result.
    fn from_domain(value: &toniator_domain::ConnectionProgram) -> Self {
        use toniator_domain::ConnectionProgram;
        match value {
            ConnectionProgram::NearestLinks { adjacency } => Self::NearestLinks {
                adjacency: ConnectionAdjacencyIntentDtoV6::from_domain(*adjacency),
            },
            ConnectionProgram::RandomLinks {
                adjacency,
                minimum_degree,
                seed,
            } => Self::RandomLinks {
                adjacency: ConnectionAdjacencyIntentDtoV6::from_domain(*adjacency),
                minimum_degree: *minimum_degree,
                seed: *seed,
            },
            ConnectionProgram::GridSpanningTree {
                adjacency,
                algorithm,
                seed,
            } => Self::GridSpanningTree {
                adjacency: ConnectionAdjacencyIntentDtoV6::from_domain(*adjacency),
                algorithm: GridSpanningTreeAlgorithmDtoV6::from_domain(*algorithm),
                seed: *seed,
            },
        }
    }

    /// Rebuilds authored program intent without accepting derived state from persistent bytes.
    fn into_domain(self) -> toniator_domain::ConnectionProgram {
        use toniator_domain::ConnectionProgram;
        match self {
            Self::NearestLinks { adjacency } => ConnectionProgram::NearestLinks {
                adjacency: adjacency.into_domain(),
            },
            Self::RandomLinks {
                adjacency,
                minimum_degree,
                seed,
            } => ConnectionProgram::RandomLinks {
                adjacency: adjacency.into_domain(),
                minimum_degree,
                seed,
            },
            Self::GridSpanningTree {
                adjacency,
                algorithm,
                seed,
            } => ConnectionProgram::GridSpanningTree {
                adjacency: adjacency.into_domain(),
                algorithm: algorithm.into_domain(),
                seed,
            },
        }
    }
}

impl MazeProgramDtoV6 {
    /// Serializes only recursive-backtracker maze intent and its deterministic seed.
    fn from_domain(value: &MazeProgram) -> Self {
        Self {
            algorithm: GridMazeAlgorithmDtoV6::from_domain(value.algorithm),
            seed: value.seed,
        }
    }

    /// Rebuilds maze intent without accepting any derived arrangement or path state.
    fn into_domain(self) -> MazeProgram {
        MazeProgram {
            algorithm: self.algorithm.into_domain(),
            seed: self.seed,
        }
    }
}

impl ConnectionAdjacencyIntentDtoV6 {
    /// Serializes only finite authored adjacency controls.
    fn from_domain(value: toniator_domain::ConnectionAdjacencyIntent) -> Self {
        Self {
            maximum_degree: value.maximum_degree,
            maximum_distance: value.maximum_distance,
        }
    }
    /// Rebuilds unvalidated authored adjacency controls for the document validation boundary.
    fn into_domain(self) -> toniator_domain::ConnectionAdjacencyIntent {
        toniator_domain::ConnectionAdjacencyIntent {
            maximum_degree: self.maximum_degree,
            maximum_distance: self.maximum_distance,
        }
    }
}

impl GridMazeAlgorithmDtoV6 {
    /// Serializes the fixed maze algorithm contract.
    fn from_domain(value: toniator_domain::GridMazeAlgorithm) -> Self {
        match value {
            toniator_domain::GridMazeAlgorithm::RecursiveBacktracker => Self::RecursiveBacktracker,
        }
    }
    /// Rebuilds the fixed maze algorithm contract.
    fn into_domain(self) -> toniator_domain::GridMazeAlgorithm {
        match self {
            Self::RecursiveBacktracker => toniator_domain::GridMazeAlgorithm::RecursiveBacktracker,
        }
    }
}

impl GridSpanningTreeAlgorithmDtoV6 {
    /// Serializes the fixed spanning-tree algorithm contract.
    fn from_domain(value: toniator_domain::GridSpanningTreeAlgorithm) -> Self {
        match value {
            toniator_domain::GridSpanningTreeAlgorithm::RandomizedPrim => Self::RandomizedPrim,
        }
    }
    /// Rebuilds the fixed spanning-tree algorithm contract.
    fn into_domain(self) -> toniator_domain::GridSpanningTreeAlgorithm {
        match self {
            Self::RandomizedPrim => toniator_domain::GridSpanningTreeAlgorithm::RandomizedPrim,
        }
    }
}

impl ParametricCurveDtoV6 {
    /// Projects analytic parametric intent without serializing derived CurvePath geometry.
    fn from_domain(value: &ParametricCurve) -> Self {
        match value {
            ParametricCurve::Spiral(SpiralCurve {
                shape,
                turns,
                radial_spacing,
                phase_degrees,
                winding,
            }) => Self::Spiral {
                shape: match shape {
                    SpiralShape::Round => SpiralShapeDtoV6::Round,
                    SpiralShape::Square => SpiralShapeDtoV6::Square,
                },
                turns: *turns,
                radial_spacing: *radial_spacing,
                phase_degrees: *phase_degrees,
                winding: match winding {
                    CurveWinding::Clockwise => CurveWindingDtoV6::Clockwise,
                    CurveWinding::CounterClockwise => CurveWindingDtoV6::CounterClockwise,
                },
            },
        }
    }

    /// Rebuilds analytic parametric intent for later authoritative domain validation.
    fn into_domain(self) -> ParametricCurve {
        match self {
            Self::Spiral {
                shape,
                turns,
                radial_spacing,
                phase_degrees,
                winding,
            } => ParametricCurve::Spiral(SpiralCurve {
                shape: match shape {
                    SpiralShapeDtoV6::Round => SpiralShape::Round,
                    SpiralShapeDtoV6::Square => SpiralShape::Square,
                },
                turns,
                radial_spacing,
                phase_degrees,
                winding: match winding {
                    CurveWindingDtoV6::Clockwise => CurveWinding::Clockwise,
                    CurveWindingDtoV6::CounterClockwise => CurveWinding::CounterClockwise,
                },
            }),
        }
    }
}

impl StraightGuideDimensionDtoV6 {
    fn from_domain(value: &StraightGuideDimension) -> Self {
        Self {
            id: value.id.0,
            baseline_angle_degrees: value.baseline_angle_degrees,
            phase: value.phase,
            spacing_multiplier: value.repetition.spacing_multiplier,
        }
    }
    fn into_domain(self) -> StraightGuideDimension {
        StraightGuideDimension {
            id: GuideDimensionId(self.id),
            baseline_angle_degrees: self.baseline_angle_degrees,
            phase: self.phase,
            repetition: StraightGuideRepetition {
                spacing_multiplier: self.spacing_multiplier,
            },
        }
    }
}
impl MarkPrototypeDtoV6 {
    /// Serializes the exact persisted mark variant and its explicit resource reference.
    fn from_domain(value: &MarkPrototype) -> Self {
        match value {
            MarkPrototype::Circle => Self::Circle,
            MarkPrototype::AdaptiveSquare => Self::AdaptiveSquare,
            MarkPrototype::AdaptiveSquareBlueNoise => Self::AdaptiveSquareBlueNoise,
            MarkPrototype::AuthoredClosedShape { structure_id } => Self::AuthoredClosedShape {
                structure_id: structure_id.0,
            },
        }
    }

    /// Restores the exact persisted mark variant without resolving document resources.
    fn into_domain(self) -> MarkPrototype {
        match self {
            Self::Circle => MarkPrototype::Circle,
            Self::AdaptiveSquare => MarkPrototype::AdaptiveSquare,
            Self::AdaptiveSquareBlueNoise => MarkPrototype::AdaptiveSquareBlueNoise,
            Self::AuthoredClosedShape { structure_id } => MarkPrototype::AuthoredClosedShape {
                structure_id: toniator_domain::AuthoredStructureId(structure_id),
            },
        }
    }
}
impl MarkOrientationDtoV6 {
    fn from_domain(value: &MarkOrientation) -> Self {
        match value {
            MarkOrientation::Fixed => Self::Fixed,
            MarkOrientation::GuideTangent { dimension_id } => Self::GuideTangent {
                dimension_id: dimension_id.0,
            },
            MarkOrientation::GuideNormal { dimension_id } => Self::GuideNormal {
                dimension_id: dimension_id.0,
            },
        }
    }
    fn into_domain(self) -> MarkOrientation {
        match self {
            Self::Fixed => MarkOrientation::Fixed,
            Self::GuideTangent { dimension_id } => MarkOrientation::GuideTangent {
                dimension_id: GuideDimensionId(dimension_id),
            },
            Self::GuideNormal { dimension_id } => MarkOrientation::GuideNormal {
                dimension_id: GuideDimensionId(dimension_id),
            },
        }
    }
}
impl LegacyChannelDto {
    /// Projects one retained legacy channel without serializing its derived effective pattern.
    fn from_domain(value: &ChannelState) -> Self {
        Self {
            id: value.id.0,
            pattern_instance: ChannelPatternInstanceDto::from_domain(&value.pattern_instance),
            appearance: AppearanceDto::from_domain(&value.appearance),
            source_mapping: LegacySourceMappingDto::from_domain(value.source_mapping),
            weighting: SourceWeightingDto::from_domain(value.weighting),
        }
    }
    /// Rebuilds one retained legacy channel's authored instance and presentation state.
    fn into_domain(self) -> ChannelState {
        ChannelState {
            id: ChannelId(self.id),
            pattern_instance: self.pattern_instance.into_domain(),
            appearance: self.appearance.into_domain(),
            source_mapping: self.source_mapping.into_domain(),
            weighting: self.weighting.into_domain(),
        }
    }
}
impl ModeledChannelDto {
    /// Projects one modeled channel without serializing its derived effective pattern.
    fn from_domain(value: &ModeledChannelState) -> Self {
        Self {
            role: value.role.into(),
            id: value.id.0,
            pattern_instance: ChannelPatternInstanceDto::from_domain(&value.pattern_instance),
            mapping: SourceMappingDto::from_domain(value.mapping),
            weighting: SourceWeightingDto::from_domain(value.weighting),
            paint: PaintDto::from_domain(&value.paint),
            visible: value.visible,
            opacity: value.opacity,
        }
    }
    /// Rebuilds one modeled channel's authored instance, mapping, paint, and presentation.
    fn into_domain(self) -> ModeledChannelState {
        ModeledChannelState {
            role: self.role.into(),
            id: ChannelId(self.id),
            pattern_instance: self.pattern_instance.into_domain(),
            mapping: self.mapping.into_domain(),
            weighting: self.weighting.into_domain(),
            paint: self.paint.into_domain(),
            visible: self.visible,
            opacity: self.opacity,
        }
    }
}
impl AppearanceDto {
    /// Projects retained legacy appearance values without pattern authority.
    fn from_domain(value: &ChannelAppearance) -> Self {
        Self {
            visible: value.visible,
            color: ColorDto::from_domain(&value.color),
            opacity: value.opacity,
        }
    }
    /// Rebuilds retained legacy appearance values for domain validation.
    fn into_domain(self) -> ChannelAppearance {
        ChannelAppearance {
            visible: self.visible,
            color: self.color.into_domain(),
            opacity: self.opacity,
        }
    }
}
impl ConnectedResponseDeltaDto {
    /// Projects optional additive stroke response intent without materializing effective values.
    fn from_domain(value: &ConnectedGeometryResponseDelta) -> Self {
        Self {
            minimum_thickness_delta: value.minimum_thickness_delta,
            maximum_thickness_delta: value.maximum_thickness_delta,
            bias_delta: value.bias_delta,
        }
    }
    /// Rebuilds optional additive stroke response intent.
    fn into_domain(self) -> ConnectedGeometryResponseDelta {
        ConnectedGeometryResponseDelta {
            minimum_thickness_delta: self.minimum_thickness_delta,
            maximum_thickness_delta: self.maximum_thickness_delta,
            bias_delta: self.bias_delta,
        }
    }
}

impl DocumentPatternSettingsDto {
    /// Projects document-wide layout authority without output response state.
    fn from_domain(value: &DocumentPatternSettings) -> Self {
        Self {
            definition_id: value.definition_id.0,
            density: DensityDto {
                density: value.density.density,
                aspect: value.density.aspect,
            },
            pattern_rotation_degrees: value.pattern_rotation_degrees,
            shape_rotation_degrees: value.shape_rotation_degrees,
        }
    }
    /// Rebuilds document-wide layout authority for complete validation.
    fn into_domain(self) -> DocumentPatternSettings {
        DocumentPatternSettings {
            definition_id: PatternDefinitionId(self.definition_id),
            density: DensityMetric2D {
                density: self.density.density,
                aspect: self.density.aspect,
            },
            pattern_rotation_degrees: self.pattern_rotation_degrees,
            shape_rotation_degrees: self.shape_rotation_degrees,
        }
    }
}
impl ChannelPatternInstanceDto {
    /// Projects optional replacement and additive intent without resolving inherited values.
    fn from_domain(value: &ChannelPatternInstance) -> Self {
        Self {
            definition_override: value.definition_override.map(|id| id.0),
            layout_delta: LayoutDeltaDto::from_domain(&value.layout_delta),
            shape_rotation_delta_degrees: value.shape_rotation_delta_degrees,
            output_response_deltas: value
                .output_response_deltas
                .iter()
                .map(|entry| PatternOutputResponseDeltaDtoV6 {
                    output_layer_id: entry.output_layer_id.0,
                    delta: ChannelGeometryResponseDeltaDto::from_domain(&entry.delta),
                })
                .collect(),
        }
    }
    /// Rebuilds optional replacement and additive intent without materializing inheritance.
    fn into_domain(self) -> ChannelPatternInstance {
        ChannelPatternInstance {
            definition_override: self.definition_override.map(PatternDefinitionId),
            layout_delta: self.layout_delta.into_domain(),
            shape_rotation_delta_degrees: self.shape_rotation_delta_degrees,
            output_response_deltas: self
                .output_response_deltas
                .into_iter()
                .map(|entry| PatternOutputResponseDelta {
                    output_layer_id: PatternOutputLayerId(entry.output_layer_id),
                    delta: entry.delta.into_domain(),
                })
                .collect(),
        }
    }
}
impl LayoutDeltaDto {
    /// Projects typed density and rotation deltas plus retained absolute translation.
    fn from_domain(value: &ChannelPatternLayoutDelta) -> Self {
        Self {
            density: value.density.as_ref().map(DensityDeltaDto::from_domain),
            rotation_degrees: value.rotation_degrees,
            translation_x: value.translation_x,
            translation_y: value.translation_y,
        }
    }
    /// Rebuilds typed density and rotation deltas plus retained absolute translation.
    fn into_domain(self) -> ChannelPatternLayoutDelta {
        ChannelPatternLayoutDelta {
            density: self.density.map(DensityDeltaDto::into_domain),
            rotation_degrees: self.rotation_degrees,
            translation_x: self.translation_x,
            translation_y: self.translation_y,
        }
    }
}
impl DensityDeltaDto {
    /// Projects both optional-authority density/aspect deltas exactly.
    fn from_domain(value: &DensityMetricDelta2D) -> Self {
        Self {
            density_delta: value.density_delta,
            aspect_delta: value.aspect_delta,
        }
    }
    /// Rebuilds both density/aspect deltas for later effective validation.
    fn into_domain(self) -> DensityMetricDelta2D {
        DensityMetricDelta2D {
            density_delta: self.density_delta,
            aspect_delta: self.aspect_delta,
        }
    }
}
impl MarkResponseDeltaDto {
    /// Projects independently optional mark-response field deltas exactly.
    fn from_domain(value: &MarkGeometryResponseDelta) -> Self {
        Self {
            minimum_fill_delta: value.minimum_fill_delta,
            maximum_fill_delta: value.maximum_fill_delta,
        }
    }
    /// Rebuilds independently optional mark-response field deltas for later effective validation.
    fn into_domain(self) -> MarkGeometryResponseDelta {
        MarkGeometryResponseDelta {
            minimum_fill_delta: self.minimum_fill_delta,
            maximum_fill_delta: self.maximum_fill_delta,
        }
    }
}
impl LegacySourceMappingDto {
    fn from_domain(value: ChannelSourceMapping) -> Self {
        Self {
            component: value.component.into(),
            placement: value.placement.into(),
        }
    }
    fn into_domain(self) -> ChannelSourceMapping {
        ChannelSourceMapping {
            component: self.component.into(),
            placement: self.placement.into(),
        }
    }
}
impl SourceMappingDto {
    /// Projects concrete source mapping and all source-response controls into current JSON.
    fn from_domain(value: SourceMapping) -> Self {
        Self {
            component: value.component.into(),
            placement: value.placement.into(),
            inverted: value.inverted,
            gain: value.gain,
            bias: value.bias,
            tone: SourceToneDto::from_domain(value.tone),
        }
    }
    /// Rebuilds concrete source mapping state for domain validation at load time.
    fn into_domain(self) -> SourceMapping {
        SourceMapping {
            component: self.component.into(),
            placement: self.placement.into(),
            inverted: self.inverted,
            gain: self.gain,
            bias: self.bias,
            tone: self.tone.into_domain(),
        }
    }
}
impl SourceWeightingDto {
    /// Projects independent channel-owned weighting source and response state.
    fn from_domain(value: SourceWeighting) -> Self {
        Self {
            mapping: SourceMappingDto::from_domain(value.mapping),
            strength: value.strength,
            response: ArtworkWeightResponseDtoV6::from_domain(&value.response),
        }
    }

    /// Restores independent channel-owned weighting without consulting recipe state.
    fn into_domain(self) -> SourceWeighting {
        SourceWeighting {
            mapping: self.mapping.into_domain(),
            strength: self.strength,
            response: self.response.into_domain(),
        }
    }
}
impl SourceToneDto {
    /// Projects concrete source-response controls into current document JSON.
    fn from_domain(value: SourceTone) -> Self {
        Self {
            black_point: value.black_point,
            white_point: value.white_point,
            gamma: value.gamma,
            contrast: value.contrast,
            cutoff: value.cutoff,
        }
    }

    /// Rebuilds source-response controls for domain validation at the load boundary.
    fn into_domain(self) -> SourceTone {
        SourceTone {
            black_point: self.black_point,
            white_point: self.white_point,
            gamma: self.gamma,
            contrast: self.contrast,
            cutoff: self.cutoff,
        }
    }
}
impl ColorDto {
    fn from_domain(value: &ColorValue) -> Self {
        Self {
            red: value.red,
            green: value.green,
            blue: value.blue,
            alpha: value.alpha,
        }
    }
    fn into_domain(self) -> ColorValue {
        ColorValue {
            red: self.red,
            green: self.green,
            blue: self.blue,
            alpha: self.alpha,
        }
    }
}
impl PaintDto {
    fn from_domain(value: &ChannelPaint) -> Self {
        match value {
            ChannelPaint::Solid(color) => Self::Solid {
                color: ColorDto::from_domain(color),
            },
            ChannelPaint::SampledSource => Self::SampledSource,
        }
    }
    fn into_domain(self) -> ChannelPaint {
        match self {
            Self::Solid { color } => ChannelPaint::Solid(color.into_domain()),
            Self::SampledSource => ChannelPaint::SampledSource,
        }
    }
}

#[cfg(test)]
mod stage20p_tests {
    use super::*;

    /// Proves v7 persists only keyed guide-face authoring intent and no derived arrangement state.
    #[test]
    fn guide_face_source_round_trips_without_derived_regions() {
        let source = RegionSourceIntent::GuideFaces {
            guide_mechanism_id: PatternMechanismId(41),
            dimensions: vec![GuideDimensionId(5), GuideDimensionId(9)],
        };
        let dto = RegionSourceIntentDtoV6::from_domain(&source);
        assert!(matches!(&dto, RegionSourceIntentDtoV6::GuideFaces { .. }));
        assert_eq!(dto.into_domain(), source);
    }
}

#[cfg(test)]
mod stage20r_tests {
    use super::*;
    use toniator_domain::{ConnectionAdjacencyIntent, ConnectionProgram};

    /// Proves schema-v7 output records persist both reference-filter variants and stable IDs.
    #[test]
    fn output_filters_round_trip_as_authored_state() {
        for source_filter in [
            toniator_domain::SiteUseFilter::SitesUsedBy {
                output_layer_id: PatternOutputLayerId(7),
            },
            toniator_domain::SiteUseFilter::SitesUnusedBy {
                output_layer_id: PatternOutputLayerId(7),
            },
        ] {
            let layer = toniator_domain::PatternOutputLayer::new(
                PatternOutputLayerId(9),
                source_filter,
                toniator_domain::PatternOutputRealization::CircularMarks {
                    site_mechanism_id: PatternMechanismId(4),
                },
            );
            let dto = PatternOutputLayerDtoV6::from_domain(&layer);
            let json = serde_json::to_string(&dto).expect("output DTO serializes");
            assert!(json.contains("source_filter"));
            let decoded: PatternOutputLayerDtoV6 =
                serde_json::from_str(&json).expect("output DTO decodes");
            assert_eq!(decoded.into_domain(), layer);
        }
    }

    /// Proves current schema records reject an omitted filter instead of silently adapting it to All.
    #[test]
    fn output_record_rejects_missing_filter() {
        let malformed = r#"{
            "id": 9,
            "realization": {"kind":"circular_marks","site_mechanism_id":4}
        }"#;
        assert!(serde_json::from_str::<PatternOutputLayerDtoV6>(malformed).is_err());
    }

    /// Proves preset-v4 filter references remain ID-free recipe-local indices.
    #[test]
    fn preset_filter_reference_round_trips_without_document_ids() {
        let setting = PatternOutputSettingsRecipe {
            source_filter: SiteUseFilterRecipe::SitesUnusedBy { output_index: 0 },
            response: PatternGeometryResponse::Marks(MarkGeometryResponse {
                minimum_fill: 0.0,
                maximum_fill: 1.0,
            }),
        };
        let dto = PatternOutputSettingsRecipeDtoV3 {
            source_filter: SiteUseFilterRecipeDtoV3::SitesUnusedBy { output_index: 0 },
            response: PatternGeometryResponseDto::from_domain(&setting.response),
        };
        let json = serde_json::to_string(&dto).expect("preset output setting serializes");
        assert!(json.contains("output_index"));
        assert!(!json.contains("output_layer_id"));
    }

    /// Proves preset-v4 persists one family plus ordered heterogeneous realizations and local filters.
    #[test]
    fn ordered_composite_preset_round_trips_deterministically() {
        let record = PresetRecord {
            saved_calibration: None,
            metadata: PresetMetadata {
                id: "stage-20r-ordered".into(),
                name: "Stage 20R ordered".into(),
                category: "tests".into(),
                description: "ID-free ordered composite".into(),
                thumbnail: None,
            },
            recipe: PatternDefinitionRecipe {
                structure: PatternStructureRecipe::OrderedOutputs {
                    definition: Box::new(PatternStructureRecipe::StraightGrid(
                        PatternDefinitionDraft {
                            name: "ordered composite".into(),
                            coverage: CoveragePolicy {
                                guard_steps: 1,
                                additional_margin: 0.0,
                            },
                        },
                    )),
                    outputs: vec![
                        PatternOutputRealizationRecipe::Marks,
                        PatternOutputRealizationRecipe::ConnectionPaths {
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
                            minimum_fill: 0.1,
                            maximum_fill: 0.8,
                        }),
                    },
                    PatternOutputSettingsRecipe {
                        source_filter: SiteUseFilterRecipe::All,
                        response: PatternGeometryResponse::Connected(ConnectedGeometryResponse {
                            minimum_thickness: 0.05,
                            maximum_thickness: 0.2,
                            bias: 0.0,
                        }),
                    },
                ],
            },
        };
        toniator_domain::validate_preset_record(&record).expect("ordered preset validates");
        let first = serde_json::to_vec_pretty(&PresetEnvelopeDto::from_domain(&record))
            .expect("ordered preset serializes");
        let envelope: PresetEnvelopeDto =
            serde_json::from_slice(&first).expect("ordered preset parses");
        let decoded = envelope.into_domain().expect("ordered preset decodes");
        toniator_domain::validate_preset_record(&decoded).expect("decoded preset validates");
        assert_eq!(decoded, record);
        assert_eq!(
            serde_json::to_vec_pretty(&PresetEnvelopeDto::from_domain(&decoded))
                .expect("decoded preset reserializes"),
            first
        );
        let text = String::from_utf8(first).expect("preset JSON is UTF-8");
        assert!(text.contains("ordered_outputs"));
        assert!(text.contains("output_index"));
        assert!(!text.contains("output_layer_id"));
    }
}

#[cfg(test)]
mod source_weighting_persistence_tests {
    use super::*;

    /// Proves standalone pattern modulation persists only the weighted selector.
    #[test]
    fn default_mapping_round_trips_through_current_dto() {
        let modulation = SiteDensityModulation::ArtworkWeighted;
        let dto = SiteDensityModulationDtoV6::from_domain(&modulation);
        let json = serde_json::to_string(&dto).expect("default mapping serializes");
        assert_eq!(json, "{\"kind\":\"artwork_weighted\"}");
        assert!(!json.contains("mapping"));
        assert!(!json.contains("strength"));
        assert!(!json.contains("response"));
        let decoded = serde_json::from_str::<SiteDensityModulationDtoV6>(&json)
            .expect("default mapping parses")
            .into_domain();
        assert_eq!(decoded, modulation);
    }

    /// Round-trips every authored tonal value through the current source-mapping DTO.
    ///
    /// # Panics
    /// Panics if serialization drops, defaults, or changes any source-response field.
    #[test]
    fn gate2_source_tone_round_trips_current_mapping() {
        let mapping = SourceMapping {
            tone: toniator_domain::SourceTone {
                black_point: 0.15,
                white_point: 0.9,
                gamma: 1.7,
                contrast: 1.2,
                cutoff: 0.3,
            },
            ..SourceMapping::canonical(SourceMappingComponent::Cyan)
        };
        let json = serde_json::to_string(&SourceMappingDto::from_domain(mapping)).unwrap();
        let decoded: SourceMappingDto = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.into_domain(), mapping);
    }

    /// Round-trips independent weighting mapping, tone, strength, and curve through current JSON.
    #[test]
    fn channel_weighting_round_trips_complete_response() {
        let weighting = SourceWeighting {
            mapping: SourceMapping {
                component: SourceMappingComponent::Green,
                placement: SourcePlacement::StretchToCanvas,
                inverted: true,
                gain: 0.8,
                bias: -0.1,
                tone: SourceTone {
                    black_point: 0.1,
                    white_point: 0.9,
                    gamma: 1.3,
                    contrast: 1.2,
                    cutoff: 0.25,
                },
            },
            strength: 0.7,
            response: ArtworkWeightResponse::Smoothstep,
        };
        let json = serde_json::to_string(&SourceWeightingDto::from_domain(weighting))
            .expect("weighting serializes");
        assert!(json.contains("\"component\":\"green\""));
        assert!(json.contains("\"strength\":0.7"));
        let decoded = serde_json::from_str::<SourceWeightingDto>(&json)
            .expect("weighting parses")
            .into_domain();
        assert_eq!(decoded, weighting);
    }

    /// Proves the shared project/document-Preset configuration retains channel weighting.
    #[test]
    fn shared_document_configuration_round_trips_channel_weighting() {
        let document = Document::new_default_document(
            CanvasSpec {
                width: 32.0,
                height: 32.0,
            },
            SourceReference::Unassigned,
        )
        .unwrap()
        .apply_command(&toniator_domain::DocumentCommand::SetSourceWeightingField {
            channel_id: ChannelId(1),
            edit: toniator_domain::SourceWeightingFieldEdit::Component(
                SourceMappingComponent::Green,
            ),
        })
        .unwrap()
        .0;
        let dto = DocumentConfigurationDtoV12::from_domain(&document).unwrap();
        let json = serde_json::to_string(&dto).unwrap();
        assert!(json.contains("\"weighting\""));
        let restored = serde_json::from_str::<DocumentConfigurationDtoV12>(&json)
            .unwrap()
            .into_domain_configuration(&document)
            .unwrap();
        assert_eq!(restored, DocumentConfiguration::capture(&document));
    }

    /// Round-trips the new scatter algorithm and independent Lloyd controls in current schema.
    ///
    /// # Panics
    /// Panics if current persistence drops jitter, enablement, weighting, or iteration values.
    #[test]
    fn scatter_algorithm_and_lloyd_controls_round_trip() {
        let character = RandomSiteCharacter::Stratified { jitter: 0.73 };
        let character_json =
            serde_json::to_string(&RandomSiteCharacterDtoV6::from_domain(&character)).unwrap();
        assert!(character_json.contains("stratified"));
        assert_eq!(
            serde_json::from_str::<RandomSiteCharacterDtoV6>(&character_json)
                .unwrap()
                .into_domain(),
            character
        );

        let refinement = toniator_domain::RandomSiteRefinement {
            enabled: true,
            density_weighted: true,
            iterations: 7,
        };
        let refinement_json =
            serde_json::to_string(&RandomSiteRefinementDtoV6::from_domain(&refinement)).unwrap();
        assert!(refinement_json.contains("\"density_weighted\":true"));
        assert_eq!(
            serde_json::from_str::<RandomSiteRefinementDtoV6>(&refinement_json)
                .unwrap()
                .into_domain(),
            refinement
        );
    }
}
