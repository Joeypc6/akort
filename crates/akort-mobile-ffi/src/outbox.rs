use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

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

pub struct MobileDeviceStorage {
    dir: Option<PathBuf>,
    state: Mutex<BTreeMap<DeviceScope, ScopedBlob>>,
}

impl MobileDeviceStorage {
    pub fn in_memory() -> Self {
        Self {
            dir: None,
            state: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn file_backed(dir: PathBuf) -> Result<Self, MobileError> {
        fs::create_dir_all(&dir).map_err(|e| MobileError::Storage {
            message: format!("create storage dir {}: {e}", dir.display()),
        })?;
        Ok(Self {
            dir: Some(dir),
            state: Mutex::new(BTreeMap::new()),
        })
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

    fn load_blob(&self, scope: &DeviceScope) -> Result<ScopedBlob, MobileError> {
        let mut guard = self.state.lock();
        if let Some(blob) = guard.get(scope) {
            return Ok(blob.clone());
        }
        let blob = if let Some(dir) = &self.dir {
            let path = Self::scope_file(dir, scope);
            if path.exists() {
                let raw = fs::read(&path).map_err(|e| MobileError::Storage {
                    message: format!("read {}: {e}", path.display()),
                })?;
                serde_json::from_slice(&raw).map_err(|e| MobileError::Storage {
                    message: format!("decode {}: {e}", path.display()),
                })?
            } else {
                ScopedBlob::default()
            }
        } else {
            ScopedBlob::default()
        };
        guard.insert(scope.clone(), blob.clone());
        Ok(blob)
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
        fs::write(&tmp, encoded).map_err(|e| MobileError::Storage {
            message: format!("write {}: {e}", tmp.display()),
        })?;
        fs::rename(&tmp, &path).map_err(|e| MobileError::Storage {
            message: format!("rename to {}: {e}", path.display()),
        })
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
        let mut blob = self.load_blob(scope)?;
        blob.offline_queue.push(entry.clone());
        self.persist_blob(scope, &blob)?;
        self.state.lock().insert(scope.clone(), blob);
        Ok(entry)
    }

    pub fn list_offline_queue(
        &self,
        scope: &DeviceScope,
    ) -> Result<Vec<MobileOutboxEntry>, MobileError> {
        Ok(self.load_blob(scope)?.offline_queue)
    }

    pub fn remove_offline_queue(
        &self,
        scope: &DeviceScope,
        client_request_id: &str,
    ) -> Result<(), MobileError> {
        let mut blob = self.load_blob(scope)?;
        let before = blob.offline_queue.len();
        blob.offline_queue
            .retain(|entry| entry.client_request_id != client_request_id);
        if blob.offline_queue.len() != before {
            self.persist_blob(scope, &blob)?;
            self.state.lock().insert(scope.clone(), blob);
        }
        Ok(())
    }

    pub fn offline_pending_count(&self, scope: &DeviceScope) -> usize {
        self.load_blob(scope)
            .map_or(0, |blob| blob.offline_queue.len())
    }
}

impl DeviceStorage for MobileDeviceStorage {
    fn load(&self, scope: DeviceScope) -> Rpc<LocalState> {
        let result = self
            .load_blob(&scope)
            .map(|blob| blob.to_local_state())
            .map_err(|e| ClientError::DeviceStorage(e.to_string()));
        Box::pin(async move { result })
    }

    fn commit(&self, batch: LocalBatch) -> Rpc<()> {
        let result = (|| {
            let mut blob = self
                .load_blob(&batch.scope)
                .map_err(|e| ClientError::DeviceStorage(e.to_string()))?;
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
            self.persist_blob(&batch.scope, &blob)
                .map_err(|e| ClientError::DeviceStorage(e.to_string()))?;
            self.state.lock().insert(batch.scope, blob);
            Ok(())
        })();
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
