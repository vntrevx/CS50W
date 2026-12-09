//! Browser selection changes share the Lead's startup and mailbox locks. Only a proven runtime
//! binding advances the durable anchor; even a failed replacement never selects the failed child.

mod fresh;

use super::{Chosen, Control, Lead, LeadStart, Lease, Phase, Runtime, Status};
use crate::config::session::{LeadSettings, RuntimeKind};
use crate::omp::catalog::{Catalog, SessionTarget};
use crate::omp::launch::Target;
use crate::omp::transcript::{self, Folder};
use crate::store::host::anchor::Selection;
use crate::store::host::{HostWrite, SessionUpdate};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const IN_PROGRESS: &str = "the Lead is starting, stopping, or changing sessions";

pub(super) enum LaunchPolicy {
    Normal,
    Sidebar {
        model: Option<(String, Option<String>)>,
        expected: Option<String>,
    },
    Restore {
        model: Option<String>,
        expected: String,
    },
}

impl LaunchPolicy {
    pub(super) fn exact(&self) -> bool {
        !matches!(self, Self::Normal)
    }

    pub(super) fn explicit(&self) -> bool {
        matches!(self, Self::Sidebar { .. })
    }

    pub(super) fn model(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Normal => None,
            Self::Sidebar { model, .. } => model.as_ref().map(|(m, t)| (m.as_str(), t.as_deref())),
            Self::Restore { model, .. } => model.as_deref().map(|model| (model, None)),
        }
    }

    pub(super) fn expected_selection(&self) -> Option<Option<String>> {
        match self {
            Self::Normal => None,
            Self::Sidebar { expected, .. } => Some(expected.clone()),
            Self::Restore { expected, .. } => Some(Some(expected.clone())),
        }
    }
}

pub(super) fn lead_cwd(settings: &LeadSettings) -> Result<PathBuf, String> {
    // Never start in the hub's own cwd by default.
    let default = settings.cwd.clone().or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or("no working directory: set [lead] cwd")?;
    let cwd = std::fs::canonicalize(default).map_err(|e| format!("lead cwd: {e}"))?;
    if !cwd.is_dir() {
        return Err("the Lead working directory is not a directory".into());
    }
    Ok(cwd)
}

impl<R: Runtime> Lead<R> {
    /// The durable selection, including a sleeping or cleanly stopped conversation. A live but
    /// unbound child cannot be mistaken for either the previous selection or an empty one.
    pub(crate) async fn selected_session(&self) -> Result<Option<String>, String> {
        let _start = self.starting.try_lock().map_err(|_| IN_PROGRESS)?;
        let selected = self.sidebar_selection().await?;
        Ok(selected.row.and_then(|row| row.session_id))
    }

    pub(crate) async fn with_web_send<T, E>(
        &self,
        room: &str,
        action: impl AsyncFnOnce() -> Result<T, E>,
    ) -> Result<Result<T, E>, String> {
        let _fence = self.sidebar_fence.try_read().map_err(|_| IN_PROGRESS)?;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("the hub is stopping".into());
        }
        let explicit = crate::host::inbox::session_room(room);
        let _start = explicit.map(|_| self.starting.try_lock().map_err(|_| IN_PROGRESS)).transpose()?;
        if let Some(id) = explicit {
            let selected = self.sidebar_selection().await?;
            if selected.row.and_then(|row| row.session_id).as_deref() != Some(id)
                || !matches!(self.phase().0, Phase::Live | Phase::Asleep)
            {
                return Err("that OMP session is no longer active".into());
            }
        }
        Ok(action().await)
    }

    pub(crate) async fn with_session_removal<T>(
        &self,
        id: &str,
        destructive: bool,
        action: impl AsyncFnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _fence = self.sidebar_fence.try_write().map_err(|_| IN_PROGRESS)?;
        let _start = self.starting.try_lock().map_err(|_| IN_PROGRESS)?;
        let selected = self.sidebar_selection().await?;
        if selected.row.as_ref().and_then(|row| row.session_id.as_deref()) == Some(id) {
            return Err("select another OMP session before removing this one".into());
        }
        if destructive {
            let id_for_store = id.to_string();
            let active_lane = self.env.store.read(move |r| {
                Ok(!r.open_records_with_session(&id_for_store)?.is_empty())
            }).await.map_err(|e| e.to_string())?;
            if active_lane {
                return Err("a lane is using that OMP session".into());
            }
            self.require_free_lease(id).await?;
        }
        action().await
    }

    pub(crate) async fn sidebar_create(self: &Arc<Self>, expected: Option<&str>) -> Result<String, String> {
        self.sidebar_start(expected, None).await
    }

    pub(crate) async fn sidebar_open(
        self: &Arc<Self>,
        expected: Option<&str>,
        target: SessionTarget,
    ) -> Result<String, String> {
        self.sidebar_start(expected, Some(target)).await
    }

    /// Control connections may disappear before startup finishes; the manager, not the requesting
    /// socket, owns the stop, startup and possible cleanup through the end of the attempt.
    async fn sidebar_start(
        self: &Arc<Self>,
        expected: Option<&str>,
        target: Option<SessionTarget>,
    ) -> Result<String, String> {
        let lead = Arc::clone(self);
        let expected = expected.map(str::to_owned);
        tokio::spawn(async move { lead.sidebar_switch(expected.as_deref(), target).await })
            .await.map_err(|e| format!("Lead session switch task: {e}"))?
    }

    async fn sidebar_switch(
        self: &Arc<Self>,
        expected: Option<&str>,
        target: Option<SessionTarget>,
    ) -> Result<String, String> {
        let _fence = self.sidebar_fence.try_write().map_err(|_| IN_PROGRESS)?;
        let _start = self.starting.try_lock().map_err(|_| IN_PROGRESS)?;
        if self.shutting_down.load(Ordering::Acquire) || self.recovering() {
            return Err(IN_PROGRESS.into());
        }
        let mut cancel = self.startup_cancel.subscribe();
        self.startup_cancel.send_replace(false);
        let conf = Arc::clone(&self.env.config.borrow());
        let settings = conf.lead.as_ref().ok_or("the hub has no configured Lead")?;
        let selected = self.sidebar_selection().await?;
        let selected_id = selected.row.as_ref().and_then(|row| row.session_id.as_deref());
        if selected_id != expected {
            return Err("the active OMP session changed; refresh the session list".into());
        }
        if let Some(pin) = &settings.session_id
            && target.as_ref().is_none_or(|target| target.id != *pin)
        {
            return Err("[lead] session_id pins a different conversation".into());
        }
        let _flush = self.flushing.try_lock().map_err(|_| "Lead message delivery is in flight")?;
        let current = self.current().filter(|session| session.alive());
        if let (Some(session), Some(target)) = (&current, &target)
            && selected_id == Some(target.id.as_str())
        {
            let snapshot = session.snapshot();
            if snapshot.session_file.as_deref().map(Path::new) != Some(target.path.as_path()) {
                return Err("the live Lead does not match the catalog transcript".into());
            }
            return Ok(target.id.clone());
        }
        self.sidebar_quiet(current.as_deref()).await?;
        let exe = self.admission_for(&conf, 0).await?;
        let cwd = lead_cwd(settings)?;
        let chosen = match &target {
            Some(target) => Some(self.sidebar_resume(target, &cwd, expected).await?),
            None => None,
        };
        let fresh_dir = if chosen.is_none() { Some(self.session_dir()?) } else { None };
        if let Some(id) = selected_id.filter(|_| current.is_none()) {
            self.require_free_lease(id).await?;
            self.check_previous_cleanup(&selected).await?;
        }
        self.sidebar_quiet(current.as_deref()).await?;
        if self.sidebar_selection().await?.row.and_then(|row| row.session_id).as_deref() != expected {
            return Err("the active OMP session changed while preparing the switch".into());
        }
        if *cancel.borrow_and_update() {
            return Err("the Lead session switch was cancelled".into());
        }
        // The empty journal is written before the old Lead stops: a disk or identity failure
        // above must not cost the running conversation, and an abandoned seed is removed below.
        let seed = match &fresh_dir {
            Some(dir) => Some(fresh::create(dir.clone(), cwd.clone()).await?),
            None => None,
        };
        if let Some(session) = current {
            if let Err(error) = self.close_for_sidebar(&session).await {
                if let Some(seed) = &seed {
                    self.discard_unbound_seed(seed, &cwd).await;
                }
                return Err(error);
            }
        }
        let id = if let Some(chosen) = chosen {
            // A competing native process may have taken the lease after the preflight.
            if let Some(target) = &target {
                let latest = Catalog::new(&self.env.state_dir, &cwd).resolve(&target.id).await
                    .map_err(|e| e.to_string())?;
                if !target.same_revision(&latest) {
                    return Err("the OMP catalog entry changed before startup".into());
                }
                self.require_free_lease(&target.id).await?;
            }
            self.launch_chosen(&conf, &exe, chosen).await?
        } else {
            let seed = seed.ok_or("the empty OMP journal was not prepared")?;
            let id = seed.id.clone();
            let chosen = Chosen {
                target: Target::Resume(seed.path.clone()), expected: Some(id.clone()), note: None, cwd: cwd.clone(),
                how: LeadStart::Asked, runtime: None,
                policy: LaunchPolicy::Sidebar { model: None, expected: expected.map(str::to_owned) },
            };
            let result = self.launch_chosen(&conf, &exe, chosen).await;
            if result.is_err() {
                self.discard_unbound_seed(&seed, &cwd).await;
            }
            result?
        };
        *self.restarts() = super::Restarts::default();
        Ok(id)
    }

    async fn sidebar_selection(&self) -> Result<Selection, String> {
        let pin = self.env.config.borrow().lead.as_ref().and_then(|settings| settings.session_id.clone());
        let selected = self.env.store.read(move |r| r.lead_target(pin.as_deref())).await
            .map_err(|e| e.to_string())?;
        if let Some(reason) = &selected.hold {
            return Err(reason.clone());
        }
        let id = selected.row.as_ref().and_then(|row| row.session_id.as_deref());
        if let Some(current) = self.current().filter(|session| session.alive())
            && (id.is_none() || current.snapshot().session_id.as_deref() != id)
        {
            return Err("the Lead's active identity is not proven".into());
        }
        if id.is_none() && selected.ever_bound {
            return Err("no proven Lead session is selected".into());
        }
        Ok(selected)
    }

    async fn sidebar_quiet(&self, current: Option<&R::Session>) -> Result<(), String> {
        if let Some(session) = current {
            session.refresh().await?;
            let snapshot = session.snapshot();
            if !snapshot.fresh || snapshot.status != Status::Idle || !snapshot.dialogs.is_empty() {
                return Err("the Lead must be idle with no dialogs or queued input to switch sessions".into());
            }
            if snapshot.quota_blocked.is_some() {
                return Err("the Lead remains blocked by quota exhaustion".into());
            }
        }
        if self.kept_quota().await?.is_some() {
            return Err("the Lead remains blocked by quota exhaustion".into());
        }
        if self.env.store.read(crate::store::Reads::lead_switch_pending).await.map_err(|e| e.to_string())? {
            return Err("queued messages, unconfirmed deliveries, questions or open lanes prevent switching the Lead session".into());
        }
        Ok(())
    }

    async fn sidebar_resume(&self, target: &SessionTarget, default: &Path, expected: Option<&str>) -> Result<Chosen, String> {
        let hosted = target.is_hosted();
        let latest = Catalog::new(&self.env.state_dir, default).resolve(&target.id).await.map_err(|e| e.to_string())?;
        if !target.same_revision(&latest) {
            return Err("the OMP catalog entry changed while opening it".into());
        }
        let SessionTarget { id, path, root, cwd, .. } = latest;
        let (historical, known) = self.env.store.read({
            let id = id.clone();
            move |r| Ok((r.lead_target(Some(&id))?, r.has_lead_binding(&id)?))
        }).await.map_err(|e| e.to_string())?;
        if known && (historical.row.is_none() || historical.hold.is_some()) {
            return Err("the OMP identity has an ambiguous or held historical Lead binding".into());
        }
        let runtime = if let Some(row) = &historical.row {
            if row.session_file.as_deref().map(Path::new) != Some(path.as_path())
                || Path::new(&row.cwd) != cwd.as_path()
            {
                return Err("the catalog entry conflicts with a proven Lead transcript".into());
            }
            self.check_previous_cleanup(&historical).await?;
            Some(RuntimeKind::from_name(&row.runtime).ok_or("the stored Lead runtime is unavailable")?)
        } else {
            if hosted && cwd.as_path() != default {
                return Err("no proven Lead binding authorizes that original working directory".into());
            }
            None
        };
        self.require_free_lease(&id).await?;
        let saved = transcript::verify_exact(path.clone(), root, id.clone(), Folder::Exactly(cwd)).await
            .map_err(|e| format!("the OMP transcript could not be verified: {e}"))?;
        let model = saved.model.map(|model| (model, None));
        Ok(Chosen {
            target: Target::Resume(path), expected: Some(id), note: None, cwd: saved.cwd,
            how: LeadStart::Resumed, runtime,
            policy: LaunchPolicy::Sidebar { model, expected: expected.map(str::to_owned) },
        })
    }

    async fn discard_unbound_seed(&self, seed: &fresh::Seed, cwd: &Path) {
        // A lost storage acknowledgement or unknown startup cleanup is not permission to delete.
        let Ok(selected) = self.sidebar_selection().await else {
            return;
        };
        if selected.row.and_then(|row| row.session_id).as_ref() == Some(&seed.id)
            || self.require_free_lease(&seed.id).await.is_err()
        {
            return;
        }
        let catalog = Catalog::new(&self.env.state_dir, cwd);
        let removal = async {
            let ticket = catalog.delete_target(&seed.id, &seed.id).await?;
            if ticket.matches_seed(&seed.path, seed.identity, seed.header.as_bytes()) {
                catalog.delete(ticket).await?;
            }
            Ok::<(), crate::omp::catalog::CatalogError>(())
        };
        if let Err(error) = removal.await {
            crate::log::warn("unbound fresh session retained", &[("error", &error)]);
        }
    }

    async fn require_free_lease(&self, id: &str) -> Result<(), String> {
        match self.lease(id).await {
            Lease::Free => Ok(()),
            Lease::Held => Err("the OMP session is still held by a running process".into()),
            Lease::Unknown => Err("the OMP session lease could not be verified".into()),
        }
    }

    async fn close_for_sidebar(&self, session: &R::Session) -> Result<(), String> {
        let handle = session.snapshot().handle.clone();
        self.closing.store(true, Ordering::Release);
        let stop = match session.close(false).await {
            Ok(stop) => stop,
            Err(error) => {
                self.closing.store(false, Ordering::Release);
                return Err(error);
            }
        };
        if !stop.cleanup.confirmed() {
            return Err("the previous Lead could not be proven stopped; its selection was retained".into());
        }
        {
            let mut state = self.state();
            state.session = None;
        }
        self.set_phase(Phase::Stopped, Some("the Lead was stopped for a session switch".into()));
        self.env.store.host(HostWrite::Session(SessionUpdate {
            handle,
            state: Some("stopped".into()),
            stop: Some((stop.how, stop.detail)),
            ..SessionUpdate::default()
        })).await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
