//! Streaming unified-diff parser: added-line scanning over `git diff -p -U0` with bounded memory.
// stub until Track C (C1)
#![allow(dead_code)]

use std::io::BufRead;

use akort_proto::v1;

/// Parses one patch stream, calling `on_added(path, bytes)` for added bytes only and `on_entry` per `diff --git` section.
pub(crate) fn scan_patch<R: BufRead>(
    _reader: R,
    _max_rule_match_bytes: usize,
    _on_added: &mut dyn FnMut(&str, &[u8]),
    _on_entry: &mut dyn FnMut(v1::VerificationEntry),
) -> Result<(), v1::VerificationEntryStatus> {
    Err(v1::VerificationEntryStatus::DiffUnavailable)
}
