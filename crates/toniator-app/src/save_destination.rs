//! Exact-basename portal grants and ordinary adjusted-path overwrite authorization.
use gtk::glib;
use std::path::{Path, PathBuf};

/// Checks the destination GTK did not present when a native basename gains an extension.
/// A destination selected unchanged keeps GTK's existing overwrite authorization.
fn needs_adjusted_confirmation(chosen: &Path, actual: &Path) -> bool {
    chosen != actual && std::fs::symlink_metadata(actual).is_ok()
}

/// Obtains a grant for the exact final basename, then confirms any native-only adjusted collision.
/// Caller lifecycle/epoch checks run after this entire asynchronous choice, before writing.
/// Preset workflows with their own fingerprint/overwrite policy use the shared chooser directly.
/// # Errors
/// Returns GTK chooser/dismissal errors; Cancel never authorizes a write or edits existing bytes.
pub(super) async fn choose(
    dialog: &gtk::FileDialog,
    window: &gtk::Window,
    normalize: impl Fn(PathBuf) -> PathBuf,
) -> Result<Option<PathBuf>, glib::Error> {
    let Some((chosen, actual)) = creatiator::choose_save_path(dialog, window, normalize).await?
    else {
        return Ok(None);
    };
    if needs_adjusted_confirmation(&chosen, &actual) {
        let alert = gtk::AlertDialog::builder()
            .modal(true)
            .message("Replace existing file?")
            .detail(format!(
                "{} already exists. Replace it with this output?",
                actual.display()
            ))
            .buttons(["Cancel", "Replace"])
            .cancel_button(0)
            .default_button(0)
            .build();
        if alert.choose_future(Some(window)).await? != 1 {
            return Ok(None);
        }
    }
    Ok(Some(actual))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Requires explicit replacement for an existing adjusted basename and preserves prior bytes.
    /// Exact chooser destinations retain their existing GTK confirmation, avoiding a duplicate prompt.
    /// # Panics
    /// Panics if an adjusted existing output can bypass replacement authorization.
    #[test]
    fn adjusted_existing_destination_needs_its_own_authorization() {
        let root = std::env::temp_dir().join(format!("toniator-save-grant-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let chosen = root.join("existing");
        let actual = root.join("existing.toniator");
        std::fs::write(&actual, b"prior artwork").unwrap();
        assert!(needs_adjusted_confirmation(&chosen, &actual));
        assert!(!needs_adjusted_confirmation(&actual, &actual));
        assert!(!needs_adjusted_confirmation(
            &chosen,
            &root.join("new.toniator")
        ));
        assert_eq!(std::fs::read(&actual).unwrap(), b"prior artwork");
        std::fs::remove_file(&actual).unwrap();
        std::fs::remove_dir(&root).unwrap();
    }
}
