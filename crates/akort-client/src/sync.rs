use std::collections::BTreeMap;

use prost::Message;

use crate::v1;
use crate::v1::client_frame::Frame as ClientFrameKind;
use crate::v1::server_frame::Frame as ServerFrameKind;

/// Default per-interest byte budget for deltas buffered while a snapshot loads.
pub const DEFAULT_BUFFER_BUDGET: usize = 4 * 1024 * 1024;

/// The collection an interest observes; `wire()` is the `SubscribeRequest.collection` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Collection {
    All,
    Missions,
    Agents,
    Waves,
    Queue,
    Transcript,
    Requests,
    Plan,
    Prs,
    Routing,
    Environments,
    Recovery,
    Receipts,
}

impl Collection {
    pub const ALL: [Collection; 13] = [
        Self::All,
        Self::Missions,
        Self::Agents,
        Self::Waves,
        Self::Queue,
        Self::Transcript,
        Self::Requests,
        Self::Plan,
        Self::Prs,
        Self::Routing,
        Self::Environments,
        Self::Recovery,
        Self::Receipts,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            Self::All => "*",
            Self::Missions => "missions",
            Self::Agents => "agents",
            Self::Waves => "waves",
            Self::Queue => "queue",
            Self::Transcript => "transcript",
            Self::Requests => "requests",
            Self::Plan => "plan",
            Self::Prs => "prs",
            Self::Routing => "routing",
            Self::Environments => "environments",
            Self::Recovery => "recovery",
            Self::Receipts => "receipts",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "" | "*" => Some(Self::All),
            other => Self::ALL.into_iter().find(|c| c.wire() == other),
        }
    }
}

/// What one window or surface wants to observe on the environment stream.
#[derive(Debug, Clone, PartialEq)]
pub struct InterestSpec {
    pub interest_id: String,
    pub collection: Collection,
    pub target: v1::Target,
    pub filter: String,
    pub page_size: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterestPhase {
    Subscribing,
    Loading,
    Live,
}

/// Observable status of one interest for selectors and destructive-command gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterestStatus {
    pub interest_id: String,
    pub generation: u64,
    pub phase: InterestPhase,
    pub applied_cursor: Option<u64>,
    pub caught_up: bool,
}

/// What the store must do in response to a frame or snapshot completion.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncAction {
    /// Fetch the interest's pages at `Window.at = cut`, then call `InterestTable::snapshot_installed`.
    LoadSnapshot {
        interest_id: String,
        generation: u64,
        cut: u64,
    },
    /// Apply `events` in order, persist, then call `InterestTable::committed` with `cursor`.
    Apply {
        interest_id: String,
        generation: u64,
        cursor: u64,
        events: Vec<v1::Event>,
    },
    /// Send this frame on the environment stream.
    Send(Box<v1::ClientFrame>),
}

#[derive(Debug)]
enum Phase {
    Subscribing {
        after: Option<u64>,
    },
    Loading {
        cut: u64,
        buffer: BTreeMap<u64, v1::DeltaFrame>,
        bytes: usize,
        caught_up: Option<u64>,
    },
    Live {
        staged: u64,
    },
}

#[derive(Debug)]
struct Interest {
    spec: InterestSpec,
    generation: u64,
    phase: Phase,
    applied: Option<u64>,
    caught_up: bool,
}

/// Pure `(interest_id, generation)` state machine; never acks loading interests and drops retired generations.
#[derive(Debug)]
pub struct InterestTable {
    environment_id: String,
    epoch: Option<String>,
    budget: usize,
    interests: BTreeMap<String, Interest>,
    dropped_retired: u64,
}

impl InterestTable {
    pub fn new(environment_id: impl Into<String>) -> Self {
        Self {
            environment_id: environment_id.into(),
            epoch: None,
            budget: DEFAULT_BUFFER_BUDGET,
            interests: BTreeMap::new(),
            dropped_retired: 0,
        }
    }

    pub fn with_buffer_budget(mut self, bytes: usize) -> Self {
        self.budget = bytes;
        self
    }

    pub fn epoch(&self) -> Option<&str> {
        self.epoch.as_deref()
    }

    /// Records the stream epoch seen in a page `at` cursor; a changed epoch invalidates resume positions.
    pub fn observe_epoch(&mut self, epoch: &str) {
        if epoch.is_empty() {
            return;
        }
        if self.epoch.as_deref() != Some(epoch) {
            if self.epoch.is_some() {
                for interest in self.interests.values_mut() {
                    interest.applied = None;
                }
            }
            self.epoch = Some(epoch.to_owned());
        }
    }

    /// Number of frames dropped because they belonged to a retired generation.
    pub fn dropped_retired(&self) -> u64 {
        self.dropped_retired
    }

    pub fn spec(&self, interest_id: &str) -> Option<&InterestSpec> {
        self.interests.get(interest_id).map(|i| &i.spec)
    }

    pub fn specs(&self) -> impl Iterator<Item = &InterestSpec> {
        self.interests.values().map(|i| &i.spec)
    }

    pub fn is_current(&self, interest_id: &str, generation: u64) -> bool {
        self.interests
            .get(interest_id)
            .is_some_and(|i| i.generation == generation)
    }

    pub fn generation(&self, interest_id: &str) -> Option<u64> {
        self.interests.get(interest_id).map(|i| i.generation)
    }

    pub fn statuses(&self) -> Vec<InterestStatus> {
        self.interests
            .values()
            .map(|i| InterestStatus {
                interest_id: i.spec.interest_id.clone(),
                generation: i.generation,
                phase: match i.phase {
                    Phase::Subscribing { .. } => InterestPhase::Subscribing,
                    Phase::Loading { .. } => InterestPhase::Loading,
                    Phase::Live { .. } => InterestPhase::Live,
                },
                applied_cursor: i.applied,
                caught_up: i.caught_up,
            })
            .collect()
    }

    /// Registers or replaces an interest at a fresh cut with a strictly higher generation.
    pub fn subscribe(&mut self, spec: InterestSpec) -> v1::ClientFrame {
        let generation = self
            .interests
            .get(&spec.interest_id)
            .map_or(1, |i| i.generation + 1);
        let interest = Interest {
            spec,
            generation,
            phase: Phase::Subscribing { after: None },
            applied: None,
            caught_up: false,
        };
        let frame = self.subscribe_frame(&interest, None);
        self.interests
            .insert(interest.spec.interest_id.clone(), interest);
        frame
    }

    pub fn close(&mut self, interest_id: &str) -> Option<v1::ClientFrame> {
        self.interests.remove(interest_id).map(|i| v1::ClientFrame {
            frame: Some(ClientFrameKind::Close(v1::Close {
                interest_id: i.spec.interest_id,
                generation: i.generation,
            })),
        })
    }

    /// Retires every generation; committed interests resume from their own cursor, others restart at a fresh cut.
    pub fn reconnect(&mut self) -> Vec<v1::ClientFrame> {
        let ids: Vec<String> = self.interests.keys().cloned().collect();
        ids.into_iter()
            .filter_map(|id| self.resubscribe(&id))
            .collect()
    }

    fn resubscribe(&mut self, interest_id: &str) -> Option<v1::ClientFrame> {
        let mut interest = self.interests.remove(interest_id)?;
        interest.generation += 1;
        interest.caught_up = false;
        let after = match interest.phase {
            Phase::Live { .. } => interest.applied,
            Phase::Subscribing { .. } | Phase::Loading { .. } => None,
        };
        if after.is_none() {
            interest.applied = None;
        }
        interest.phase = Phase::Subscribing { after };
        let frame = self.subscribe_frame(&interest, after);
        self.interests.insert(interest_id.to_owned(), interest);
        Some(frame)
    }

    /// Retires only this interest's generation and reopens it at a fresh cut.
    pub fn rebase(&mut self, interest_id: &str) -> Option<v1::ClientFrame> {
        let interest = self.interests.get_mut(interest_id)?;
        interest.phase = Phase::Subscribing { after: None };
        interest.applied = None;
        self.resubscribe(interest_id)
    }

    fn subscribe_frame(&self, interest: &Interest, after: Option<u64>) -> v1::ClientFrame {
        let mut target = interest.spec.target.clone();
        if target.environment_id.is_empty() {
            target.environment_id = self.environment_id.clone();
        }
        v1::ClientFrame {
            frame: Some(ClientFrameKind::Subscribe(v1::SubscribeRequest {
                interest_id: interest.spec.interest_id.clone(),
                generation: interest.generation,
                target: Some(target),
                collection: interest.spec.collection.wire().to_owned(),
                filter: interest.spec.filter.clone(),
                after_cursor: after,
                stream_epoch: after.and(self.epoch.clone()),
                read_proof: None,
                gateway_read_proof: None,
            })),
        }
    }

    fn current_mut(&mut self, interest_id: &str, generation: u64) -> Option<&mut Interest> {
        match self.interests.get_mut(interest_id) {
            Some(interest) if interest.generation == generation => Some(interest),
            _ => {
                self.dropped_retired += 1;
                None
            }
        }
    }

    pub fn on_frame(&mut self, frame: v1::ServerFrame) -> Vec<SyncAction> {
        match frame.frame {
            Some(ServerFrameKind::Ready(ready)) => self.on_ready(ready),
            Some(ServerFrameKind::Delta(delta)) => self.on_delta(delta),
            Some(ServerFrameKind::Gap(gap)) => self.on_gap(gap),
            Some(ServerFrameKind::CaughtUp(caught_up)) => self.on_caught_up(caught_up),
            Some(ServerFrameKind::Metrics(_)) | None => Vec::new(),
        }
    }

    fn on_ready(&mut self, ready: v1::SubscribeReady) -> Vec<SyncAction> {
        let Some(interest) = self.current_mut(&ready.interest_id, ready.generation) else {
            return Vec::new();
        };
        let Phase::Subscribing { after } = interest.phase else {
            return Vec::new();
        };
        if after == Some(ready.snapshot_cursor) {
            interest.phase = Phase::Live {
                staged: ready.snapshot_cursor,
            };
            return Vec::new();
        }
        interest.applied = None;
        interest.phase = Phase::Loading {
            cut: ready.snapshot_cursor,
            buffer: BTreeMap::new(),
            bytes: 0,
            caught_up: None,
        };
        vec![SyncAction::LoadSnapshot {
            interest_id: ready.interest_id,
            generation: ready.generation,
            cut: ready.snapshot_cursor,
        }]
    }

    fn on_delta(&mut self, delta: v1::DeltaFrame) -> Vec<SyncAction> {
        let budget = self.budget;
        let Some(interest) = self.current_mut(&delta.interest_id, delta.generation) else {
            return Vec::new();
        };
        match &mut interest.phase {
            Phase::Subscribing { .. } => Vec::new(),
            Phase::Loading {
                cut, buffer, bytes, ..
            } => {
                if delta.cursor <= *cut || buffer.contains_key(&delta.cursor) {
                    return Vec::new();
                }
                *bytes += delta.encoded_len();
                buffer.insert(delta.cursor, delta);
                if *bytes > budget {
                    let id = interest.spec.interest_id.clone();
                    return self
                        .rebase(&id)
                        .map(|frame| SyncAction::Send(Box::new(frame)))
                        .into_iter()
                        .collect();
                }
                Vec::new()
            }
            Phase::Live { staged } => {
                if delta.cursor <= *staged {
                    return Vec::new();
                }
                *staged = delta.cursor;
                vec![SyncAction::Apply {
                    interest_id: delta.interest_id,
                    generation: delta.generation,
                    cursor: delta.cursor,
                    events: delta.event.into_iter().collect(),
                }]
            }
        }
    }

    fn on_gap(&mut self, gap: v1::GapFrame) -> Vec<SyncAction> {
        if self.current_mut(&gap.interest_id, gap.generation).is_none() {
            return Vec::new();
        }
        self.rebase(&gap.interest_id)
            .map(|frame| SyncAction::Send(Box::new(frame)))
            .into_iter()
            .collect()
    }

    fn on_caught_up(&mut self, frame: v1::CaughtUpFrame) -> Vec<SyncAction> {
        let Some(interest) = self.current_mut(&frame.interest_id, frame.generation) else {
            return Vec::new();
        };
        match &mut interest.phase {
            Phase::Subscribing { .. } => Vec::new(),
            Phase::Loading { caught_up, .. } => {
                *caught_up = Some(caught_up.unwrap_or(0).max(frame.cursor));
                Vec::new()
            }
            Phase::Live { staged } => {
                interest.caught_up = true;
                if frame.cursor < *staged
                    || interest
                        .applied
                        .is_some_and(|applied| applied >= frame.cursor)
                {
                    return Vec::new();
                }
                *staged = frame.cursor;
                vec![SyncAction::Apply {
                    interest_id: frame.interest_id,
                    generation: frame.generation,
                    cursor: frame.cursor,
                    events: Vec::new(),
                }]
            }
        }
    }

    /// Completes a snapshot load: returns `None` for a retired generation, else drains the buffer in cursor order.
    pub fn snapshot_installed(&mut self, interest_id: &str, generation: u64) -> Option<SyncAction> {
        let interest = self.current_mut(interest_id, generation)?;
        let Phase::Loading {
            cut,
            buffer,
            caught_up,
            ..
        } = std::mem::replace(&mut interest.phase, Phase::Live { staged: 0 })
        else {
            return None;
        };
        let last_delta = buffer.keys().next_back().copied().unwrap_or(cut);
        let cursor = last_delta.max(cut).max(caught_up.unwrap_or(0));
        interest.caught_up = caught_up.is_some();
        interest.phase = Phase::Live { staged: cursor };
        Some(SyncAction::Apply {
            interest_id: interest_id.to_owned(),
            generation,
            cursor,
            events: buffer.into_values().filter_map(|d| d.event).collect(),
        })
    }

    /// Marks `cursor` durably applied and returns the acknowledgment, unless the generation was retired meanwhile.
    pub fn committed(
        &mut self,
        interest_id: &str,
        generation: u64,
        cursor: u64,
    ) -> Option<v1::ClientFrame> {
        let interest = self.current_mut(interest_id, generation)?;
        if !matches!(interest.phase, Phase::Live { .. }) {
            return None;
        }
        if interest.applied.is_some_and(|applied| applied >= cursor) {
            return None;
        }
        interest.applied = Some(cursor);
        Some(v1::ClientFrame {
            frame: Some(ClientFrameKind::Ack(v1::AckFrame {
                cursor,
                interest_id: interest_id.to_owned(),
                generation,
            })),
        })
    }
}
