//! Current projects and reusable Presets preserve document-wide black-generation intent.
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};
use toniator_domain::*;
use toniator_io::{EmbeddedSource, EmbeddedSourceFormat, SourceBundle, load, save};
use toniator_io::{
    capture_document_preset_destination, load_document_preset, save_document_preset,
};

/// Builds a current source-backed document and process-owned temporary destination.
/// # Panics
/// Panics if a valid small document/source or its temporary directory cannot be created.
fn fixture() -> (Document, SourceBundle, PathBuf) {
    let id = SourceReferenceId::new("black-generation").unwrap();
    let document = Document::new_default_document(
        CanvasSpec {
            width: 8.0,
            height: 8.0,
        },
        SourceReference::Assigned(id.clone()),
    )
    .unwrap();
    let source=EmbeddedSource::new(id,EmbeddedSourceFormat::Svg,br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#102040"/></svg>"##.to_vec(),Some("source.svg".into())).unwrap();
    let directory = std::env::temp_dir().join(format!(
        "toniator-cmyk-black-generation-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).unwrap();
    (document, SourceBundle::new([source]).unwrap(), directory)
}

/// Rewrites only current JSON for a missing-field or invalid-numeric admission witness.
/// # Panics
/// Panics if process-owned test archives cannot be read or written.
fn rewrite(
    source: &std::path::Path,
    target: &std::path::Path,
    mutate: impl FnOnce(&mut serde_json::Value),
) {
    let mut archive = zip::ZipArchive::new(fs::File::open(source).unwrap()).unwrap();
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).unwrap();
        let mut data = Vec::new();
        file.read_to_end(&mut data).unwrap();
        entries.push((file.name().to_owned(), data));
    }
    let entry = entries
        .iter_mut()
        .find(|(name, _)| name == "document.json")
        .unwrap();
    let mut json = serde_json::from_slice(&entry.1).unwrap();
    mutate(&mut json);
    entry.1 = serde_json::to_vec(&json).unwrap();
    let mut writer = zip::ZipWriter::new(fs::File::create(target).unwrap());
    for (name, data) in entries {
        writer
            .start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.finish().unwrap();
}

/// Proves current optional-setting defaults, exact save/reopen, Preset reuse and numeric rejection.
/// # Panics
/// Panics if shared configuration loses the setting or missing values alter established output.
#[test]
fn black_generation_project_preset_and_missing_setting_round_trip() {
    let (base, sources, directory) = fixture();
    let settings = CmykBlackGeneration {
        mode: CmykBlackGenerationMode::NeutralOnly,
        colored_shadow_amount: 0.35,
    };
    let document = base.clone().with_cmyk_black_generation(settings).unwrap();
    let project = directory.join("source.toniator");
    save(&project, &document, &sources).unwrap();
    assert_eq!(load(&project).unwrap().document(), &document);
    let missing = directory.join("missing.toniator");
    rewrite(&project, &missing, |json| {
        json["document"]
            .as_object_mut()
            .unwrap()
            .remove("cmyk_black_generation");
    });
    assert_eq!(load(&missing).unwrap().document(), &base);
    let invalid = directory.join("invalid.toniator");
    rewrite(&project, &invalid, |json| {
        json["document"]["cmyk_black_generation"]["colored_shadow_amount"] = serde_json::json!(1.5);
    });
    assert!(load(&invalid).is_err());
    let preset = directory.join("policy.toniator-preset");
    let guard = capture_document_preset_destination(&preset).unwrap();
    let configuration = DocumentConfiguration::capture(&document);
    save_document_preset(&preset, &configuration, &guard).unwrap();
    let restored = load_document_preset(&preset, &base).unwrap();
    assert_eq!(restored, configuration);
    assert_eq!(
        restored.bind(&base).unwrap().cmyk_black_generation(),
        settings
    );
}
