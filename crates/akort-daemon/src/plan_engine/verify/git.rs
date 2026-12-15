//! Pinned `git diff --raw` / `-p` invocations for one verify attempt, under an address-space limit.
// stub until Track C (C2)
#![allow(dead_code)]

use std::path::Path;

use akort_proto::v1;

use super::VerifyConfig;

/// Runs both diff streams for `base..head` in `repo` and pairs raw records with patch sections.
pub(crate) fn diff_entries(
    _repo: &Path,
    _base: &str,
    _head: &str,
    _config: &VerifyConfig,
    _on_entry: &mut dyn FnMut(v1::VerificationEntry),
) -> Result<(), v1::VerificationEntryStatus> {
    Err(v1::VerificationEntryStatus::DiffUnavailable)
}
