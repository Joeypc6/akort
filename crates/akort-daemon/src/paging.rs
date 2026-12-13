//! Keyset paging over sorted projection rows with opaque, scope-bound continuation tokens.

use akort_proto::v1;
use prost::Message;
use tonic::Status;

use crate::clock::fnv64;

pub const DEFAULT_PAGE_SIZE: usize = 50;
pub const MAX_PAGE_SIZE: usize = 500;
pub const MAX_PAGE_BYTES: usize = 1 << 20;

/// Read context echoed on every page: environment, stream epoch and the committed head.
#[derive(Debug, Clone)]
pub struct ReadCut {
    pub env: String,
    pub epoch: String,
    pub head: u64,
}

impl ReadCut {
    pub fn cursor(&self) -> v1::Cursor {
        v1::Cursor {
            environment_id: self.env.clone(),
            stream_epoch: self.epoch.clone(),
            cursor: self.head,
        }
    }

    /// Validates a window's environment and requested cut against this host.
    pub fn check_window(&self, window: Option<&v1::Window>) -> Result<(), Status> {
        let Some(window) = window else {
            return Ok(());
        };
        if let Some(target) = &window.target
            && !target.environment_id.is_empty()
            && target.environment_id != self.env
        {
            return Err(Status::not_found(format!(
                "environment {} is not served by this host",
                target.environment_id
            )));
        }
        if let Some(at) = &window.at
            && !at.stream_epoch.is_empty()
            && (at.stream_epoch != self.epoch || at.cursor > self.head)
        {
            return Err(Status::failed_precondition("SNAPSHOT_EXPIRED"));
        }
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn backward(window: Option<&v1::Window>) -> Result<bool, Status> {
    let direction = window
        .and_then(|w| w.direction)
        .map(|raw| {
            v1::Direction::try_from(raw)
                .map_err(|_| Status::invalid_argument("window.direction is unknown"))
        })
        .transpose()?;
    match direction {
        None | Some(v1::Direction::Forward) => Ok(false),
        Some(v1::Direction::Backward) => Ok(true),
        Some(v1::Direction::Around) => Err(Status::unimplemented(
            "DIRECTION_AROUND windows are not served yet; page forward from the anchor",
        )),
    }
}

/// Pages `rows` (sorted ascending by their unique key) for `window`, binding the token to `scope`.
pub fn page<T: Message + Clone>(
    cut: &ReadCut,
    window: Option<&v1::Window>,
    scope: &str,
    mut rows: Vec<(String, &T)>,
) -> Result<(Vec<T>, v1::PageInfo), Status> {
    cut.check_window(window)?;
    let backward = backward(window)?;
    let page = window.and_then(|w| w.page.as_ref());
    page_rows(cut, page, scope, backward, window, &mut rows)
}

/// Pages rows addressed by an explicit `PageRequest` (recovery envelopes have no Window).
pub fn page_plain<T: Message + Clone>(
    cut: &ReadCut,
    page: Option<&v1::PageRequest>,
    scope: &str,
    mut rows: Vec<(String, &T)>,
) -> Result<(Vec<T>, v1::PageInfo), Status> {
    page_rows(cut, page, scope, false, None, &mut rows)
}

fn page_rows<T: Message + Clone>(
    cut: &ReadCut,
    page: Option<&v1::PageRequest>,
    scope: &str,
    backward: bool,
    window: Option<&v1::Window>,
    rows: &mut Vec<(String, &T)>,
) -> Result<(Vec<T>, v1::PageInfo), Status> {
    let filter = window.map(|w| w.filter.as_str()).unwrap_or_default();
    let anchor = window
        .and_then(|w| w.anchor_id.as_deref())
        .unwrap_or_default();
    let scope_hash = fnv64(&[
        cut.env.as_bytes(),
        scope.as_bytes(),
        filter.as_bytes(),
        anchor.as_bytes(),
        &[u8::from(backward)],
    ]);
    let size = page
        .map(|p| p.page_size as usize)
        .filter(|size| *size > 0)
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .min(MAX_PAGE_SIZE);
    let token = page.map(|p| p.page_token.as_str()).unwrap_or_default();
    let after = if token.is_empty() {
        None
    } else {
        let mut parts = token.splitn(3, '.');
        let (Some(hash), Some(watermark), Some(last)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(Status::invalid_argument("malformed page_token"));
        };
        if hash != format!("{scope_hash:016x}") {
            return Err(Status::invalid_argument(
                "page_token belongs to another query",
            ));
        }
        let watermark: u64 = watermark
            .parse()
            .map_err(|_| Status::invalid_argument("malformed page_token"))?;
        if watermark > cut.head {
            return Err(Status::invalid_argument("page_token is from the future"));
        }
        let last = unhex(last)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| Status::invalid_argument("malformed page_token"))?;
        Some(last)
    };
    if !filter.is_empty() {
        rows.retain(|(key, _)| key.contains(filter));
    }
    if backward {
        rows.reverse();
    }
    let total = rows.len() as u64;
    let start = match &after {
        None if !anchor.is_empty() => rows
            .iter()
            .position(|(key, _)| key.as_str() >= anchor)
            .unwrap_or(rows.len()),
        None => 0,
        Some(last) => rows
            .iter()
            .position(|(key, _)| {
                if backward {
                    key.as_str() < last.as_str()
                } else {
                    key.as_str() > last.as_str()
                }
            })
            .unwrap_or(rows.len()),
    };
    let mut out = Vec::new();
    let mut bytes = 0usize;
    let mut last_key = None;
    for (key, row) in rows.iter().skip(start) {
        if out.len() == size {
            break;
        }
        let len = row.encoded_len();
        if len > MAX_PAGE_BYTES {
            if out.is_empty() {
                return Err(Status::resource_exhausted(format!(
                    "row exceeds page byte budget ({len} > {MAX_PAGE_BYTES} bytes)"
                )));
            }
            break;
        }
        if bytes + len > MAX_PAGE_BYTES {
            break;
        }
        bytes += len;
        out.push((*row).clone());
        last_key = Some(key.clone());
    }
    let consumed = start + out.len();
    let has_more = consumed < rows.len();
    let next_page_token = match (has_more, last_key) {
        (true, Some(last)) => format!("{scope_hash:016x}.{}.{}", cut.head, hex(last.as_bytes())),
        _ => String::new(),
    };
    Ok((
        out,
        v1::PageInfo {
            next_page_token,
            has_more,
            total_count_hint: Some(total),
        },
    ))
}
