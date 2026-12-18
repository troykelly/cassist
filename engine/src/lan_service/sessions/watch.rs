//! Event-driven subscriptions to the stopped session control owner.
use super::*;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc, Weak,
};
use tokio::sync::Notify;

const MAX_WATCHES: usize = 64;
const MAX_PER_CONTROLLER: usize = 4;
const CLEAN: u8 = 0;
const DIRTY: u8 = 1;
const REMOVED: u8 = 2;

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "lowercase", deny_unknown_fields)]
pub(in crate::lan_service) enum WatchScope {
    List {},
    Detail {
        #[serde(rename = "sessionId")]
        session_id: String,
    },
}
impl WatchScope {
    pub(in crate::lan_service) fn valid(&self) -> bool {
        match self {
            Self::List {} => true,
            Self::Detail { session_id } => core::valid_id(session_id),
        }
    }
    pub(in crate::lan_service) fn slot(&self) -> usize {
        usize::from(matches!(self, Self::Detail { .. }))
    }
}

#[derive(Default)]
struct Wake {
    status: AtomicU8,
    notify: Notify,
}
struct Entry {
    controller: ControllerId,
    session: Option<String>,
    wake: Weak<Wake>,
    targets: u64,
    sources: SourceScopes,
}
#[derive(Default)]
pub(super) struct Registry(Vec<Entry>);
impl Registry {
    #[cfg(test)]
    pub(super) fn track_detail_for_fixture(
        &mut self,
        id: &str,
        controller: ControllerId,
    ) -> impl Fn() -> bool {
        let wake = Arc::new(Wake::default());
        self.0.push(Entry {
            controller,
            session: Some(id.to_owned()),
            wake: Arc::downgrade(&wake),
            targets: 1,
            sources: SourceScopes(1),
        });
        move || wake.status.load(Ordering::Acquire) == DIRTY
    }

    pub(super) fn changed(
        &self,
        id: &str,
        authority: &SessionAuthority,
        share: Option<(ControllerId, bool)>,
        before: Option<References>,
        after: Option<References>,
    ) {
        for entry in &self.0 {
            if let Some(session) = &entry.session {
                if session != id {
                    continue;
                }
            }
            let (was_reader, is_reader) = match share {
                Some((reader, shared)) if reader == entry.controller => (!shared, shared),
                Some(_) => continue,
                None => {
                    let visible = authority.visible(entry.controller);
                    (visible, visible)
                }
            };
            let permits = |refs: References| {
                (entry.targets & (1 << refs.target)) != 0 && entry.sources.includes(refs.sources)
            };
            let before = was_reader && before.is_some_and(permits);
            let after = is_reader && after.is_some_and(permits);
            let detail = entry.session.is_some();
            if !(before != after || (detail && after)) {
                continue;
            }
            if let Some(wake) = entry.wake.upgrade() {
                let state = if detail && !after { REMOVED } else { DIRTY };
                // A prior detail unshare stays terminal even if re-shared before
                // the transport task can wake. No payload or delta is queued.
                if wake.status.fetch_max(state, Ordering::AcqRel) < state {
                    wake.notify.notify_one();
                }
            }
        }
    }
}

pub(in crate::lan_service) struct Subscription {
    scope: WatchScope,
    wake: Arc<Wake>,
}
pub(in crate::lan_service) struct ReleaseFence(Arc<Wake>);
impl ReleaseFence {
    pub(in crate::lan_service) fn current(&self) -> bool {
        self.0.status.load(Ordering::Acquire) == CLEAN
    }
}
impl Subscription {
    /// No timer or periodic snapshot. While missing credit only a sticky
    /// authorization removal wakes the transport before its one-shot deadline.
    pub(in crate::lan_service) async fn changed(&self, credit: bool) {
        loop {
            let status = self.wake.status.load(Ordering::Acquire);
            if status == REMOVED || (credit && status == DIRTY) {
                return;
            }
            self.wake.notify.notified().await;
        }
    }

    pub(in crate::lan_service) async fn removal(&self) {
        while !self.revoked() {
            self.wake.notify.notified().await;
        }
    }

    pub(in crate::lan_service) fn revoked(&self) -> bool {
        self.wake.status.load(Ordering::Acquire) == REMOVED
    }

    /// Must have current binding authority from the connection, not the watch ID.
    pub(in crate::lan_service) fn capture(
        &self,
        state: &State,
        user: &Authenticated<'_>,
        controller: ControllerId,
    ) -> Result<serde_json::Value, Problem> {
        let sessions = state
            .sessions
            .as_ref()
            .ok_or(Problem::Unavailable)?
            .lock()
            .map_err(|_| Problem::Unavailable)?;
        if self.revoked() {
            return Err(Problem::NotFound);
        }
        self.wake.status.store(CLEAN, Ordering::Release);
        sessions.watch_projection(user, controller, &self.scope)
    }

    /// Requires authority lock, as do all writes and sharing changes. This
    /// linearizes snapshot release with resource mutations separately from ACK.
    pub(in crate::lan_service) fn release_fence(&self) -> ReleaseFence {
        ReleaseFence(self.wake.clone())
    }
}

pub(in crate::lan_service) fn register(
    state: &State,
    user: &Authenticated<'_>,
    controller: ControllerId,
    scope: WatchScope,
) -> Result<(Subscription, serde_json::Value), Problem> {
    let mut sessions = state
        .sessions
        .as_ref()
        .ok_or(Problem::CapabilityUnsupported)?
        .lock()
        .map_err(|_| Problem::Unavailable)?;
    let value = sessions.watch_projection(user, controller, &scope)?;
    let allows = |targets: &[&str], sources: &[&str]| {
        user.authorize(Operation::ReadResources(Scope {
            targets,
            sources,
            graphs: &[],
        }))
        .is_ok()
    };
    let targets = sessions
        .catalog
        .targets
        .iter()
        .enumerate()
        .fold(0, |bits, (i, id)| {
            bits | (u64::from(allows(&[id], &[])) << i)
        });
    let sources =
        sessions
            .catalog
            .sources
            .iter()
            .fold(SourceScopes::default(), |mut scopes, source| {
                if allows(&[], &[source.id()]) {
                    scopes.insert(source.scope());
                }
                scopes
            });
    let entries = &mut sessions.watches.0;
    entries.retain(|entry| entry.wake.strong_count() != 0);
    if entries.len() >= MAX_WATCHES
        || entries
            .iter()
            .filter(|e| e.controller == controller)
            .count()
            >= MAX_PER_CONTROLLER
    {
        return Err(Problem::RateLimited);
    }
    let wake = Arc::new(Wake::default());
    let session = match &scope {
        WatchScope::List {} => None,
        WatchScope::Detail { session_id } => Some(session_id.clone()),
    };
    entries.push(Entry {
        controller,
        session,
        wake: Arc::downgrade(&wake),
        targets,
        sources,
    });
    Ok((Subscription { scope, wake }, value))
}

impl Sessions {
    fn watch_projection(
        &self,
        user: &Authenticated<'_>,
        controller: ControllerId,
        scope: &WatchScope,
    ) -> Result<serde_json::Value, Problem> {
        match scope {
            WatchScope::List {} => {
                Ok(json!({"scope":"list","sessions":self.list_projection(user)}))
            }
            WatchScope::Detail { session_id } => {
                let s = &self.control.sessions[self.index(session_id).ok_or(Problem::NotFound)?];
                let refs = Self::refs(s);
                self.authorize(user, refs, Some(&s.authority), false)?;
                let hint = self.authorize(user, refs, Some(&s.authority), true).is_ok();
                let revision = tag(&s.id, controller, s.revision, user.binding_revision(), hint);
                Ok(
                    json!({"scope":"detail","revision":revision,"session":self.session_projection(s, controller, hint),"status":Self::status_projection(s, &revision)}),
                )
            }
        }
    }
}
