//! Creating Project fields for unmapped roles (plan 05 §8, D30), and reading the Project's
//! workflows for settings (D43).

use chrono::{Datelike, Duration as Days, Utc, Weekday};
use circular_github::{Mutation, NewField, Writer};
use circular_types::api::FieldRole;
use circular_types::codes::Code;
use circular_types::{JobFailure, Object, Workspace, WorkspaceId, Workflow, WriteJob};

use super::edit::by;
use super::jobs::Outcome;
use super::setup::FoundProject;
use super::store;
use super::SyncEngine;
use crate::db::{LockMode, with_retry};
use crate::error::{Result, ServerError};

/// The field a role gets when Circular creates it.
fn new_field(role: FieldRole) -> (&'static str, NewField) {
    match role {
        FieldRole::Status => (
            "Status",
            NewField::SingleSelect(vec!["Todo".into(), "In Progress".into(), "Done".into()]),
        ),
        FieldRole::Priority => (
            "Priority",
            NewField::SingleSelect(vec![
                "Urgent".into(),
                "High".into(),
                "Medium".into(),
                "Low".into(),
            ]),
        ),
        FieldRole::Estimate => ("Estimate", NewField::Number),
        FieldRole::Start => ("Start date", NewField::Date),
        FieldRole::Target => ("Target date", NewField::Date),
        FieldRole::Cycle => {
            let today = Utc::now().date_naive();
            let ahead = (7 - today.weekday().num_days_from_monday()) % 7;
            let monday = today + Days::days(i64::from(if ahead == 0 { 7 } else { ahead }));
            debug_assert_eq!(monday.weekday(), Weekday::Mon);
            (
                "Cycle",
                NewField::Iteration {
                    start: monday.format("%Y-%m-%d").to_string(),
                    days: 14,
                },
            )
        }
    }
}

impl SyncEngine {
    /// Creates a field for each role the workspace hasn't mapped, maps the new fields, then
    /// re-reads the Project and every item.
    pub(super) async fn run_create_fields(
        &self,
        job: &Object<WriteJob>,
        roles: &[FieldRole],
    ) -> Result<Outcome> {
        let ws = &job.spec.workspace;
        let Some(workspace) = store::find::<Workspace>(&mut *self.pool().acquire().await?, ws).await?
        else {
            return Ok(Outcome::Finished);
        };
        let m = &workspace.spec.mapping;
        let unmapped = |r: &FieldRole| match r {
            FieldRole::Status => m.status.is_none(),
            FieldRole::Priority => m.priority.is_none(),
            FieldRole::Estimate => m.estimate.is_none(),
            FieldRole::Start => m.start.is_none(),
            FieldRole::Target => m.target.is_none(),
            FieldRole::Cycle => m.cycle.is_none(),
        };
        let wanted: Vec<FieldRole> = roles.iter().copied().filter(unmapped).collect();
        let project = workspace.spec.project.id.as_str().to_owned();
        let batch: Vec<Mutation> = wanted
            .iter()
            .map(|r| {
                let (name, kind) = new_field(*r);
                Mutation::CreateField {
                    project: project.clone(),
                    name: name.to_owned(),
                    kind,
                }
            })
            .collect();
        let installation = workspace.spec.installation_id;
        let results = self
            .github()
            .mutate(Writer::Installation(installation), &batch)
            .await?;
        let mut failures = Vec::new();
        let mut created = Vec::new();
        for (role, r) in wanted.iter().zip(&results) {
            match r {
                Ok(Some(id)) => created.push((*role, id.clone())),
                Ok(None) => {}
                Err(e) => {
                    let message = if *role == FieldRole::Cycle {
                        format!("couldn't create the Cycle field ({}); add an iteration field on GitHub and map it", e.message)
                    } else {
                        format!("couldn't create the field for {role:?}: {}", e.message)
                    };
                    failures.push(JobFailure {
                        issue: None,
                        error: ServerError::api(Code::JobFailed, message).to_api(),
                    });
                }
            }
        }

        // Map what was created, by id, with priority's options matched by name.
        let definition = self
            .project_definition(installation, &project)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("Project {project}"),
            })?;
        let found = FoundProject {
            installation,
            project: definition,
        };
        let suggested = found.candidate(&workspace.spec.project.owner).mapping;
        let p = by(job.spec.requested_by.as_ref());
        with_retry(self.pool(), |mut tx| {
            let (created, suggested, p) = (&created, &suggested, &p);
            async move {
                let old = tx.lock::<Workspace>(ws, LockMode::NoKeyUpdate, None).await?;
                let mut new = old.spec.clone();
                let m = &mut new.mapping;
                for (role, id) in created {
                    let id = circular_types::FieldId::from(id.clone());
                    match role {
                        FieldRole::Status => m.status = Some(id),
                        FieldRole::Priority => {
                            m.priority = suggested.priority.clone().filter(|f| f.field == id);
                        }
                        FieldRole::Estimate => m.estimate = Some(id),
                        FieldRole::Start => m.start = Some(id),
                        FieldRole::Target => m.target = Some(id),
                        FieldRole::Cycle => m.cycle = Some(id),
                    }
                }
                if new != old.spec {
                    tx.update(&old, &new, p).await?;
                }
                tx.commit().await
            }
        })
        .await?;
        let done = u32::try_from(roles.len()).unwrap_or(u32::MAX);
        self.update_job(&job.id, |j, _| {
            j.failures.extend(failures.iter().cloned());
            j.done = done;
        })
        .await?;
        if !created.is_empty() {
            self.sweep_workspace(ws).await?;
        }
        Ok(Outcome::Finished)
    }

    /// The Project's workflows, read live (D43).
    pub async fn workflows(&self, ws: &WorkspaceId) -> Result<Vec<Workflow>> {
        let workspace = store::find::<Workspace>(&mut *self.pool().acquire().await?, ws)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("workspace {ws}"),
            })?;
        let definition = self
            .project_definition(
                workspace.spec.installation_id,
                workspace.spec.project.id.as_str(),
            )
            .await?
            .ok_or_else(|| ServerError::NotFound {
                what: format!("Project {}", workspace.spec.project.id),
            })?;
        Ok(definition
            .workflows
            .items()
            .map(|w| Workflow {
                name: w.name.clone(),
                enabled: w.enabled,
            })
            .collect())
    }
}
