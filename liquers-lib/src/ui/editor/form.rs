//! [`StoredForm`]: whether a query editor writes a query or a pipeline (design
//! `editor-query-form`).

use liquers_core::error::Error;
use serde::{Deserialize, Serialize};

/// The limit of [`StoredForm::Auto`] when none is given: characters of the encoded query.
pub const DEFAULT_MAX_QUERY_LENGTH: usize = 80;

/// The form a query editor writes its value in (AC-1 to AC-5).
///
/// - `Keep`: the form the value was loaded in (a query stays a query, a pipeline a pipeline).
/// - `Pipeline`: always a pipeline.
/// - `Auto`: a query when the value has a query form of at most `max_length` characters, else a
///   pipeline.
///
/// A pipeline is written without source positions and with scalars typed by their command
/// arguments (AC-11). Only [`super::EditorKind::Query`] editors are affected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredForm {
    #[default]
    Keep,
    Pipeline,
    Auto {
        max_length: usize,
    },
}

impl StoredForm {
    /// The form names the commands take.
    pub const NAMES: [&'static str; 3] = ["keep", "pipeline", "auto"];

    /// The form from a command's `query_form` and `max_query_length` arguments (AC-8): an empty
    /// form is `keep`; `max_length` is used by `auto` only and must be at least 1.
    pub fn parse(form: &str, max_length: i64) -> Result<StoredForm, Error> {
        match form.trim() {
            "" | "keep" => Ok(StoredForm::Keep),
            "pipeline" => Ok(StoredForm::Pipeline),
            "auto" => match usize::try_from(max_length) {
                Ok(max_length) if max_length >= 1 => Ok(StoredForm::Auto { max_length }),
                Ok(_) | Err(_) => Err(Error::general_error(format!(
                    "the query length limit must be at least 1, not {max_length}"
                ))),
            },
            other => Err(Error::general_error(format!(
                "unknown query form '{other}': expected keep, pipeline or auto"
            ))),
        }
    }

    /// The form's name: `keep`, `pipeline` or `auto`.
    pub fn as_str(self) -> &'static str {
        match self {
            StoredForm::Keep => "keep",
            StoredForm::Pipeline => "pipeline",
            StoredForm::Auto { .. } => "auto",
        }
    }

    /// The form named `name` (as [`Self::as_str`]), keeping the limit of `self` for `auto`.
    pub fn with_name(self, name: &str) -> Option<StoredForm> {
        match name {
            "keep" => Some(StoredForm::Keep),
            "pipeline" => Some(StoredForm::Pipeline),
            "auto" => Some(StoredForm::Auto {
                max_length: self.max_length(),
            }),
            _ => None,
        }
    }

    /// The limit of `auto`, or the default for the other forms.
    pub fn max_length(self) -> usize {
        match self {
            StoredForm::Auto { max_length } => max_length,
            StoredForm::Keep | StoredForm::Pipeline => DEFAULT_MAX_QUERY_LENGTH,
        }
    }

    /// Whether the working copy is held as a pipeline, so no edit is refused for leaving the
    /// value without a query form (AC-5).
    pub fn edits_a_pipeline(self) -> bool {
        match self {
            StoredForm::Keep => false,
            StoredForm::Pipeline | StoredForm::Auto { .. } => true,
        }
    }
}
