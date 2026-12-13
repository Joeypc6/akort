//! Deterministic in-memory peer implementing every `AkortClient` method against the Atlas fixture.

pub mod atlas;
mod commands;
mod faults;
mod lists;
mod recovery;
mod routing;
mod search;
mod world;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use prost::Message;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

pub use faults::ScenarioInput;

use self::world::{Session, StoredReceipt, World};
use crate::client::{AkortClient, Inbound, Rpc, for_each_unary_rpc};
use crate::v1::client_frame::Frame as ClientFrameKind;
use crate::v1::event::Change;
use crate::{ClientError, staging, v1};

const SESSION_CAPACITY: usize = 4096;

pub(crate) struct Shared {
    pub(crate) world: Mutex<World>,
}

/// Validated command context handed to a handler under the single simulated writer.
pub(crate) struct Ctx {
    pub request_id: String,
    pub target: v1::Target,
    pub expected_revision: u64,
    pub device_id: String,
}

/// A handler's committed result; rejections are returned as `Err(Issue)` before any mutation.
pub(crate) struct Committed {
    pub phase: v1::ReceiptPhase,
    pub result: Option<v1::Ref>,
}

impl Committed {
    pub fn completed(result: v1::Ref) -> Self {
        Self {
            phase: v1::ReceiptPhase::Completed,
            result: Some(result),
        }
    }

    pub fn accepted(result: v1::Ref) -> Self {
        Self {
            phase: v1::ReceiptPhase::Accepted,
            result: Some(result),
        }
    }
}

/// Typed rejection; boxed because `Issue` is large.
pub(crate) type Rejection = Box<v1::Issue>;

pub(crate) type Outcome = Result<Committed, Rejection>;

pub(crate) fn issue(code: v1::IssueCode) -> Rejection {
    Box::new(v1::Issue {
        code: Some(code as i32),
        ..Default::default()
    })
}

pub(crate) fn revision_conflict(current: u64) -> Rejection {
    Box::new(v1::Issue {
        code: Some(v1::IssueCode::RevisionConflict as i32),
        current_revision: Some(current),
        ..Default::default()
    })
}

/// Requires `expected` to equal the entity's current revision.
pub(crate) fn check_revision(expected: u64, current: u64) -> Result<(), Rejection> {
    if expected == current {
        Ok(())
    } else {
        Err(revision_conflict(current))
    }
}

/// The in-memory `AkortClient`. Cloning shares one simulated host.
#[derive(Clone)]
pub struct ShadowBackend {
    shared: Arc<Shared>,
}

/// Development-only fault and clock driver for a `ShadowBackend`; never part of production RPCs.
#[derive(Clone)]
pub struct ShadowControls {
    shared: Arc<Shared>,
}

impl ShadowBackend {
    /// A fresh host seeded with the deterministic Atlas fixture, plus its controls.
    pub fn atlas() -> (Self, ShadowControls) {
        let mut world = World::default();
        atlas::seed(&mut world);
        let shared = Arc::new(Shared {
            world: Mutex::new(world),
        });
        (
            Self {
                shared: shared.clone(),
            },
            ShadowControls { shared },
        )
    }
}

impl ShadowControls {
    pub fn inject(&self, input: ScenarioInput) -> Rpc<()> {
        let shared = self.shared.clone();
        Box::pin(async move { shared.inject(input) })
    }

    /// Acknowledgments received from clients, in arrival order.
    pub fn acks(&self) -> Vec<v1::AckFrame> {
        self.shared.world.lock().acks.clone()
    }

    pub fn head(&self) -> v1::Cursor {
        let world = self.shared.world.lock();
        world.cursor(world.head)
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.shared.world.lock().now
    }

    /// Number of wave wakes delivered since construction.
    pub fn wake_count(&self) -> u64 {
        self.shared.world.lock().wake_count
    }

    /// Committed dispatches per RPC method, excluding idempotent replays.
    pub fn dispatch_count(&self, method: &str) -> u64 {
        self.shared
            .world
            .lock()
            .dispatch_count
            .get(method)
            .copied()
            .unwrap_or(0)
    }

    /// Tool call ID → environment that executed it.
    pub fn tool_executions(&self) -> BTreeMap<String, String> {
        self.shared.world.lock().tool_executions.clone()
    }

    /// Number of live SyncEvents sessions.
    pub fn session_count(&self) -> usize {
        self.shared.world.lock().sessions.len()
    }
}

impl Shared {
    /// Runs one command under the writer: validate identity, dedupe by request ID, apply, record receipt, publish.
    pub(crate) fn command<R: Message>(
        &self,
        method: &'static str,
        request: &R,
        meta: Option<&v1::CommandMeta>,
        apply: impl FnOnce(&mut World, &Ctx) -> Outcome,
    ) -> Result<v1::Receipt, ClientError> {
        let meta = meta.ok_or_else(|| ClientError::InvalidArgument("meta is required".into()))?;
        akort_proto::parse_request_id("meta.client_request_id", &meta.client_request_id)?;
        let target = meta
            .target
            .clone()
            .ok_or_else(|| ClientError::InvalidArgument("meta.target is required".into()))?;
        let ctx = Ctx {
            request_id: meta.client_request_id.clone(),
            target,
            expected_revision: meta.expected_revision,
            device_id: meta.device_id.clone(),
        };
        self.run(method, request, ctx, apply)
    }

    /// Like `command` for explicit envelopes whose `idempotency_key` doubles as `client_request_id`.
    pub(crate) fn keyed<R: Message>(
        &self,
        method: &'static str,
        request: &R,
        key: &str,
        apply: impl FnOnce(&mut World, &Ctx) -> Outcome,
    ) -> Result<v1::Receipt, ClientError> {
        akort_proto::parse_request_id("idempotency_key", key)?;
        let env = self.world.lock().env_id.clone();
        let ctx = Ctx {
            request_id: key.to_owned(),
            target: v1::Target {
                environment_id: env,
                ..Default::default()
            },
            expected_revision: 0,
            device_id: String::new(),
        };
        self.run(method, request, ctx, apply)
    }

    fn run<R: Message>(
        &self,
        method: &'static str,
        request: &R,
        ctx: Ctx,
        apply: impl FnOnce(&mut World, &Ctx) -> Outcome,
    ) -> Result<v1::Receipt, ClientError> {
        let digest = staging::digest(&request.encode_to_vec());
        let mut world = self.world.lock();
        if let Some(stored) = world.receipts.get(&ctx.request_id) {
            if stored.method == method && stored.digest == digest {
                return Ok(stored.receipt.clone());
            }
            let winner = world.r("receipt", &ctx.request_id, stored.receipt.revision);
            return Ok(v1::Receipt {
                client_request_id: ctx.request_id.clone(),
                target: Some(ctx.target.clone()),
                phase: Some(v1::ReceiptPhase::Rejected as i32),
                revision: 0,
                committed_at: Some(world.cursor(world.head)),
                result: None,
                issue: Some(v1::Issue {
                    code: Some(v1::IssueCode::IdempotencyConflict as i32),
                    winner: Some(winner),
                    ..Default::default()
                }),
            });
        }
        let env_ok =
            ctx.target.environment_id.is_empty() || ctx.target.environment_id == world.env_id;
        world.request_id = Some(ctx.request_id.clone());
        let outcome = if env_ok {
            apply(&mut world, &ctx)
        } else {
            Err(issue(v1::IssueCode::NotFound))
        };
        let receipt = match outcome {
            Ok(committed) => {
                *world.dispatch_count.entry(method).or_default() += 1;
                v1::Receipt {
                    client_request_id: ctx.request_id.clone(),
                    target: Some(ctx.target.clone()),
                    phase: Some(committed.phase as i32),
                    revision: committed.result.as_ref().map_or(0, |r| r.revision),
                    committed_at: None,
                    result: committed.result,
                    issue: None,
                }
            }
            Err(issue) => v1::Receipt {
                client_request_id: ctx.request_id.clone(),
                target: Some(ctx.target.clone()),
                phase: Some(v1::ReceiptPhase::Rejected as i32),
                revision: issue.current_revision.unwrap_or(0),
                committed_at: None,
                result: None,
                issue: Some(*issue),
            },
        };
        let mut receipt = receipt;
        let cursor = world.head + 1;
        receipt.committed_at = Some(world.cursor(cursor));
        world.emit(Change::Receipt(receipt.clone()));
        world.request_id = None;
        world.receipts.insert(
            ctx.request_id.clone(),
            StoredReceipt {
                method,
                digest,
                device_id: ctx.device_id.clone(),
                receipt: receipt.clone(),
            },
        );
        if std::mem::take(&mut world.lose_next_reply) {
            return Err(ClientError::Transport("reply lost after commit".into()));
        }
        Ok(receipt)
    }

    pub(crate) fn get_receipt(
        &self,
        query: v1::ReceiptQuery,
    ) -> Result<v1::ReceiptLookup, ClientError> {
        let world = self.world.lock();
        if !query.environment_id.is_empty() && query.environment_id != world.env_id {
            return Err(ClientError::NotFound(format!(
                "environment {}",
                query.environment_id
            )));
        }
        let found = world
            .receipts
            .get(&query.client_request_id)
            .filter(|stored| {
                stored.device_id.is_empty()
                    || query.device_id.is_empty()
                    || stored.device_id == query.device_id
            });
        Ok(v1::ReceiptLookup {
            lookup: Some(match found {
                Some(stored) => v1::receipt_lookup::Lookup::Receipt(stored.receipt.clone()),
                None => v1::receipt_lookup::Lookup::Absent(v1::ReceiptAbsent {
                    client_request_id: query.client_request_id,
                }),
            }),
        })
    }

    fn open_session(self: &Arc<Self>, outbound: ReceiverStream<v1::ClientFrame>) -> Inbound {
        let (tx, rx) = mpsc::channel(SESSION_CAPACITY);
        let session_id = {
            let mut world = self.world.lock();
            world.next_session += 1;
            let id = world.next_session;
            world.sessions.push(Session {
                id,
                tx,
                interests: BTreeMap::new(),
                closed: false,
            });
            id
        };
        let shared = self.clone();
        tokio::spawn(async move {
            let mut outbound = outbound;
            while let Some(frame) = outbound.next().await {
                let mut world = shared.world.lock();
                match frame.frame {
                    Some(ClientFrameKind::Subscribe(subscribe)) => {
                        world.subscribe(session_id, subscribe);
                    }
                    Some(ClientFrameKind::Ack(ack)) => world.acks.push(ack),
                    Some(ClientFrameKind::Close(close)) => world.close_interest(session_id, &close),
                    None => {}
                }
            }
            shared
                .world
                .lock()
                .sessions
                .retain(|session| session.id != session_id);
        });
        Box::pin(ReceiverStream::new(rx))
    }
}

macro_rules! impl_shadow_client {
    ($( $module:ident :: $client:ident { $( $method:ident ( $req:ident ) -> $resp:ident ; )* } )*) => {
        impl AkortClient for ShadowBackend {
            $($(
                fn $method(&self, request: v1::$req) -> Rpc<v1::$resp> {
                    let shared = self.shared.clone();
                    Box::pin(async move { shared.$method(request) })
                }
            )*)*

            fn sync_events(&self, outbound: ReceiverStream<v1::ClientFrame>) -> Rpc<Inbound> {
                let shared = self.shared.clone();
                Box::pin(async move { Ok(shared.open_session(outbound)) })
            }
        }
    };
}
for_each_unary_rpc!(impl_shadow_client);
