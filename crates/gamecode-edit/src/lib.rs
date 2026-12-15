//! Pure exact/fuzzy text editing and display-diff generation for `gc`.

mod diff;
mod edits;
mod normalize;
mod types;

pub use diff::{generate_edit_diff, intra_line_diff};
pub use edits::{apply_edits_to_normalized_content, preview_edits};
pub use normalize::{apply_replacements_to_original, normalize_for_fuzzy_match, normalize_to_lf};
pub use types::{
    DiffSpan, DisplayDiff, DisplayLine, EditError, EditOutcome, Replacement, TextEdit,
};

pub const DIFF_CONTEXT_LINES: usize = 4;
pub const DIFF_WINDOW_MARGIN_LINES: usize = 32;
