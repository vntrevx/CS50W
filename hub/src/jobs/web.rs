//! A browser can inspect any configured job but run a dry tick only for natively local checks.

use serde::Serialize;

use super::{Jobs, JobsError};
use crate::config::{Config, Destination, Job, Owner, Work};

#[derive(Debug, Serialize)]
pub(crate) struct JobPreview {
    kind: &'static str,
    trigger: String,
    mode: PreviewMode,
    event_count: usize,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewMode {
    Configuration,
    DryRun,
}

// No shell, provider, repository, or user-supplied checker is executed for these kinds.
const fn local_diagnostic(job: &Job) -> bool {
    matches!(job.work, Work::Owner(Owner::Health(_) | Owner::Pressure(_)))
}

/// Resuming a schedule must be safe even when its next tick is *not* a dry run. In particular,
/// a local diagnostic must not run a destination command or send an external notification.
pub(super) fn can_enable(config: &Config, job: &Job) -> bool {
    job.enabled
        && local_diagnostic(job)
        && (job.dry_run
            || job.destinations.iter().all(|name| {
                matches!(config.destination(name), Some(Destination::Web { .. }))
            }))
}

impl Jobs {
    pub(crate) async fn web_job_preview(&self, name: &str) -> Result<JobPreview, JobsError> {
        let config = self.ctx.config();
        let job = config
            .jobs
            .get(name)
            .ok_or_else(|| JobsError::NotFound(name.into()))?;
        let (mode, event_count) = if local_diagnostic(job) {
            (PreviewMode::DryRun, self.run_dry_job(job).await?.len())
        } else {
            (PreviewMode::Configuration, 0)
        };
        Ok(JobPreview {
            kind: job.kind(),
            trigger: job.trigger.canonical(),
            mode,
            event_count,
        })
    }

    pub(crate) async fn web_job_enable(&self, name: &str, ack: bool) -> Result<(), JobsError> {
        let config = self.ctx.config();
        let job = config
            .jobs
            .get(name)
            .ok_or_else(|| JobsError::NotFound(name.into()))?;
        if !can_enable(&config, job) {
            return Err(JobsError::Refused(format!(
                "job '{name}' cannot be resumed from the browser; review and manage it on the host"
            )));
        }
        self.resume_job(job, ack, true).await
    }
}

#[cfg(test)]
mod tests;
