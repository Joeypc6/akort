use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use akort_client::{
    AppliedCursor, ClientError, DeviceScope, DeviceStorage, LocalBatch, LocalState, PendingIntent,
    Rpc,
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::records::{MobileError, MobileOutboxEntry};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredCursor {
    interest_id: String,
    stream_epoch: String,
    cursor: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredIntent {
    client_request_id: String,
    method: String,
    payload: Vec<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScopedBlob {
    cursors: BTreeMap<String, StoredCursor>,
    intents: BTreeMap<String, StoredIntent>,
    offline_queue: Vec<MobileOutboxEntry>,
}

impl ScopedBlob {
    fn to_local_state(&self) -> LocalState {
        LocalState {
            cursors: self
                .cursors
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        AppliedCursor {
                            interest_id: v.interest_id.clone(),
                            stream_epoch: v.stream_epoch.clone(),
                            cursor: v.cursor,
                        },
                    )
                })
                .collect(),
            intents: self
                .intents
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        PendingIntent {
                            client_request_id: v.client_request_id.clone(),
                            method: v.method.clone(),
                            payload: v.payload.clone(),
                        },
                    )
                })
                .collect(),
        }
    }
}

type ScopeLock = Arc<Mutex<Option<ScopedBlob>>>;

pub struct MobileDeviceStorage {
    dir: Option<PathBuf>,
    scopes: Mutex<BTreeMap<DeviceScope, ScopeLock>>,
}

impl MobileDeviceStorage {
    pub fn in_memory() -> Self {
        Self {
            dir: None,
            scopes: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn file_backed(dir: PathBuf) -> Result<Self, MobileError> {
        fs::create_dir_all(&dir).map_err(|e| MobileError::Storage {
            message: format!("create storage dir {}: {e}", dir.display()),
        })?;
        Ok(Self {
            dir: Some(dir),
            scopes: Mutex::new(BTreeMap::new()),
        })
    }

    fn scope_lock(&self, scope: &DeviceScope) -> ScopeLock {
        self.scopes
            .lock()
            .entry(scope.clone())
            .or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone()
    }

    fn scope_file(dir: &Path, scope: &DeviceScope) -> PathBuf {
        let key = format!(
            "{}__{}__{}",
            sanitize(&scope.environment_id),
            sanitize(&scope.principal_id),
            sanitize(&scope.device_id)
        );
        dir.join(format!("{key}.json"))
    }

    fn read_scope_from_disk(&self, scope: &DeviceScope) -> Result<ScopedBlob, MobileError> {
        let Some(dir) = &self.dir else {
            return Ok(ScopedBlob::default());
        };
        let path = Self::scope_file(dir, scope);
        if !path.exists() {
            return Ok(ScopedBlob::default());
        }
        let raw = fs::read(&path).map_err(|e| MobileError::Storage {
            message: format!("read {}: {e}", path.display()),
        })?;
        serde_json::from_slice(&raw).map_err(|e| MobileError::Storage {
            message: format!("decode {}: {e}", path.display()),
        })
    }

    fn read_blob<T>(
        &self,
        scope: &DeviceScope,
        f: impl FnOnce(&ScopedBlob) -> T,
    ) -> Result<T, MobileError> {
        let lock = self.scope_lock(scope);
        let mut slot = lock.lock();
        if slot.is_none() {
            *slot = Some(self.read_scope_from_disk(scope)?);
        }
        let blob = slot.as_ref().ok_or_else(|| MobileError::Internal {
            message: "scope slot unexpectedly empty".to_owned(),
        })?;
        Ok(f(blob))
    }

    fn update_blob<T>(
        &self,
        scope: &DeviceScope,
        mutate: impl FnOnce(&mut ScopedBlob) -> (bool, T),
    ) -> Result<T, MobileError> {
        let lock = self.scope_lock(scope);
        let mut slot = lock.lock();
        let mut blob = match slot.as_ref() {
            Some(cached) => cached.clone(),
            None => self.read_scope_from_disk(scope)?,
        };
        let (dirty, output) = mutate(&mut blob);
        if dirty {
            self.persist_blob(scope, &blob)?;
        }
        *slot = Some(blob);
        Ok(output)
    }

    fn persist_blob(&self, scope: &DeviceScope, blob: &ScopedBlob) -> Result<(), MobileError> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let path = Self::scope_file(dir, scope);
        let tmp = dir.join(format!(".tmp-{}.json", Uuid::now_v7()));
        let encoded = serde_json::to_vec(blob).map_err(|e| MobileError::Storage {
            message: format!("encode outbox: {e}"),
        })?;
        if let Err(e) = fs::write(&tmp, encoded) {
            let _ = fs::remove_file(&tmp);
            return Err(MobileError::Storage {
                message: format!("write {}: {e}", tmp.display()),
            });
        }
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(MobileError::Storage {
                message: format!("rename to {}: {e}", path.display()),
            });
        }
        Ok(())
    }

    pub fn enqueue_offline_queue(
        &self,
        scope: &DeviceScope,
        thread_id: &str,
        body: &str,
    ) -> Result<MobileOutboxEntry, MobileError> {
        if thread_id.trim().is_empty() {
            return Err(MobileError::InvalidArgument {
                message: "thread_id must not be empty".to_owned(),
            });
        }
        if body.trim().is_empty() {
            return Err(MobileError::InvalidArgument {
                message: "message body must not be empty".to_owned(),
            });
        }
        let entry = MobileOutboxEntry {
            client_request_id: Uuid::now_v7().to_string(),
            thread_id: thread_id.to_owned(),
            body: body.to_owned(),
            created_at_ms: Utc::now().timestamp_millis(),
            environment_id: scope.environment_id.clone(),
            device_id: scope.device_id.clone(),
        };
        self.update_blob(scope, |blob| {
            blob.offline_queue.push(entry.clone());
            (true, entry)
        })
    }

    pub fn list_offline_queue(
        &self,
        scope: &DeviceScope,
    ) -> Result<Vec<MobileOutboxEntry>, MobileError> {
        self.read_blob(scope, |blob| blob.offline_queue.clone())
    }

    pub fn remove_offline_queue(
        &self,
        scope: &DeviceScope,
        client_request_id: &str,
    ) -> Result<(), MobileError> {
        self.update_blob(scope, |blob| {
            let before = blob.offline_queue.len();
            blob.offline_queue
                .retain(|entry| entry.client_request_id != client_request_id);
            (blob.offline_queue.len() != before, ())
        })
    }

    /// Forgets one request everywhere this scope kept it, in a single write: its queued message and its
    /// persisted intent share a `client_request_id`, and half a discard would resurrect it.
    pub fn discard_request(
        &self,
        scope: &DeviceScope,
        client_request_id: &str,
    ) -> Result<bool, MobileError> {
        self.update_blob(scope, |blob| {
            let queued = blob.offline_queue.len();
            blob.offline_queue
                .retain(|entry| entry.client_request_id != client_request_id);
            let intent = blob.intents.remove(client_request_id).is_some();
            let found = blob.offline_queue.len() != queued || intent;
            (found, found)
        })
    }

    pub fn offline_pending_count(&self, scope: &DeviceScope) -> usize {
        self.read_blob(scope, |blob| blob.offline_queue.len())
            .unwrap_or(0)
    }
}

impl DeviceStorage for MobileDeviceStorage {
    fn load(&self, scope: DeviceScope) -> Rpc<LocalState> {
        let result = self
            .read_blob(&scope, ScopedBlob::to_local_state)
            .map_err(|e| ClientError::DeviceStorage(e.to_string()));
        Box::pin(async move { result })
    }

    fn commit(&self, batch: LocalBatch) -> Rpc<()> {
        let result = self
            .update_blob(&batch.scope, |blob| {
                let dirty = !batch.put_cursors.is_empty()
                    || !batch.put_intents.is_empty()
                    || !batch.remove_intents.is_empty();
                for cursor in batch.put_cursors {
                    blob.cursors.insert(
                        cursor.interest_id.clone(),
                        StoredCursor {
                            interest_id: cursor.interest_id,
                            stream_epoch: cursor.stream_epoch,
                            cursor: cursor.cursor,
                        },
                    );
                }
                for intent in batch.put_intents {
                    blob.intents.insert(
                        intent.client_request_id.clone(),
                        StoredIntent {
                            client_request_id: intent.client_request_id,
                            method: intent.method,
                            payload: intent.payload,
                        },
                    );
                }
                for id in batch.remove_intents {
                    blob.intents.remove(&id);
                }
                (dirty, ())
            })
            .map_err(|e| ClientError::DeviceStorage(e.to_string()));
        Box::pin(async move { result })
    }
}

pub fn reject_offline_action(action: &str) -> MobileError {
    MobileError::OfflineActionForbidden {
        action: action.to_owned(),
    }
}

fn sanitize(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
