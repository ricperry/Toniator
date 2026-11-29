//! Document-wide RGB separation intent, independent of channels, timeline and authored SVG plates.
use super::ValidationError;
use serde::{Deserialize, Serialize};

/// Chooses the neutral taper alone or an adjustable contribution from colored shadows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmykBlackGenerationMode {
    NeutralOnly,
    #[default]
    ColoredShadows,
}

/// Stores one document's RGB-only black generation; authored process coverage bypasses it.
///
/// The default preserves the established full normalized separation. Amount interpolates from
/// neutral-only K to the existing maximum K; it never removes neutral black or modifies alpha.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CmykBlackGeneration {
    pub mode: CmykBlackGenerationMode,
    pub colored_shadow_amount: f64,
}
impl Default for CmykBlackGeneration {
    /// Preserves the established RGB separation for new and missing-setting documents.
    fn default() -> Self {
        Self {
            mode: CmykBlackGenerationMode::ColoredShadows,
            colored_shadow_amount: 1.0,
        }
    }
}
impl CmykBlackGeneration {
    /// Validates persisted/user intent before it enters history or source sampling.
    /// # Errors
    /// Rejects nonfinite amounts or values outside the closed unit interval.
    pub fn validate(self) -> Result<(), ValidationError> {
        if self.colored_shadow_amount.is_finite()
            && (0.0..=1.0).contains(&self.colored_shadow_amount)
        {
            Ok(())
        } else {
            Err(ValidationError::new(
                "cmyk.black_generation.amount",
                "colored-shadow black amount must be finite and between zero and one",
            ))
        }
    }
    /// Returns the effective interpolation amount while preserving the inactive stored slider.
    pub fn effective_amount(self) -> f64 {
        match self.mode {
            CmykBlackGenerationMode::NeutralOnly => 0.0,
            CmykBlackGenerationMode::ColoredShadows => self.colored_shadow_amount,
        }
    }
    /// Returns exact cache identity without giving floating-point values an Eq interpretation.
    pub fn cache_key(self) -> (u8, u64) {
        (
            match self.mode {
                CmykBlackGenerationMode::NeutralOnly => 0,
                CmykBlackGenerationMode::ColoredShadows => 1,
            },
            self.colored_shadow_amount.to_bits(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CanvasSpec, Document, DocumentCommand, DocumentConfiguration, DocumentHistory,
        DocumentSession, InvalidationLevel, SourceReference,
    };

    /// Proves document-level changes route before channel dispatch and support exact undo/redo.
    /// # Panics
    /// Panics if validated settings route to channel zero, lose persistence intent or stale guards.
    #[test]
    fn cmyk_black_generation_history_configuration_and_validation() {
        let document = Document::new_default_document(
            CanvasSpec {
                width: 100.0,
                height: 100.0,
            },
            SourceReference::Unassigned,
        )
        .unwrap();
        let channels = document.channel_ids();
        let mut history = DocumentHistory::new(DocumentSession::new(document.clone()).unwrap());
        let settings = CmykBlackGeneration {
            mode: CmykBlackGenerationMode::NeutralOnly,
            colored_shadow_amount: 0.35,
        };
        let command = DocumentCommand::SetCmykBlackGeneration {
            base: CmykBlackGeneration::default(),
            settings,
        };
        let result = history.apply(&command).unwrap();
        assert_eq!(result.invalidation, Some(InvalidationLevel::Source));
        assert_eq!(result.affected_channels, channels);
        assert_eq!(history.document().cmyk_black_generation(), settings);
        assert!(history.apply(&command).is_err());
        let configuration = DocumentConfiguration::capture(history.document());
        assert_eq!(
            configuration
                .bind(&document)
                .unwrap()
                .cmyk_black_generation(),
            settings
        );
        history.undo().unwrap().unwrap();
        assert_eq!(history.document(), &document);
        history.redo().unwrap().unwrap();
        assert_eq!(history.document().cmyk_black_generation(), settings);
        for amount in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            let invalid = DocumentCommand::SetCmykBlackGeneration {
                base: settings,
                settings: CmykBlackGeneration {
                    colored_shadow_amount: amount,
                    ..settings
                },
            };
            assert!(history.apply(&invalid).is_err());
            assert_eq!(history.document().cmyk_black_generation(), settings);
        }
        let default = CmykBlackGeneration::default();
        history
            .apply(&DocumentCommand::SetCmykBlackGeneration {
                base: settings,
                settings: default,
            })
            .unwrap();
        assert_eq!(history.document().cmyk_black_generation(), default);
        history.undo().unwrap().unwrap();
        assert_eq!(history.document().cmyk_black_generation(), settings);
        let mut draft = DocumentHistory::new_draft(&history);
        draft
            .apply(&DocumentCommand::SetCmykBlackGeneration {
                base: settings,
                settings: default,
            })
            .unwrap();
        let result = history.squash_draft(&draft).unwrap();
        assert_eq!(result.invalidation, Some(InvalidationLevel::Source));
        assert_eq!(result.affected_channels, channels);
        assert_eq!(history.document().cmyk_black_generation(), default);
        history.undo().unwrap().unwrap();
        assert_eq!(history.document().cmyk_black_generation(), settings);
    }
}
