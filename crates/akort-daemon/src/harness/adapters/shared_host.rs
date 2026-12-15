//! Protocol-agnostic supervisor for one shared runtime daemon per `(adapter_key, account_key)`.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::Io;
use crate::harness::pool::{PoolError, ReattachRefused, SessionBinding};

/// A freshly started host process and the reconnectable endpoint that names it.
pub struct StartedHost<H> {
    pub handle: H,
    pub control_channel_uri: String,
}

/// A session binding as the live host stores it beside the provider session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBinding {
    pub binding: SessionBinding,
    /// Set once the host created a session tagged with the binding's token, even if the daemon never learned the id.
    pub external_session_id: Option<String>,
}

/// Protocol half of a shared host; hosts are detached UDS/TCP endpoints that outlive akortd, never die-with-parent stdio.
pub trait HostLauncher: Send + Sync {
    type Handle: Send + Sync + 'static;

    /// Starts a host for `account_key`; the returned URI must be unique to `instance_id` and reachable by `connect`.
    fn start<'a>(
        &'a self,
        account_key: &'a str,
        instance_id: &'a str,
    ) -> Io<'a, Result<StartedHost<Self::Handle>, PoolError>>;

    /// Attaches to a host already running at `control_channel_uri`; fails when none answers there.
    fn connect<'a>(
        &'a self,
        control_channel_uri: &'a str,
    ) -> Io<'a, Result<Self::Handle, PoolError>>;

    fn is_alive(&self, handle: &Self::Handle) -> bool;

    fn stop<'a>(&'a self, handle: &'a Self::Handle) -> Io<'a, Result<(), PoolError>>;

    /// Durably records `binding` host-side; called before the session RPC, which must tag the session with its token.
    fn write_binding<'a>(
        &'a self,
        handle: &'a Self::Handle,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<(), PoolError>>;

    /// Every binding the live host holds, with the external id of the session tagged by each token.
    fn bindings<'a>(
        &'a self,
        handle: &'a Self::Handle,
    ) -> Io<'a, Result<Vec<HostBinding>, PoolError>>;

    fn remove_binding<'a>(
        &'a self,
        handle: &'a Self::Handle,
        session_bind_token: &'a str,
    ) -> Io<'a, Result<(), PoolError>>;
}

/// One live host instance; its bindings live on the host, not here.
pub struct HostInstance<H> {
    pub control_channel_uri: String,
    pub handle: H,
}

/// The live host and session a reattach handshake proved.
pub struct ReattachTarget<H> {
    pub instance: Arc<HostInstance<H>>,
    pub external_session_id: String,
}

/// `lock` serialises start, connect, replace, remove and binding changes for one account.
struct Slot<H> {
    lock: tokio::sync::Mutex<Option<Arc<HostInstance<H>>>>,
}

impl<H> Default for Slot<H> {
    fn default() -> Self {
        Self {
            lock: tokio::sync::Mutex::new(None),
        }
    }
}

/// Lazily starts or reconnects one host per account and replaces it when the launcher reports it dead.
pub struct SharedHostSupervisor<L: HostLauncher> {
    launcher: L,
    slots: Mutex<BTreeMap<String, Arc<Slot<L::Handle>>>>,
    restarts: Mutex<BTreeMap<String, u32>>,
}

impl<L: HostLauncher> SharedHostSupervisor<L> {
    pub fn new(launcher: L) -> Self {
        Self {
            launcher,
            slots: Mutex::new(BTreeMap::new()),
            restarts: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn launcher(&self) -> &L {
        &self.launcher
    }

    fn slot(&self, account_key: &str) -> Arc<Slot<L::Handle>> {
        self.slots
            .lock()
            .entry(account_key.to_owned())
            .or_default()
            .clone()
    }

    /// The account's live host, starting one (or replacing a crashed one) if needed.
    pub async fn ensure(
        &self,
        account_key: &str,
    ) -> Result<Arc<HostInstance<L::Handle>>, PoolError> {
        let slot = self.slot(account_key);
        let mut current = slot.lock.lock().await;
        if let Some(instance) = current.as_ref() {
            if self.launcher.is_alive(&instance.handle) {
                return Ok(instance.clone());
            }
            if let Err(error) = self.launcher.stop(&instance.handle).await {
                tracing::warn!(account_key, %error, "could not stop a dead shared host");
            }
            *current = None;
            *self
                .restarts
                .lock()
                .entry(account_key.to_owned())
                .or_default() += 1;
        }
        let instance_id = uuid::Uuid::now_v7().to_string();
        let started = self.launcher.start(account_key, &instance_id).await?;
        if started.control_channel_uri.is_empty() {
            if let Err(error) = self.launcher.stop(&started.handle).await {
                tracing::warn!(account_key, %error, "could not stop an unpublishable shared host");
            }
            return Err(PoolError::Launch(
                "shared host returned no control channel".into(),
            ));
        }
        let instance = Arc::new(HostInstance {
            control_channel_uri: started.control_channel_uri,
            handle: started.handle,
        });
        *current = Some(instance.clone());
        Ok(instance)
    }

    /// Records `binding` on the account's current host before the session RPC; refuses a binding for another host.
    pub async fn reserve_binding(
        &self,
        account_key: &str,
        binding: &SessionBinding,
    ) -> Result<(), PoolError> {
        let slot = self.slot(account_key);
        let current = slot.lock.lock().await;
        let instance = current
            .as_ref()
            .filter(|instance| self.launcher.is_alive(&instance.handle))
            .filter(|instance| {
                binding.control_channel_uri.as_deref() == Some(&instance.control_channel_uri)
            })
            .ok_or_else(|| {
                PoolError::BindingMismatch("binding names a host that is not current".into())
            })?;
        self.launcher.write_binding(&instance.handle, binding).await
    }

    /// Attempt-bound reattach verified against the live host; a fresh supervisor connects to `binding`'s URI and publishes it only once the binding verifies.
    pub async fn reattach(
        &self,
        account_key: &str,
        binding: &SessionBinding,
    ) -> Result<ReattachTarget<L::Handle>, ReattachRefused> {
        let uri = binding
            .control_channel_uri
            .as_deref()
            .ok_or(ReattachRefused::NotReconnectable)?;
        let slot = self.slot(account_key);
        let mut current = slot.lock.lock().await;
        let live = current
            .as_ref()
            .filter(|instance| self.launcher.is_alive(&instance.handle))
            .cloned();
        let (instance, connected) = match live {
            Some(instance) if instance.control_channel_uri == uri => (instance, false),
            Some(_) => return Err(ReattachRefused::Mismatch),
            None => {
                let handle = self
                    .launcher
                    .connect(uri)
                    .await
                    .map_err(|_| ReattachRefused::Mismatch)?;
                let instance = Arc::new(HostInstance {
                    control_channel_uri: uri.to_owned(),
                    handle,
                });
                (instance, true)
            }
        };
        let external_session_id = self
            .launcher
            .bindings(&instance.handle)
            .await
            .map_err(|_| ReattachRefused::Mismatch)?
            .into_iter()
            .find(|held| held.binding == *binding)
            .and_then(|held| held.external_session_id)
            .ok_or(ReattachRefused::Mismatch)?;
        if connected {
            *current = Some(instance.clone());
        }
        Ok(ReattachTarget {
            instance,
            external_session_id,
        })
    }

    /// Drops `binding` from the live host only if the host holds that exact token at that generation.
    pub async fn unbind(
        &self,
        account_key: &str,
        binding: &SessionBinding,
    ) -> Result<bool, PoolError> {
        let slot = self.slot(account_key);
        let current = slot.lock.lock().await;
        let Some(instance) = current.as_ref() else {
            return Ok(false);
        };
        let held = self.launcher.bindings(&instance.handle).await?;
        let matches = held.iter().any(|held| {
            held.binding.session_bind_token == binding.session_bind_token
                && held.binding.session_gen == binding.session_gen
        });
        if matches {
            self.launcher
                .remove_binding(&instance.handle, &binding.session_bind_token)
                .await?;
        }
        Ok(matches)
    }

    /// Stops and detaches the account's host while holding its slot, so no `ensure` or reattach interleaves.
    pub async fn remove(&self, account_key: &str) -> Result<bool, PoolError> {
        let Some(slot) = self.slots.lock().get(account_key).cloned() else {
            return Ok(false);
        };
        let mut current = slot.lock.lock().await;
        let Some(instance) = current.as_ref() else {
            return Ok(false);
        };
        self.launcher.stop(&instance.handle).await?;
        *current = None;
        Ok(true)
    }

    pub fn restarts(&self, account_key: &str) -> u32 {
        self.restarts.lock().get(account_key).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use tokio::sync::Notify;

    use super::*;
    use crate::harness::pool::{Prepared, new_bind_token};

    /// Hosts that outlive any one supervisor, as detached UDS hosts outlive akortd.
    #[derive(Default)]
    struct World {
        hosts: Mutex<BTreeMap<String, Arc<FakeHost>>>,
    }

    #[derive(Default)]
    struct FakeHost {
        alive: AtomicBool,
        bindings: Mutex<Vec<HostBinding>>,
    }

    impl World {
        /// The provider accepting a session RPC that carried `token`.
        fn accept_session(&self, uri: &str, token: &str, external_session_id: &str) {
            let host = self.hosts.lock().get(uri).cloned().unwrap();
            for held in host.bindings.lock().iter_mut() {
                if held.binding.session_bind_token == token {
                    held.external_session_id = Some(external_session_id.into());
                }
            }
        }

        fn crash(&self, uri: &str) {
            self.hosts.lock()[uri].alive.store(false, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct FakeLauncher {
        world: Arc<World>,
        starts: AtomicU32,
        stops: AtomicU32,
        fail_next: AtomicBool,
        empty_uri: AtomicBool,
        stop_gate: Option<Arc<Notify>>,
    }

    impl FakeLauncher {
        fn on(world: &Arc<World>) -> Self {
            Self {
                world: world.clone(),
                ..Self::default()
            }
        }
    }

    impl HostLauncher for FakeLauncher {
        type Handle = Arc<FakeHost>;

        fn start<'a>(
            &'a self,
            account_key: &'a str,
            instance_id: &'a str,
        ) -> Io<'a, Result<StartedHost<Arc<FakeHost>>, PoolError>> {
            Box::pin(async move {
                if self.fail_next.swap(false, Ordering::SeqCst) {
                    return Err(PoolError::Launch("boom".into()));
                }
                self.starts.fetch_add(1, Ordering::SeqCst);
                let uri = match self.empty_uri.swap(false, Ordering::SeqCst) {
                    true => String::new(),
                    false => format!("uds:///run/{account_key}/{instance_id}.sock"),
                };
                let host = Arc::new(FakeHost {
                    alive: AtomicBool::new(true),
                    ..FakeHost::default()
                });
                self.world.hosts.lock().insert(uri.clone(), host.clone());
                Ok(StartedHost {
                    handle: host,
                    control_channel_uri: uri,
                })
            })
        }

        fn connect<'a>(&'a self, uri: &'a str) -> Io<'a, Result<Arc<FakeHost>, PoolError>> {
            Box::pin(async move {
                self.world
                    .hosts
                    .lock()
                    .get(uri)
                    .filter(|host| host.alive.load(Ordering::SeqCst))
                    .cloned()
                    .ok_or_else(|| PoolError::Launch(format!("no host at {uri}")))
            })
        }

        fn is_alive(&self, handle: &Arc<FakeHost>) -> bool {
            handle.alive.load(Ordering::SeqCst)
        }

        fn stop<'a>(&'a self, handle: &'a Arc<FakeHost>) -> Io<'a, Result<(), PoolError>> {
            Box::pin(async move {
                if let Some(gate) = &self.stop_gate {
                    gate.notified().await;
                }
                handle.alive.store(false, Ordering::SeqCst);
                self.stops.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }

        fn write_binding<'a>(
            &'a self,
            handle: &'a Arc<FakeHost>,
            binding: &'a SessionBinding,
        ) -> Io<'a, Result<(), PoolError>> {
            Box::pin(async move {
                handle.bindings.lock().push(HostBinding {
                    binding: binding.clone(),
                    external_session_id: None,
                });
                Ok(())
            })
        }

        fn bindings<'a>(
            &'a self,
            handle: &'a Arc<FakeHost>,
        ) -> Io<'a, Result<Vec<HostBinding>, PoolError>> {
            Box::pin(async move { Ok(handle.bindings.lock().clone()) })
        }

        fn remove_binding<'a>(
            &'a self,
            handle: &'a Arc<FakeHost>,
            token: &'a str,
        ) -> Io<'a, Result<(), PoolError>> {
            Box::pin(async move {
                handle
                    .bindings
                    .lock()
                    .retain(|held| held.binding.session_bind_token != token);
                Ok(())
            })
        }
    }

    fn supervisor(world: &Arc<World>) -> SharedHostSupervisor<FakeLauncher> {
        SharedHostSupervisor::new(FakeLauncher::on(world))
    }

    fn binding_on(host: &HostInstance<Arc<FakeHost>>, session_gen: i64) -> SessionBinding {
        SessionBinding {
            resume_attempt_id: format!("attempt-{session_gen}"),
            session_gen,
            ..SessionBinding::fresh(Prepared {
                control_channel_uri: Some(host.control_channel_uri.clone()),
            })
        }
    }

    #[tokio::test]
    async fn starts_lazily_once_per_account() {
        let supervisor = supervisor(&Arc::default());
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 0);
        let a1 = supervisor.ensure("acct-a").await.unwrap();
        let a2 = supervisor.ensure("acct-a").await.unwrap();
        let b = supervisor.ensure("acct-b").await.unwrap();
        assert!(Arc::ptr_eq(&a1, &a2));
        assert_ne!(a1.control_channel_uri, b.control_channel_uri);
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_ensure_starts_one_host() {
        let supervisor = supervisor(&Arc::default());
        let (a, b) = tokio::join!(supervisor.ensure("acct"), supervisor.ensure("acct"));
        assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn crashed_host_restarts_with_a_new_uri_and_old_bindings_never_reattach() {
        let world = Arc::default();
        let supervisor = supervisor(&world);
        let old = supervisor.ensure("acct").await.unwrap();
        let binding = binding_on(&old, 1);
        supervisor.reserve_binding("acct", &binding).await.unwrap();
        world.accept_session(&old.control_channel_uri, &binding.session_bind_token, "s1");
        world.crash(&old.control_channel_uri);
        let new = supervisor.ensure("acct").await.unwrap();
        assert_ne!(old.control_channel_uri, new.control_channel_uri);
        assert_eq!(supervisor.restarts("acct"), 1);
        assert_eq!(supervisor.launcher().stops.load(Ordering::SeqCst), 1);
        assert!(matches!(
            supervisor.reattach("acct", &binding).await,
            Err(ReattachRefused::Mismatch)
        ));
    }

    #[tokio::test]
    async fn failed_start_leaves_no_host_and_retries() {
        let supervisor = supervisor(&Arc::default());
        supervisor
            .launcher()
            .fail_next
            .store(true, Ordering::SeqCst);
        assert!(matches!(
            supervisor.ensure("acct").await,
            Err(PoolError::Launch(_))
        ));
        assert!(supervisor.ensure("acct").await.is_ok());
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn fresh_supervisor_reattaches_a_session_accepted_before_the_daemon_recorded_it() {
        let world = Arc::default();
        let first = supervisor(&world);
        let host = first.ensure("acct").await.unwrap();
        let binding = binding_on(&host, 2);
        first.reserve_binding("acct", &binding).await.unwrap();
        world.accept_session(&host.control_channel_uri, &binding.session_bind_token, "s1");
        drop(first);

        let fresh = supervisor(&world);
        let target = fresh.reattach("acct", &binding).await.unwrap();
        assert_eq!(target.external_session_id, "s1");
        assert_eq!(
            target.instance.control_channel_uri,
            host.control_channel_uri
        );
        let ensured = fresh.ensure("acct").await.unwrap();
        assert!(Arc::ptr_eq(&ensured, &target.instance));
        assert_eq!(fresh.launcher().starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn reattach_refuses_any_binding_mismatch_or_unaccepted_session() {
        let world = Arc::default();
        let first = supervisor(&world);
        let host = first.ensure("acct").await.unwrap();
        let accepted = binding_on(&host, 2);
        let reserved_only = binding_on(&host, 3);
        first.reserve_binding("acct", &accepted).await.unwrap();
        first.reserve_binding("acct", &reserved_only).await.unwrap();
        world.accept_session(
            &host.control_channel_uri,
            &accepted.session_bind_token,
            "s1",
        );

        let fresh = supervisor(&world);
        let refused = [
            SessionBinding {
                session_bind_token: new_bind_token(),
                ..accepted.clone()
            },
            SessionBinding {
                session_gen: 3,
                ..accepted.clone()
            },
            SessionBinding {
                resume_attempt_id: "other".into(),
                ..accepted.clone()
            },
            SessionBinding {
                control_channel_uri: Some("uds:///run/acct/gone.sock".into()),
                ..accepted.clone()
            },
            reserved_only,
        ];
        for binding in refused {
            assert!(
                matches!(
                    fresh.reattach("acct", &binding).await,
                    Err(ReattachRefused::Mismatch)
                ),
                "{binding:?}"
            );
        }
        assert!(matches!(
            fresh
                .reattach(
                    "acct",
                    &SessionBinding {
                        control_channel_uri: None,
                        ..accepted.clone()
                    }
                )
                .await,
            Err(ReattachRefused::NotReconnectable)
        ));
        assert!(fresh.reattach("acct", &accepted).await.is_ok());
    }

    #[tokio::test]
    async fn reserve_binding_refuses_a_host_that_is_not_current() {
        let world = Arc::default();
        let supervisor = supervisor(&world);
        let host = supervisor.ensure("acct").await.unwrap();
        let stale = SessionBinding {
            control_channel_uri: Some("uds:///run/acct/replaced.sock".into()),
            ..binding_on(&host, 1)
        };
        assert!(matches!(
            supervisor.reserve_binding("acct", &stale).await,
            Err(PoolError::BindingMismatch(_))
        ));
        assert!(host.handle.bindings.lock().is_empty());
    }

    #[tokio::test]
    async fn unbind_requires_token_and_generation() {
        let world = Arc::default();
        let supervisor = supervisor(&world);
        let host = supervisor.ensure("acct").await.unwrap();
        let binding = binding_on(&host, 2);
        supervisor.reserve_binding("acct", &binding).await.unwrap();
        let older = SessionBinding {
            session_gen: 1,
            ..binding.clone()
        };
        let other = SessionBinding {
            session_bind_token: new_bind_token(),
            ..binding.clone()
        };
        assert_eq!(supervisor.unbind("acct", &older).await, Ok(false));
        assert_eq!(supervisor.unbind("acct", &other).await, Ok(false));
        assert_eq!(host.handle.bindings.lock().len(), 1);
        assert_eq!(supervisor.unbind("acct", &binding).await, Ok(true));
        assert!(host.handle.bindings.lock().is_empty());
    }

    #[tokio::test]
    async fn removed_host_is_stopped_not_reattachable_and_restarts_fresh() {
        let world = Arc::default();
        let supervisor = supervisor(&world);
        let host = supervisor.ensure("acct").await.unwrap();
        let binding = binding_on(&host, 1);
        supervisor.reserve_binding("acct", &binding).await.unwrap();
        world.accept_session(&host.control_channel_uri, &binding.session_bind_token, "s1");
        assert_eq!(supervisor.remove("acct").await, Ok(true));
        assert!(!host.handle.alive.load(Ordering::SeqCst));
        assert!(matches!(
            supervisor.reattach("acct", &binding).await,
            Err(ReattachRefused::Mismatch)
        ));
        let fresh = supervisor.ensure("acct").await.unwrap();
        assert_ne!(fresh.control_channel_uri, host.control_channel_uri);
        assert_eq!(supervisor.restarts("acct"), 0);
        assert_eq!(supervisor.remove("nobody").await, Ok(false));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ensure_waits_for_an_in_flight_remove_to_finish_stopping() {
        let gate = Arc::new(Notify::new());
        let world = Arc::default();
        let supervisor = Arc::new(SharedHostSupervisor::new(FakeLauncher {
            stop_gate: Some(gate.clone()),
            ..FakeLauncher::on(&world)
        }));
        let old = supervisor.ensure("acct").await.unwrap();
        let removing = tokio::spawn({
            let supervisor = supervisor.clone();
            async move { supervisor.remove("acct").await }
        });
        tokio::task::yield_now().await;
        let ensuring = tokio::spawn({
            let supervisor = supervisor.clone();
            async move {
                supervisor
                    .ensure("acct")
                    .await
                    .map(|host| host.control_channel_uri.clone())
            }
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            !ensuring.is_finished(),
            "ensure interleaved with a stopping remove"
        );
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 1);
        gate.notify_one();
        assert_eq!(removing.await.unwrap(), Ok(true));
        let replacement = ensuring.await.unwrap().unwrap();
        assert_ne!(replacement, old.control_channel_uri);
        assert_eq!(supervisor.launcher().starts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_connected_host_is_published_only_after_the_binding_verifies() {
        let world = Arc::default();
        let first = supervisor(&world);
        let host = first.ensure("acct").await.unwrap();
        let accepted = binding_on(&host, 2);
        first.reserve_binding("acct", &accepted).await.unwrap();
        world.accept_session(
            &host.control_channel_uri,
            &accepted.session_bind_token,
            "s1",
        );

        let other = first.ensure("acct-b").await.unwrap();

        let fresh = supervisor(&world);
        let unverified = SessionBinding {
            session_bind_token: new_bind_token(),
            control_channel_uri: Some(other.control_channel_uri.clone()),
            ..accepted.clone()
        };
        assert!(matches!(
            fresh.reattach("acct", &unverified).await,
            Err(ReattachRefused::Mismatch)
        ));
        let target = fresh.reattach("acct", &accepted).await.unwrap();
        assert_eq!(
            target.instance.control_channel_uri,
            host.control_channel_uri
        );
    }

    #[tokio::test]
    async fn a_started_host_without_a_uri_is_stopped_not_leaked() {
        let supervisor = supervisor(&Arc::default());
        supervisor
            .launcher()
            .empty_uri
            .store(true, Ordering::SeqCst);
        assert!(matches!(
            supervisor.ensure("acct").await,
            Err(PoolError::Launch(_))
        ));
        assert_eq!(supervisor.launcher().stops.load(Ordering::SeqCst), 1);
        assert!(supervisor.ensure("acct").await.is_ok());
    }
}
