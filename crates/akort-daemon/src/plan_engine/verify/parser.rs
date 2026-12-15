//! Streaming unified-diff parser: added-line scanning over `git diff -p -U0` with bounded memory.
#![allow(dead_code)]

use std::io::{BufRead, ErrorKind};

use akort_proto::v1;

use super::DiffCounts;

type Status = v1::VerificationEntryStatus;
type PathPair = (Vec<u8>, Vec<u8>);

const SCRATCH_BYTES: usize = 64 * 1024;
const MAX_OVERLAP_BYTES: usize = SCRATCH_BYTES / 2;
const ZERO_MODE: &str = "000000";
const PRIVATE_KEY_LABEL_MAX: usize = 32;
/// Longest literal rule match (`-----BEGIN ` + 32-byte label + `PRIVATE KEY`).
const LONGEST_RULE_BYTES: usize = 11 + PRIVATE_KEY_LABEL_MAX + 11;

/// Parses one `git diff -p` stream (`a/`/`b/` prefixes pinned) with heap bounded by one 64 KiB scratch buffer.
///
/// Contract for callers:
/// - `on_entry(src, entry)` fires exactly once per `diff --git` section, in stream order, after the
///   section ends. `src` is the unquoted `a/` header path (prefix stripped); `entry.path` is the unquoted
///   `b/` path. A raw `T` record yields two sections (D then A on the same path). `change_kind` is one of
///   `A`/`D`/`M`/`R`/`C`; a mode the stream never states is `""`, an absent side is `000000`.
///   Status is `FAILED` with reason `secret:<rule>`/`conflict_marker` on a scanner hit, else
///   `METADATA_CHANGED` with reason `binary`/`submodule`/`symlink`/`mode`, else `PASSED`.
/// - `on_added(dst, bytes)` receives added hunk lines only, without the leading `+` and with the line's
///   `\n` as streamed (`\ No newline` markers are not forwarded), possibly in several chunks per line.
///   Concatenating all calls for a path yields its added lines, each `\n`-terminated.
/// - Garbage, truncated lines/hunks, counts that disagree with the hunk header, inconsistent paths,
///   non-UTF-8 paths or a header line over 64 KiB return `Err(DiffUnavailable)`. An `Err` from
///   `on_entry` stops parsing and is returned as is. Any `Err` invalidates entries already emitted.
/// - `max_rule_match_bytes` is clamped to `[54, 32 KiB]` so the scratch buffer bounds the overlap.
pub(crate) fn scan_patch<R: BufRead>(
    mut reader: R,
    max_rule_match_bytes: usize,
    on_added: &mut dyn FnMut(&str, &[u8]),
    on_entry: &mut dyn FnMut(&str, v1::VerificationEntry) -> Result<(), Status>,
) -> Result<DiffCounts, Status> {
    let mut parser = Parser {
        scratch: Vec::with_capacity(SCRATCH_BYTES),
        scanner: Scanner::new(max_rule_match_bytes.clamp(LONGEST_RULE_BYTES, MAX_OVERLAP_BYTES)),
        counts: DiffCounts::default(),
        section: None,
        state: State::Start,
        after_hunk_line: false,
    };
    parser.run(&mut reader, on_added, on_entry)?;
    Ok(parser.counts)
}

fn unavailable() -> Status {
    Status::DiffUnavailable
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Start,
    FileHeader,
    MinusSeen,
    HunkHeader,
    InHunk {
        old_remaining: u64,
        new_remaining: u64,
    },
    AfterHunk,
}

struct Parser {
    scratch: Vec<u8>,
    scanner: Scanner,
    counts: DiffCounts,
    section: Option<Section>,
    state: State,
    after_hunk_line: bool,
}

impl Parser {
    fn run<R: BufRead>(
        &mut self,
        reader: &mut R,
        on_added: &mut dyn FnMut(&str, &[u8]),
        on_entry: &mut dyn FnMut(&str, v1::VerificationEntry) -> Result<(), Status>,
    ) -> Result<(), Status> {
        loop {
            if let State::InHunk {
                old_remaining,
                new_remaining,
            } = self.state
            {
                let Some(first) = fill(reader)?.first().copied() else {
                    return Err(unavailable());
                };
                if first == b'\\' && self.after_hunk_line {
                    self.read_no_newline(reader)?;
                    continue;
                }
                let (old_remaining, new_remaining) = match first {
                    b'+' if new_remaining > 0 => (old_remaining, new_remaining - 1),
                    b'-' if old_remaining > 0 => (old_remaining - 1, new_remaining),
                    b' ' if old_remaining > 0 && new_remaining > 0 => {
                        (old_remaining - 1, new_remaining - 1)
                    }
                    _ => return Err(unavailable()),
                };
                reader.consume(1);
                if first == b'+' {
                    self.counts.added += 1;
                    self.stream_added(reader, on_added)?;
                } else {
                    if first == b'-' {
                        self.counts.removed += 1;
                    }
                    stream_line(reader, |_| {})?;
                }
                self.after_hunk_line = true;
                self.state = if old_remaining == 0 && new_remaining == 0 {
                    State::AfterHunk
                } else {
                    State::InHunk {
                        old_remaining,
                        new_remaining,
                    }
                };
                continue;
            }
            if !read_line(reader, &mut self.scratch)? {
                return match self.state {
                    State::Start => Ok(()),
                    State::FileHeader | State::AfterHunk => self.finish_section(on_entry),
                    _ => Err(unavailable()),
                };
            }
            self.header_line(on_entry)?;
        }
    }

    fn read_no_newline<R: BufRead>(&mut self, reader: &mut R) -> Result<(), Status> {
        if !read_line(reader, &mut self.scratch)? || !self.scratch.starts_with(b"\\ ") {
            return Err(unavailable());
        }
        self.after_hunk_line = false;
        Ok(())
    }

    fn stream_added<R: BufRead>(
        &mut self,
        reader: &mut R,
        on_added: &mut dyn FnMut(&str, &[u8]),
    ) -> Result<(), Status> {
        let path = self
            .section
            .as_ref()
            .and_then(|section| section.dst.as_deref())
            .ok_or_else(unavailable)?;
        let scanner = &mut self.scanner;
        let carry = &mut self.scratch;
        scanner.begin_line(carry);
        stream_line(reader, |chunk| {
            on_added(path, chunk);
            scanner.feed(carry, chunk);
        })?;
        scanner.end_line();
        Ok(())
    }

    fn header_line(
        &mut self,
        on_entry: &mut dyn FnMut(&str, v1::VerificationEntry) -> Result<(), Status>,
    ) -> Result<(), Status> {
        let line = self.scratch.as_slice();
        if let Some(rest) = line.strip_prefix(b"diff --git ") {
            if !matches!(
                self.state,
                State::Start | State::FileHeader | State::AfterHunk
            ) {
                return Err(unavailable());
            }
            let section = Section {
                header: rest.to_vec(),
                ..Section::default()
            };
            if self.section.is_some() {
                self.finish_section(on_entry)?;
            }
            self.section = Some(section);
            self.scanner.finding = None;
            self.counts.files += 1;
            self.state = State::FileHeader;
            self.after_hunk_line = false;
            return Ok(());
        }
        let section = self.section.as_mut().ok_or_else(unavailable)?;
        match self.state {
            State::FileHeader => {
                if let Some(rest) = line.strip_prefix(b"--- ") {
                    if section.binary {
                        return Err(unavailable());
                    }
                    section.minus = Some(diff_side_path(rest, b"a/")?);
                    self.state = State::MinusSeen;
                    Ok(())
                } else {
                    section.extended_header(line)
                }
            }
            State::MinusSeen => {
                let rest = line.strip_prefix(b"+++ ").ok_or_else(unavailable)?;
                section.plus = Some(diff_side_path(rest, b"b/")?);
                section.resolve()?;
                self.state = State::HunkHeader;
                Ok(())
            }
            State::HunkHeader | State::AfterHunk => {
                if self.state == State::AfterHunk
                    && line.starts_with(b"\\ ")
                    && self.after_hunk_line
                {
                    self.after_hunk_line = false;
                    return Ok(());
                }
                let (old_remaining, new_remaining) = parse_hunk_header(line)?;
                self.after_hunk_line = false;
                self.state = State::InHunk {
                    old_remaining,
                    new_remaining,
                };
                Ok(())
            }
            State::Start | State::InHunk { .. } => Err(unavailable()),
        }
    }

    fn finish_section(
        &mut self,
        on_entry: &mut dyn FnMut(&str, v1::VerificationEntry) -> Result<(), Status>,
    ) -> Result<(), Status> {
        let mut section = self.section.take().ok_or_else(unavailable)?;
        section.resolve()?;
        let finding = self.scanner.finding.take();
        let (src, entry) = section.into_entry(finding)?;
        on_entry(&src, entry)
    }
}

#[derive(Default)]
struct Section {
    header: Vec<u8>,
    src: Option<String>,
    dst: Option<String>,
    rename_from: Option<Vec<u8>>,
    rename_to: Option<Vec<u8>>,
    copy_from: Option<Vec<u8>>,
    copy_to: Option<Vec<u8>>,
    minus: Option<Option<Vec<u8>>>,
    plus: Option<Option<Vec<u8>>>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    new_file: bool,
    deleted: bool,
    binary: bool,
    submodule: bool,
}

impl Section {
    fn extended_header(&mut self, line: &[u8]) -> Result<(), Status> {
        if let Some(mode) = line.strip_prefix(b"old mode ") {
            set_once(&mut self.old_mode, parse_mode(mode)?)
        } else if let Some(mode) = line.strip_prefix(b"new mode ") {
            set_once(&mut self.new_mode, parse_mode(mode)?)
        } else if let Some(mode) = line.strip_prefix(b"deleted file mode ") {
            self.deleted = true;
            set_once(&mut self.old_mode, parse_mode(mode)?)?;
            set_once(&mut self.new_mode, ZERO_MODE.to_owned())
        } else if let Some(mode) = line.strip_prefix(b"new file mode ") {
            self.new_file = true;
            set_once(&mut self.old_mode, ZERO_MODE.to_owned())?;
            set_once(&mut self.new_mode, parse_mode(mode)?)
        } else if let Some(pct) = line
            .strip_prefix(b"similarity index ")
            .or_else(|| line.strip_prefix(b"dissimilarity index "))
        {
            let digits = pct.strip_suffix(b"%").ok_or_else(unavailable)?;
            if digits.is_empty() || digits.len() > 3 || !digits.iter().all(u8::is_ascii_digit) {
                return Err(unavailable());
            }
            Ok(())
        } else if let Some(path) = line.strip_prefix(b"rename from ") {
            set_once(&mut self.rename_from, header_path(path)?)
        } else if let Some(path) = line.strip_prefix(b"rename to ") {
            set_once(&mut self.rename_to, header_path(path)?)
        } else if let Some(path) = line.strip_prefix(b"copy from ") {
            set_once(&mut self.copy_from, header_path(path)?)
        } else if let Some(path) = line.strip_prefix(b"copy to ") {
            set_once(&mut self.copy_to, header_path(path)?)
        } else if let Some(rest) = line.strip_prefix(b"index ") {
            self.index_line(rest)
        } else if line.starts_with(b"Binary files ") && line.ends_with(b" differ") {
            self.binary = true;
            Ok(())
        } else if line.starts_with(b"Submodule ") {
            self.submodule = true;
            Ok(())
        } else {
            Err(unavailable())
        }
    }

    fn index_line(&mut self, rest: &[u8]) -> Result<(), Status> {
        let (hashes, mode) = match rest.iter().position(|&b| b == b' ') {
            Some(at) => (&rest[..at], Some(&rest[at + 1..])),
            None => (rest, None),
        };
        let at = hashes
            .windows(2)
            .position(|w| w == b"..")
            .ok_or_else(unavailable)?;
        let (old, new) = (&hashes[..at], &hashes[at + 2..]);
        if old.is_empty() || new.is_empty() || !old.iter().chain(new).all(u8::is_ascii_hexdigit) {
            return Err(unavailable());
        }
        if let Some(mode) = mode {
            let mode = parse_mode(mode)?;
            set_once(&mut self.old_mode, mode.clone())?;
            set_once(&mut self.new_mode, mode)?;
        }
        Ok(())
    }

    fn resolve(&mut self) -> Result<(), Status> {
        if self.dst.is_some() {
            return Ok(());
        }
        let moved = match (
            &self.rename_from,
            &self.rename_to,
            &self.copy_from,
            &self.copy_to,
        ) {
            (None, None, None, None) => None,
            (Some(from), Some(to), None, None) | (None, None, Some(from), Some(to)) => {
                Some((from.clone(), to.clone()))
            }
            _ => return Err(unavailable()),
        };
        let (src, dst) = match split_header(&self.header)? {
            Some(paths) => paths,
            None => match moved.clone() {
                Some((from, to)) => {
                    if self.header != joined_header(&from, &to) {
                        return Err(unavailable());
                    }
                    (from, to)
                }
                None => symmetric_header(&self.header)?,
            },
        };
        match &moved {
            Some((from, to)) if *from != src || *to != dst => return Err(unavailable()),
            None if src != dst => return Err(unavailable()),
            _ => {}
        }
        match &self.minus {
            Some(Some(path)) if *path != src => return Err(unavailable()),
            Some(None) if !self.new_file => return Err(unavailable()),
            _ => {}
        }
        match &self.plus {
            Some(Some(path)) if *path != dst => return Err(unavailable()),
            Some(None) if !self.deleted => return Err(unavailable()),
            _ => {}
        }
        if self.new_file && self.deleted {
            return Err(unavailable());
        }
        self.src = Some(String::from_utf8(src).map_err(|_| unavailable())?);
        self.dst = Some(String::from_utf8(dst).map_err(|_| unavailable())?);
        Ok(())
    }

    fn into_entry(
        self,
        finding: Option<&'static str>,
    ) -> Result<(String, v1::VerificationEntry), Status> {
        let (Some(src), Some(path)) = (self.src, self.dst) else {
            return Err(unavailable());
        };
        let change_kind = if self.new_file {
            "A"
        } else if self.deleted {
            "D"
        } else if self.rename_from.is_some() {
            "R"
        } else if self.copy_from.is_some() {
            "C"
        } else {
            "M"
        };
        let old_mode = self.old_mode.unwrap_or_default();
        let new_mode = self.new_mode.unwrap_or_default();
        let has_mode = |mode: &str| old_mode == mode || new_mode == mode;
        let metadata = if self.binary {
            Some("binary")
        } else if self.submodule || has_mode("160000") {
            Some("submodule")
        } else if has_mode("120000") {
            Some("symlink")
        } else if !old_mode.is_empty()
            && !new_mode.is_empty()
            && old_mode != ZERO_MODE
            && new_mode != ZERO_MODE
            && old_mode != new_mode
        {
            Some("mode")
        } else {
            None
        };
        let (status, reason) = match (finding, metadata) {
            (Some(rule), _) => (Status::Failed, Some(rule)),
            (None, Some(kind)) => (Status::MetadataChanged, Some(kind)),
            (None, None) => (Status::Passed, None),
        };
        let entry = v1::VerificationEntry {
            path,
            old_mode,
            new_mode,
            change_kind: change_kind.to_owned(),
            status: Some(status as i32),
            reason: reason.map(str::to_owned),
        };
        Ok((src, entry))
    }
}

fn set_once<T: PartialEq>(slot: &mut Option<T>, value: T) -> Result<(), Status> {
    match slot {
        Some(existing) if *existing != value => Err(unavailable()),
        _ => {
            *slot = Some(value);
            Ok(())
        }
    }
}

fn parse_mode(mode: &[u8]) -> Result<String, Status> {
    if mode.len() != 6 || !mode.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return Err(unavailable());
    }
    String::from_utf8(mode.to_vec()).map_err(|_| unavailable())
}

/// `@@ -a[,b] +c[,d] @@[ context]` → `(b, d)`; omitted counts are 1.
fn parse_hunk_header(line: &[u8]) -> Result<(u64, u64), Status> {
    let rest = line.strip_prefix(b"@@ -").ok_or_else(unavailable)?;
    let (old, rest) = parse_range(rest)?;
    let rest = rest.strip_prefix(b" +").ok_or_else(unavailable)?;
    let (new, rest) = parse_range(rest)?;
    let rest = rest.strip_prefix(b" @@").ok_or_else(unavailable)?;
    if !(rest.is_empty() || rest.starts_with(b" ")) || (old == 0 && new == 0) {
        return Err(unavailable());
    }
    Ok((old, new))
}

fn parse_range(input: &[u8]) -> Result<(u64, &[u8]), Status> {
    let (_, rest) = parse_number(input)?;
    match rest.strip_prefix(b",") {
        Some(rest) => parse_number(rest),
        None => Ok((1, rest)),
    }
}

fn parse_number(input: &[u8]) -> Result<(u64, &[u8]), Status> {
    let len = input.iter().take_while(|b| b.is_ascii_digit()).count();
    if len == 0 || len > 19 {
        return Err(unavailable());
    }
    let value = input[..len]
        .iter()
        .fold(0u64, |acc, b| acc * 10 + u64::from(b - b'0'));
    Ok((value, &input[len..]))
}

/// A `rename/copy from|to` path: C-quoted or raw to end of line.
fn header_path(input: &[u8]) -> Result<Vec<u8>, Status> {
    if input.first() == Some(&b'"') {
        let (path, used) = unquote(input)?;
        if used != input.len() {
            return Err(unavailable());
        }
        Ok(path)
    } else if input.is_empty() {
        Err(unavailable())
    } else {
        Ok(input.to_vec())
    }
}

/// A `---`/`+++` path: `/dev/null` → `None`, else `<prefix><path>` with git's optional trailing tab.
fn diff_side_path(input: &[u8], prefix: &[u8]) -> Result<Option<Vec<u8>>, Status> {
    if input == b"/dev/null" {
        return Ok(None);
    }
    let input = input.strip_suffix(b"\t").unwrap_or(input);
    let full = header_path(input)?;
    full.strip_prefix(prefix)
        .filter(|path| !path.is_empty())
        .map(|path| Some(path.to_vec()))
        .ok_or_else(unavailable)
}

/// Splits `a/<src> b/<dst>` when quoting makes it unambiguous; `None` for two raw tokens.
fn split_header(rest: &[u8]) -> Result<Option<PathPair>, Status> {
    let (src, dst) = if rest.first() == Some(&b'"') {
        let (src, used) = unquote(rest)?;
        let tail = rest[used..].strip_prefix(b" ").ok_or_else(unavailable)?;
        (src, header_path(tail)?)
    } else if let Some(at) = rest.iter().position(|&b| b == b'"') {
        if at < 2 || rest[at - 1] != b' ' {
            return Err(unavailable());
        }
        (rest[..at - 1].to_vec(), header_path(&rest[at..])?)
    } else {
        return Ok(None);
    };
    Ok(Some((strip_side(src, b"a/")?, strip_side(dst, b"b/")?)))
}

fn strip_side(path: Vec<u8>, prefix: &[u8]) -> Result<Vec<u8>, Status> {
    match path.strip_prefix(prefix) {
        Some(rest) if !rest.is_empty() => Ok(rest.to_vec()),
        _ => Err(unavailable()),
    }
}

fn joined_header(src: &[u8], dst: &[u8]) -> Vec<u8> {
    [b"a/", src, b" b/", dst].concat()
}

/// `a/P b/P` with raw tokens: the only split where both sides agree.
fn symmetric_header(rest: &[u8]) -> Result<PathPair, Status> {
    if rest.len() < 7 || rest.len().is_multiple_of(2) {
        return Err(unavailable());
    }
    let mid = (rest.len() - 1) / 2;
    let (left, right) = (&rest[..mid], &rest[mid + 1..]);
    match (left.strip_prefix(b"a/"), right.strip_prefix(b"b/")) {
        (Some(src), Some(dst)) if rest[mid] == b' ' && src == dst => {
            Ok((src.to_vec(), dst.to_vec()))
        }
        _ => Err(unavailable()),
    }
}

/// Decodes git's C-style quoting (`quote_c_style`); returns the path and bytes consumed.
fn unquote(input: &[u8]) -> Result<(Vec<u8>, usize), Status> {
    let mut out = Vec::new();
    let mut i = 1;
    loop {
        let byte = *input.get(i).ok_or_else(unavailable)?;
        i += 1;
        match byte {
            b'"' => {
                return if out.is_empty() {
                    Err(unavailable())
                } else {
                    Ok((out, i))
                };
            }
            b'\\' => {
                let esc = *input.get(i).ok_or_else(unavailable)?;
                i += 1;
                out.push(match esc {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => esc,
                    b'0'..=b'3' => {
                        let digits = input.get(i..i + 2).ok_or_else(unavailable)?;
                        if !digits.iter().all(|b| (b'0'..=b'7').contains(b)) {
                            return Err(unavailable());
                        }
                        i += 2;
                        ((esc - b'0') << 6) | ((digits[0] - b'0') << 3) | (digits[1] - b'0')
                    }
                    _ => return Err(unavailable()),
                });
            }
            _ => out.push(byte),
        }
    }
}

fn fill<R: BufRead>(reader: &mut R) -> Result<&[u8], Status> {
    loop {
        match reader.fill_buf() {
            Ok(_) => break,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(unavailable()),
        }
    }
    reader.fill_buf().map_err(|_| unavailable())
}

/// Reads one whole line (without `\n`) into `scratch`; `false` at clean EOF.
fn read_line<R: BufRead>(reader: &mut R, scratch: &mut Vec<u8>) -> Result<bool, Status> {
    scratch.clear();
    loop {
        let buf = fill(reader)?;
        if buf.is_empty() {
            return if scratch.is_empty() {
                Ok(false)
            } else {
                Err(unavailable())
            };
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buf.len(), false),
        };
        if scratch.len() + take > SCRATCH_BYTES {
            return Err(unavailable());
        }
        scratch.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if done {
            scratch.pop();
            return Ok(true);
        }
    }
}

/// Streams the rest of a line in reader-sized chunks (the last includes `\n`) without buffering it.
fn stream_line<R: BufRead>(reader: &mut R, mut sink: impl FnMut(&[u8])) -> Result<(), Status> {
    loop {
        let buf = fill(reader)?;
        if buf.is_empty() {
            return Err(unavailable());
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buf.len(), false),
        };
        sink(&buf[..take]);
        reader.consume(take);
        if done {
            return Ok(());
        }
    }
}

/// Literal-prefix secret and conflict-marker matcher over one added line, fed in chunks.
struct Scanner {
    overlap: usize,
    prefix: [u8; 8],
    line_len: usize,
    finding: Option<&'static str>,
}

impl Scanner {
    fn new(overlap: usize) -> Self {
        Self {
            overlap,
            prefix: [0; 8],
            line_len: 0,
            finding: None,
        }
    }

    fn begin_line(&mut self, carry: &mut Vec<u8>) {
        carry.clear();
        self.line_len = 0;
    }

    fn feed(&mut self, carry: &mut Vec<u8>, chunk: &[u8]) {
        let ends_line = chunk.last() == Some(&b'\n');
        let content = if ends_line {
            &chunk[..chunk.len() - 1]
        } else {
            chunk
        };
        for (offset, &byte) in content
            .iter()
            .enumerate()
            .take(8usize.saturating_sub(self.line_len))
        {
            self.prefix[self.line_len + offset] = byte;
        }
        self.line_len += content.len();
        if self.finding.is_some() {
            return;
        }
        let carried = carry.len();
        if carried > 0 {
            carry.extend_from_slice(&content[..content.len().min(self.overlap)]);
            self.finding = find_rule(carry);
            carry.truncate(carried);
        }
        if self.finding.is_none() {
            self.finding = find_rule(content);
        }
        if ends_line || self.finding.is_some() {
            return;
        }
        let keep = self.overlap - 1;
        if content.len() >= keep {
            carry.clear();
            carry.extend_from_slice(&content[content.len() - keep..]);
        } else {
            carry.extend_from_slice(content);
            if carry.len() > keep {
                carry.drain(..carry.len() - keep);
            }
        }
    }

    fn end_line(&mut self) {
        if self.finding.is_some() {
            return;
        }
        let prefix = &self.prefix[..self.line_len.min(8)];
        let conflict = prefix == b"<<<<<<< "
            || prefix == b">>>>>>> "
            || prefix == b"======="
            || prefix == b"=======\r";
        if conflict {
            self.finding = Some("conflict_marker");
        }
    }
}

fn find_rule(hay: &[u8]) -> Option<&'static str> {
    (0..hay.len()).find_map(|at| {
        let rest = &hay[at..];
        match rest[0] {
            b'-' => private_key(rest).then_some("secret:private_key"),
            b'A' => token(rest, b"AKIA", 16, |b| {
                b.is_ascii_uppercase() || b.is_ascii_digit()
            })
            .then_some("secret:aws_access_key_id"),
            b'g' => {
                token(rest, b"ghp_", 36, u8::is_ascii_alphanumeric).then_some("secret:github_token")
            }
            b'x' => token(rest, b"xoxb-", 10, |b| {
                b.is_ascii_alphanumeric() || *b == b'-'
            })
            .then_some("secret:slack_bot_token"),
            _ => None,
        }
    })
}

fn token(rest: &[u8], prefix: &[u8], len: usize, valid: fn(&u8) -> bool) -> bool {
    rest.strip_prefix(prefix)
        .and_then(|tail| tail.get(..len))
        .is_some_and(|tail| tail.iter().all(valid))
}

fn private_key(rest: &[u8]) -> bool {
    let Some(label) = rest.strip_prefix(b"-----BEGIN ") else {
        return false;
    };
    for at in 0..=PRIVATE_KEY_LABEL_MAX.min(label.len()) {
        if label[at..].starts_with(b"PRIVATE KEY") {
            return true;
        }
        if !label
            .get(at)
            .is_some_and(|b| b.is_ascii_uppercase() || *b == b' ')
        {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::*;

    #[derive(Debug, Default)]
    struct Run {
        entries: Vec<(String, v1::VerificationEntry)>,
        added: Vec<(String, Vec<u8>)>,
        result: Option<Result<DiffCounts, Status>>,
    }

    impl Run {
        fn added_for(&self, path: &str) -> Vec<u8> {
            self.added
                .iter()
                .filter(|(p, _)| p == path)
                .flat_map(|(_, bytes)| bytes.iter().copied())
                .collect()
        }

        fn counts(&self) -> DiffCounts {
            self.result.unwrap().expect("scan ok")
        }
    }

    fn scan(input: &[u8], capacity: usize, overlap: usize) -> Run {
        let mut run = Run::default();
        let mut added = Vec::new();
        let mut entries = Vec::new();
        let result = scan_patch(
            BufReader::with_capacity(capacity, input),
            overlap,
            &mut |path, bytes| added.push((path.to_owned(), bytes.to_vec())),
            &mut |src, entry| {
                entries.push((src.to_owned(), entry));
                Ok(())
            },
        );
        run.added = added;
        run.entries = entries;
        run.result = Some(result);
        run
    }

    fn ok(input: &[u8]) -> Run {
        let run = scan(input, SCRATCH_BYTES, 4096);
        assert!(run.result.unwrap().is_ok(), "{run:?}");
        run
    }

    fn err(input: &[u8]) {
        for capacity in [1, 3, SCRATCH_BYTES] {
            let run = scan(input, capacity, 4096);
            assert_eq!(
                run.result,
                Some(Err(Status::DiffUnavailable)),
                "capacity {capacity}"
            );
        }
    }

    fn status(entry: &v1::VerificationEntry) -> (Status, Option<&str>) {
        (
            Status::try_from(entry.status.unwrap()).unwrap(),
            entry.reason.as_deref(),
        )
    }

    const PROBE: &[u8] = b"diff --git a/bin b/bin
new file mode 100644
index 0000000..bdc955b
Binary files /dev/null and b/bin differ
diff --git a/f b/f
index 5626abf..f738820 100644
--- a/f
+++ b/f
@@ -1,0 +2 @@ one
++++ two
diff --git a/link b/link
deleted file mode 120000
index 4d1ae35..0000000
--- a/link
+++ /dev/null
@@ -1 +0,0 @@
-f
\\ No newline at end of file
diff --git a/link b/link
new file mode 100644
index 0000000..6ae26cf
--- /dev/null
+++ b/link
@@ -0,0 +1 @@
+nowfile
diff --git a/old.txt b/new.txt
similarity index 84%
rename from old.txt
rename to new.txt
index 6532a12..9a8cbfd 100644
--- a/old.txt
+++ b/new.txt
@@ -4,0 +5 @@ for rename
+added
diff --git a/nonl b/nonl
index f2ba8f8..d4a5aa5 100644
--- a/nonl
+++ b/nonl
@@ -1 +1 @@
-abc
\\ No newline at end of file
+abd
\\ No newline at end of file
diff --git a/sm b/sm
index 6279fbb..55b8e3e 160000
--- a/sm
+++ b/sm
@@ -1 +1 @@
-Subproject commit 6279fbb5aa2265b2ca78d7f8d2d541411e7446a7
+Subproject commit 55b8e3e95cb21dc7f094329fb73ba2f996cd9d55
diff --git a/sp ace b/sp ace
old mode 100644
new mode 100755
diff --git \"a/t\\tab\" \"b/t\\tab\"
index bca70f3..4286f42 100644
--- \"a/t\\tab\"
+++ \"b/t\\tab\"
@@ -1 +1 @@
-q
+r
";

    #[test]
    fn counts_sections_and_hunk_lines() {
        let run = ok(PROBE);
        assert_eq!(
            run.counts(),
            DiffCounts {
                files: 9,
                added: 6,
                removed: 4
            }
        );
        let paths: Vec<_> = run.entries.iter().map(|(_, e)| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "bin", "f", "link", "link", "new.txt", "nonl", "sm", "sp ace", "t\tab"
            ]
        );
    }

    #[test]
    fn every_reader_chunking_yields_the_same_result() {
        let reference = ok(PROBE);
        for capacity in 1..=80 {
            let run = scan(PROBE, capacity, 4096);
            assert_eq!(run.result, reference.result, "capacity {capacity}");
            assert_eq!(run.entries, reference.entries, "capacity {capacity}");
            for (path, _) in &reference.entries {
                assert_eq!(
                    run.added_for(path),
                    reference.added_for(path),
                    "capacity {capacity}"
                );
            }
        }
    }

    #[test]
    fn plus_plus_plus_source_line_is_added_code() {
        let run = ok(PROBE);
        assert_eq!(run.added_for("f"), b"+++ two\n");
        let input = b"diff --git a/x b/x
index 1111111..2222222 100644
--- a/x
+++ b/x
@@ -1,2 +1,3 @@
---- a/y
-diff --git a/y b/y
++++ b/y
+@@ -1 +1 @@
+diff --git a/z b/z
";
        let run = ok(input);
        assert_eq!(
            run.counts(),
            DiffCounts {
                files: 1,
                added: 3,
                removed: 2
            }
        );
        assert_eq!(
            run.added_for("x"),
            b"+++ b/y\n@@ -1 +1 @@\ndiff --git a/z b/z\n"
        );
        assert_eq!(run.entries.len(), 1);
    }

    #[test]
    fn no_newline_marker_is_not_forwarded() {
        let run = ok(PROBE);
        assert_eq!(run.added_for("nonl"), b"abd\n");
        let (_, entry) = &run.entries[5];
        assert_eq!(status(entry), (Status::Passed, None));
    }

    #[test]
    fn binary_section_is_typed_metadata() {
        let run = ok(PROBE);
        let (src, entry) = &run.entries[0];
        assert_eq!((src.as_str(), entry.change_kind.as_str()), ("bin", "A"));
        assert_eq!(
            (entry.old_mode.as_str(), entry.new_mode.as_str()),
            ("000000", "100644")
        );
        assert_eq!(status(entry), (Status::MetadataChanged, Some("binary")));
        assert!(run.added_for("bin").is_empty());
    }

    #[test]
    fn typechange_yields_delete_then_add() {
        let run = ok(PROBE);
        let (_, deleted) = &run.entries[2];
        let (_, added) = &run.entries[3];
        assert_eq!(
            (deleted.change_kind.as_str(), deleted.old_mode.as_str()),
            ("D", "120000")
        );
        assert_eq!(status(deleted), (Status::MetadataChanged, Some("symlink")));
        assert_eq!(
            (added.change_kind.as_str(), added.new_mode.as_str()),
            ("A", "100644")
        );
        assert_eq!(run.added_for("link"), b"nowfile\n");
    }

    #[test]
    fn rename_with_one_line_edit_adds_one_line() {
        let run = ok(PROBE);
        let (src, entry) = &run.entries[4];
        assert_eq!(
            (
                src.as_str(),
                entry.path.as_str(),
                entry.change_kind.as_str()
            ),
            ("old.txt", "new.txt", "R")
        );
        assert_eq!(run.added_for("new.txt"), b"added\n");
        assert!(run.added_for("old.txt").is_empty());
        let pure = b"diff --git a/p q b/r s
similarity index 100%
copy from p q
copy to r s
";
        let run = ok(pure);
        let (src, entry) = &run.entries[0];
        assert_eq!(
            (
                src.as_str(),
                entry.path.as_str(),
                entry.change_kind.as_str()
            ),
            ("p q", "r s", "C")
        );
        assert_eq!(
            run.counts(),
            DiffCounts {
                files: 1,
                added: 0,
                removed: 0
            }
        );
        err(b"diff --git a/p q b/r s\nrename from p\nrename to q b/r s\n");
    }

    #[test]
    fn mode_only_change_and_submodule() {
        let run = ok(PROBE);
        let (_, entry) = &run.entries[7];
        assert_eq!(entry.path, "sp ace");
        assert_eq!(
            (entry.old_mode.as_str(), entry.new_mode.as_str()),
            ("100644", "100755")
        );
        assert_eq!(status(entry), (Status::MetadataChanged, Some("mode")));
        let (_, sm) = &run.entries[6];
        assert_eq!(status(sm), (Status::MetadataChanged, Some("submodule")));
        let run = ok(b"diff --git a/sm b/sm\nSubmodule sm 6279fbb..55b8e3e:\n");
        assert_eq!(
            status(&run.entries[0].1),
            (Status::MetadataChanged, Some("submodule"))
        );
    }

    #[test]
    fn quoted_and_tab_suffixed_paths_are_unquoted() {
        let run = ok(PROBE);
        assert_eq!(run.added_for("t\tab"), b"r\n");
        let input = "diff --git \"a/q\\\"t\" \"b/caf\\303\\251\"
similarity index 90%
rename from \"q\\\"t\"
rename to café
--- \"a/q\\\"t\"
+++ b/café\t
@@ -1 +1 @@
-x
+y
diff --git a/a b/c d b/a b/c d
new file mode 100644
index 0000000..8ba3a16
--- /dev/null
+++ b/a b/c d\t
@@ -0,0 +1 @@
+n
";
        let run = ok(input.as_bytes());
        assert_eq!(run.entries[0].0, "q\"t");
        assert_eq!(run.entries[0].1.path, "café");
        assert_eq!(run.added_for("café"), b"y\n");
        assert_eq!(run.entries[1].1.path, "a b/c d");
        err(b"diff --git \"a/x\\q\" \"b/x\\q\"\nold mode 100644\nnew mode 100755\n");
        err(b"diff --git \"a/\\377\" \"b/\\377\"\nold mode 100644\nnew mode 100755\n");
    }

    #[test]
    fn secret_split_across_chunk_boundary_is_found() {
        let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let line = format!("+{}{token}{}\n", "a".repeat(200), "b".repeat(200));
        let input = format!("diff --git a/k b/k\n--- a/k\n+++ b/k\n@@ -0,0 +1 @@\n{line}");
        for capacity in 1..=120 {
            let run = scan(input.as_bytes(), capacity, 64);
            assert_eq!(run.counts().added, 1, "capacity {capacity}");
            assert_eq!(
                status(&run.entries[0].1),
                (Status::Failed, Some("secret:github_token")),
                "capacity {capacity}"
            );
            assert_eq!(run.added_for("k"), &line.as_bytes()[1..]);
        }
        let key = "diff --git a/k b/k\n--- a/k\n+++ b/k\n@@ -1 +1,2 @@\n-x\n+-----BEGIN OPENSSH PRIVATE KEY-----\n+<<<<<<< HEAD\n";
        let clean = key.replace("PRIVATE", "PUBLIC");
        for capacity in [1, 5, 17, 64] {
            assert_eq!(
                status(&scan(key.as_bytes(), capacity, 64).entries[0].1),
                (Status::Failed, Some("secret:private_key"))
            );
            assert_eq!(
                status(&scan(clean.as_bytes(), capacity, 64).entries[0].1),
                (Status::Failed, Some("conflict_marker"))
            );
        }
        let benign = "diff --git a/k b/k\n--- a/k\n+++ b/k\n@@ -0,0 +1,3 @@\n+AKIA short\n+========\n+ghp_ x\n";
        assert_eq!(
            status(&ok(benign.as_bytes()).entries[0].1),
            (Status::Passed, None)
        );
    }

    #[test]
    fn long_added_line_streams_in_chunks() {
        let body = "z".repeat(3 * SCRATCH_BYTES);
        let input = format!(
            "diff --git a/l b/l\n--- a/l\n+++ b/l\n@@ -0,0 +1 @@\n+{body}AKIA0123456789ABCDEF\n"
        );
        let run = scan(input.as_bytes(), 8 * 1024, 4096);
        assert!(run.added.len() > 1);
        assert_eq!(run.added_for("l").len(), body.len() + 21);
        assert_eq!(
            status(&run.entries[0].1),
            (Status::Failed, Some("secret:aws_access_key_id"))
        );
    }

    #[test]
    fn truncated_hunk_is_unavailable() {
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1,2 @@\n+a\n");
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1 @@\n+a");
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n");
        err(b"diff --git a/x b/x\n--- a/x\n");
    }

    #[test]
    fn garbage_and_count_mismatch_are_unavailable() {
        err(b"hello\n");
        err(b"diff --git a/x b/x\nwhatever\n");
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1 @@\n+a\n+b\n");
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n+a\n+b\n");
        err(b"diff --git a/x b/x\n--- a/y\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n");
        err(b"diff --git a/x b/y\nindex 1..2\n");
        err(b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +0,0 @@\n");
        err(b"diff --git a/x b/x\nGIT binary patch\n");
        assert_eq!(ok(b"").counts(), DiffCounts::default());
    }

    #[test]
    fn on_entry_error_stops_the_scan() {
        let mut calls = 0;
        let result = scan_patch(PROBE, 4096, &mut |_, _| {}, &mut |_, _| {
            calls += 1;
            Err(Status::OutOfScope)
        });
        assert_eq!((result, calls), (Err(Status::OutOfScope), 1));
    }
}
