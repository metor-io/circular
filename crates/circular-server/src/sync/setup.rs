//! Workspace setup's GitHub side (plan 04 §6): finding an org Project, suggesting a mapping
//! of its existing fields, and checking a mapping against it.

use std::collections::BTreeMap;

use circular_github::queries::{
    ById, GhField, GhProject, OrgProject, ProjectByNumberQuery, ProjectDefinitionQuery,
};
use circular_types::api::{FieldRole, ProjectCandidate, ProjectField, ProjectFieldOption};
use circular_types::codes::Code;
use circular_types::{
    EstimateScale, FieldId, FieldMapping, OptionId, Priority, PriorityField, ProjectId,
    ProjectRef, StatusCategory, StatusOption, Workspace,
};

use super::{SyncEngine, map};
use crate::error::{Result, ServerError};

/// A Project as setup reads it.
pub struct FoundProject {
    pub installation: u64,
    pub project: GhProject,
}

impl SyncEngine {
    /// Finds the org Project `owner`/`number` through the App's installation on `owner`, or in
    /// token mode with the server token (D112).
    pub async fn find_project(&self, owner: &str, number: u64) -> Result<FoundProject> {
        let installation = self
            .github()
            .installation_for_org(owner)
            .await?
            .ok_or_else(|| {
                ServerError::api(
                    Code::AppNotInstalled,
                    format!("the GitHub App isn't installed on {owner}"),
                )
            })?;
        let vars = OrgProject {
            org: owner.to_owned(),
            number,
        };
        let seen_by = if self.github().is_token_mode() {
            " that the server token can see"
        } else {
            ""
        };
        let not_found = || {
            ServerError::api(
                Code::ProjectNotFound,
                format!("no organization Project {owner}/{number}{seen_by}"),
            )
        };
        let id = self
            .github()
            .graphql::<ProjectByNumberQuery>(installation, &vars)
            .await?
            .organization
            .and_then(|o| o.project_v2)
            .ok_or_else(not_found)?
            .id;
        self.project_definition(installation, &id)
            .await?
            .map(|project| FoundProject {
                installation,
                project,
            })
            .ok_or_else(not_found)
    }

    /// A Project's fields, options and iterations by node id.
    pub async fn project_definition(&self, installation: u64, id: &str) -> Result<Option<GhProject>> {
        Ok(self
            .github()
            .graphql::<ProjectDefinitionQuery>(installation, &ById::new(id))
            .await?
            .into_node("ProjectV2")?)
    }
}

impl FoundProject {
    pub fn project_ref(&self, owner: &str) -> ProjectRef {
        ProjectRef {
            id: ProjectId::from(self.project.id.clone()),
            owner: self
                .project
                .owner
                .as_ref()
                .map_or_else(|| owner.to_owned(), |o| o.login.clone()),
            number: self.project.number,
            title: self.project.title.clone(),
        }
    }

    /// The Project's fields with suggestions for every role (plan 04 §6).
    pub fn candidate(&self, owner: &str) -> ProjectCandidate {
        let fields: Vec<ProjectField> = self.project.fields.items().filter_map(field).collect();
        let named = |types: &[&str], names: &[&str]| {
            fields
                .iter()
                .filter(|f| types.contains(&f.data_type.as_str()))
                .find(|f| names.iter().any(|n| f.name.eq_ignore_ascii_case(n)))
                .map(|f| f.id.clone())
        };
        let priority = named(&["SINGLE_SELECT"], &["Priority"]).map(|id| {
            let options = fields
                .iter()
                .find(|f| f.id == id)
                .map(|f| {
                    Priority::ALL
                        .into_iter()
                        .filter_map(|p| {
                            let o = f.options.iter().find(|o| {
                                o.name.eq_ignore_ascii_case(&format!("{p:?}"))
                            })?;
                            Some((p, o.id.clone()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            PriorityField { field: id, options }
        });
        let mapping = FieldMapping {
            status: named(&["SINGLE_SELECT"], &["Status"]),
            priority,
            estimate: named(&["NUMBER"], &["Estimate", "Points", "Story points", "Size"]),
            start: named(&["DATE"], &["Start", "Start date"]),
            target: named(&["DATE"], &["Target", "Target date", "Due", "Due date", "End date"]),
            cycle: named(&["ITERATION"], &["Cycle", "Iteration", "Sprint"]).or_else(|| {
                fields
                    .iter()
                    .find(|f| f.data_type == "ITERATION")
                    .map(|f| f.id.clone())
            }),
        };
        let draft = self.draft(owner, mapping.clone(), Vec::new(), None);
        let missing = [
            (FieldRole::Status, mapping.status.is_none()),
            (FieldRole::Priority, mapping.priority.is_none()),
            (FieldRole::Estimate, mapping.estimate.is_none()),
            (FieldRole::Start, mapping.start.is_none()),
            (FieldRole::Target, mapping.target.is_none()),
            (FieldRole::Cycle, mapping.cycle.is_none()),
        ]
        .into_iter()
        .filter_map(|(r, m)| m.then_some(r))
        .collect();
        ProjectCandidate {
            project: draft.project.clone(),
            installation_id: self.installation,
            fields,
            mapping,
            default_done: draft.default_done.clone(),
            statuses: draft.statuses,
            missing,
        }
    }

    /// A workspace for this Project with `mapping`, its statuses and iterations read from the
    /// Project. Categories in `statuses` are kept; new options get guessed ones.
    pub fn draft(
        &self,
        owner: &str,
        mapping: FieldMapping,
        statuses: Vec<StatusOption>,
        default_done: Option<OptionId>,
    ) -> Workspace {
        let stored = Workspace {
            name: self.project.title.clone(),
            slug: Default::default(),
            former_slugs: Vec::new(),
            project: self.project_ref(owner),
            installation_id: self.installation,
            mapping,
            statuses,
            default_done,
            iterations: Vec::new(),
            estimate_scale: EstimateScale::default(),
            auto_add_repos: Vec::new(),
            access: Default::default(),
            issue_fields: Default::default(),
        };
        let mut ws = map::definition(&self.project, &stored);
        if ws.default_done.is_none() {
            ws.default_done = ws
                .statuses
                .iter()
                .find(|s| s.category == StatusCategory::Done)
                .map(|s| s.id.clone());
        }
        ws
    }

    /// Checks every mapped field exists with the type its role needs (plan 04 §6).
    pub fn validate(&self, mapping: &FieldMapping) -> Result<()> {
        let fields: BTreeMap<String, ProjectField> = self
            .project
            .fields
            .items()
            .filter_map(field)
            .map(|f| (f.id.as_str().to_owned(), f))
            .collect();
        let check = |role: &str, id: Option<&FieldId>, ty: &str| -> Result<()> {
            let Some(id) = id else { return Ok(()) };
            match fields.get(id.as_str()) {
                Some(f) if f.data_type == ty => Ok(()),
                Some(f) => Err(invalid(format!(
                    "{role} needs a {ty} field, but {} is {}",
                    f.name, f.data_type
                ))),
                None => Err(invalid(format!("{role} field {id} isn't in the Project"))),
            }
        };
        check("status", mapping.status.as_ref(), "SINGLE_SELECT")?;
        check("estimate", mapping.estimate.as_ref(), "NUMBER")?;
        check("start", mapping.start.as_ref(), "DATE")?;
        check("target", mapping.target.as_ref(), "DATE")?;
        check("cycle", mapping.cycle.as_ref(), "ITERATION")?;
        if let Some(p) = &mapping.priority {
            check("priority", Some(&p.field), "SINGLE_SELECT")?;
            let options = &fields[p.field.as_str()].options;
            for (level, o) in &p.options {
                if !options.iter().any(|x| x.id == *o) {
                    return Err(invalid(format!("priority {level:?} names unknown option {o}")));
                }
            }
        }
        Ok(())
    }
}

fn invalid(message: String) -> ServerError {
    ServerError::api(Code::MappingInvalid, message)
}

fn field(f: &GhField) -> Option<ProjectField> {
    Some(match f {
        GhField::Plain {
            id,
            name,
            data_type,
            ..
        } => ProjectField {
            id: FieldId::from(id.clone()),
            name: name.clone(),
            data_type: data_type.clone(),
            options: Vec::new(),
        },
        GhField::SingleSelect { id, name, options, .. } => ProjectField {
            id: FieldId::from(id.clone()),
            name: name.clone(),
            data_type: "SINGLE_SELECT".into(),
            options: options
                .iter()
                .map(|o| ProjectFieldOption {
                    id: OptionId::from(o.id.clone()),
                    name: o.name.clone(),
                })
                .collect(),
        },
        GhField::Iteration { id, name, .. } => ProjectField {
            id: FieldId::from(id.clone()),
            name: name.clone(),
            data_type: "ITERATION".into(),
            options: Vec::new(),
        },
        GhField::Other => return None,
    })
}
