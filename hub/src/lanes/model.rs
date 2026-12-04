//! Live lane model controls and their saved pins.

use std::sync::Arc;

use super::{Lanes, record};
use crate::host::model::ChangeTarget;
use crate::host::{Control, Runtime, Snapshot};

enum Change<'a> {
    Lane(Option<&'a str>),
    Panel {
        handle: &'a str,
        target: ChangeTarget<'a>,
    },
}

impl<R: Runtime> Lanes<R> {
    /// The live processes the ops panel can select, with each lane's key and process handle.
    pub(crate) fn live_model_sessions(&self) -> Vec<(String, Arc<Snapshot>)> {
        self.live_map()
            .iter()
            .filter(|(_, session)| session.alive())
            .map(|(key, session)| (key.clone(), session.snapshot()))
            .collect()
    }

    /// The running process for this lane, if there is one.
    pub(crate) fn live_model_session(&self, key: &str) -> Option<Arc<R::Session>> {
        self.session(key)
    }

    pub(super) async fn set_model(
        &self,
        key: &str,
        revision: Option<&str>,
        selector: &str,
    ) -> Result<String, String> {
        let (model, _) = self
            .change_model(key, selector, Change::Lane(revision))
            .await?;
        Ok(model)
    }

    /// Changes the live conversation the owner selected and saves its verified pin for restarts.
    pub(crate) async fn change_panel_model(
        &self,
        key: &str,
        handle: &str,
        session_id: &str,
        selector: &str,
        authorized: impl Fn() -> bool + Send + Sync,
    ) -> Result<String, String> {
        let target = ChangeTarget {
            session_id,
            authorized: &authorized,
        };
        let (model, thinking) = self
            .change_model(key, selector, Change::Panel { handle, target })
            .await?;
        Ok(match thinking {
            Some(level) => format!("{model}:{level}"),
            None => model,
        })
    }

    /// Keeps the lane turn from the binding check through the verified live change and pin write.
    async fn change_model(
        &self,
        key: &str,
        selector: &str,
        change: Change<'_>,
    ) -> Result<(String, Option<String>), String> {
        if let Some(error) = record::model_error(selector) {
            return Err(error);
        }
        let _turn = self.turn(key).await?;
        let (revision, panel) = match change {
            Change::Lane(revision) => (revision, None),
            Change::Panel { handle, target } => {
                target.authorize()?;
                (None, Some((handle, target)))
            }
        };
        let (mut rec, rev, session) = self.control_session(key, revision).await?;
        if panel.is_some_and(|(handle, _)| session.snapshot().handle != handle) {
            return Err("the lane session changed".into());
        }
        let resolved = session
            .set_model_for(selector, panel.map(|(_, target)| target))
            .await?;
        rec.model = resolved.model();
        rec.thinking = resolved.requested;
        self.save(&rec, Some(rev), None).await.map_err(|error| {
            format!(
                "Live lane model changed to {}. Saving the lane model pin failed ({error}).",
                rec.model
            )
        })?;
        Ok((rec.model, rec.thinking))
    }
}
