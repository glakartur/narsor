//! The draft of a new task cloned from an existing one (*Clone*).
//!
//! The draft is read, never stored: the client fills its new-task form with
//! it and creates the task with the ordinary create request, so the new task
//! has its own id, storage and history.

use std::collections::BTreeMap;

use super::launch_refusal;
use super::view::task_title;
use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::{
    RefOrigin, RepositorySource, TaskLaunchSpec, TaskRepository, TaskRepositorySource,
    WorkflowDefinition,
};
use crate::environment::LaunchError;
use crate::orchestration::OwnerRef;
use narsor_protocol::display::without_unsafe_chars;

/// What the draft never copies, said once in every draft.
const NOT_COPIED: &str =
    "profile, harness and resources are not copied; the new task uses the current defaults";

impl ProtocolService {
    /// The draft of a new task made from the owner's task `task_id`, active
    /// or archived, read against the current catalogue and repository
    /// registry. A workflow the catalogue no longer holds, or holds invalid,
    /// refuses the draft with the reason naming it (a `400`, as a create
    /// request is refused).
    pub fn clone_draft(&self, owner: &OwnerRef, task_id: &str) -> ProtocolResult<CloneDraft> {
        let record = self.owned_task(owner, task_id)?;
        let catalogue = self.catalogue();
        let definition = catalogue
            .workflow_definition(&record.launch_spec.workflow_id)
            .map_err(launch_refusal)?;
        draft(
            record.task_id.as_str(),
            &record.launch_spec,
            task_title(&record),
            &definition,
            &|id| catalogue.has_repository(id),
        )
        .map_err(launch_refusal)
    }
}

/// The draft of `spec` against `definition`, the workflow's current
/// version. `title` is the source task's effective title; `has_repository`
/// says whether the registry still holds an entry.
fn draft(
    source_task_id: &str,
    spec: &TaskLaunchSpec,
    title: Option<String>,
    definition: &WorkflowDefinition,
    has_repository: &dyn Fn(&str) -> Result<bool, LaunchError>,
) -> Result<CloneDraft, LaunchError> {
    let mut notices = Vec::new();
    let inputs = inputs(spec, definition, &mut notices);
    let workspaces = workspaces(spec, definition, has_repository, &mut notices)?;
    notices.push(NOT_COPIED.to_string());
    Ok(CloneDraft {
        source_task_id: source_task_id.to_string(),
        source_workflow_version: Some(spec.workflow_version),
        launch: LaunchRequest {
            workflow_id: spec.workflow_id.clone(),
            workflow_version: definition.version,
            inputs,
            workspaces,
            profile: None,
            harness: None,
            resources: None,
            ticket: spec.ticket.clone(),
            title,
        },
        notices,
    })
}

/// The source's inputs the current workflow still declares.
fn inputs(
    spec: &TaskLaunchSpec,
    definition: &WorkflowDefinition,
    notices: &mut Vec<String>,
) -> serde_json::Value {
    let mut kept = serde_json::Map::new();
    for (name, value) in spec.inputs.as_object().into_iter().flatten() {
        if definition.inputs.iter().any(|input| &input.name == name) {
            kept.insert(name.clone(), value.clone());
        } else {
            notices.push(format!(
                "input '{}' is no longer declared by the workflow; left out",
                without_unsafe_chars(name)
            ));
        }
    }
    serde_json::Value::Object(kept)
}

/// The choices of the workspaces the current workflow lets the owner
/// choose, by the create rules (`workspace_choices`): a repository and a
/// branch the owner chose, never a pinned commit. A workspace with a fixed
/// repository or a local folder takes no choice and is left out.
fn workspaces(
    spec: &TaskLaunchSpec,
    definition: &WorkflowDefinition,
    has_repository: &dyn Fn(&str) -> Result<bool, LaunchError>,
    notices: &mut Vec<String>,
) -> Result<BTreeMap<String, WorkspaceRequest>, LaunchError> {
    let mut choices = BTreeMap::new();
    for source in &spec.workspace.repositories {
        let name = &source.name;
        let Some(declared) = definition.repositories.iter().find(|r| &r.name == name) else {
            notices.push(format!(
                "workspace '{}' is no longer declared by the workflow; left out",
                without_unsafe_chars(name)
            ));
            continue;
        };
        if declared.source != RepositorySource::Chosen {
            continue;
        }
        match chosen(source, has_repository)? {
            Some(choice) => {
                choices.insert(name.clone(), choice);
            }
            None => notices.push(format!(
                "the repository of workspace '{}' is not in the registry; choose one",
                without_unsafe_chars(name)
            )),
        }
    }
    for declared in definition.chosen_repositories() {
        if !spec
            .workspace
            .repositories
            .iter()
            .any(|source| source.name == declared.name)
        {
            notices.push(format!(
                "workspace '{}' is new in the workflow; choose a repository",
                without_unsafe_chars(&declared.name)
            ));
        }
    }
    Ok(choices)
}

/// The repository and branch the owner chose for `source`, when its
/// repository is still registered.
fn chosen(
    source: &TaskRepository,
    has_repository: &dyn Fn(&str) -> Result<bool, LaunchError>,
) -> Result<Option<WorkspaceRequest>, LaunchError> {
    let TaskRepositorySource::Git(identity) = &source.source else {
        return Ok(None);
    };
    let Some(repository) = identity.repository.as_deref() else {
        return Ok(None);
    };
    if !has_repository(repository)? {
        return Ok(None);
    }
    let branch = identity
        .git_ref
        .clone()
        .filter(|_| identity.ref_origin == Some(RefOrigin::User));
    Ok(Some(WorkspaceRequest {
        repository: Some(repository.to_string()),
        branch,
        commit: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{GitIdentity, ResolvedEnvironment, ResourceProfile, TaskWorkspace};
    use crate::workflow::load_from_str;
    use serde_json::json;

    /// Version 5 of `wf`: input `goal`, `code` chosen by the owner, `docs`
    /// on a fixed repository and a new chosen workspace `extra`.
    const CURRENT: &str = "schema: v2\nname: wf\nversion: 5\ninputs:\n  - name: goal\n    \
        type: string\nglobals:\n  workspaces:\n    code: { primary: true }\n    \
        docs: { repository: handbook }\n    extra: {}\nstates:\n  done:\n    \
        description: done\nterminal_states:\n  done: completed\n";

    fn git(
        name: &str,
        repository: Option<&str>,
        git_ref: Option<(&str, RefOrigin)>,
    ) -> TaskRepository {
        TaskRepository::new(
            name,
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: repository.map(str::to_string),
                remote_url: "https://example.com/x.git".to_string(),
                commit: "a".repeat(40),
                git_ref: git_ref.map(|(name, _)| name.to_string()),
                ref_origin: git_ref.map(|(_, origin)| origin),
                credential: None,
            })),
        )
    }

    /// A v3 task with inputs `goal` and `old`, `code` on `app` at the
    /// owner's branch `feature`, `docs` on `handbook` and `gone`.
    fn source(code: TaskRepository) -> TaskLaunchSpec {
        let mut spec = TaskLaunchSpec::new(
            "wf",
            3,
            json!({"goal": "ship it", "old": 1}),
            TaskWorkspace {
                repositories: vec![
                    code,
                    git(
                        "docs",
                        Some("handbook"),
                        Some(("main", RefOrigin::Workflow)),
                    ),
                    git("gone", Some("lib"), None),
                ],
            },
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        );
        spec.ticket = Some("ABC-1".to_string());
        spec
    }

    fn draft_of(spec: &TaskLaunchSpec, registered: &[&str]) -> CloneDraft {
        let definition = load_from_str(CURRENT).unwrap();
        draft(
            "task-src",
            spec,
            Some("Fix it".to_string()),
            &definition,
            &|id| Ok(registered.contains(&id)),
        )
        .unwrap()
    }

    #[test]
    fn the_draft_takes_the_current_version_and_keeps_only_what_the_workflow_still_lets_be_chosen() {
        let spec = source(git("code", Some("app"), Some(("feature", RefOrigin::User))));
        let draft = draft_of(&spec, &["app", "handbook"]);

        assert_eq!(draft.source_workflow_version, Some(3));
        assert_eq!(draft.launch.workflow_version, 5);
        assert_eq!(draft.launch.inputs, json!({"goal": "ship it"}));
        assert_eq!(draft.launch.ticket.as_deref(), Some("ABC-1"));
        assert_eq!(draft.launch.title.as_deref(), Some("Fix it"));
        // The fixed `docs` takes no choice; the commit is never copied.
        assert_eq!(
            draft.launch.workspaces,
            BTreeMap::from([(
                "code".to_string(),
                WorkspaceRequest {
                    repository: Some("app".to_string()),
                    branch: Some("feature".to_string()),
                    commit: None,
                }
            )])
        );
        assert_eq!(
            draft.notices,
            vec![
                "input 'old' is no longer declared by the workflow; left out".to_string(),
                "workspace 'gone' is no longer declared by the workflow; left out".to_string(),
                "workspace 'extra' is new in the workflow; choose a repository".to_string(),
                NOT_COPIED.to_string(),
            ]
        );
    }

    #[test]
    fn a_repository_no_longer_registered_or_outside_the_registry_is_left_to_choose() {
        for code in [
            git("code", Some("app"), None),
            git("code", None, None),
            TaskRepository::new(
                "code",
                TaskRepositorySource::Local {
                    path: "/src/app".to_string(),
                },
            ),
        ] {
            let draft = draft_of(&source(code), &["handbook"]);
            assert!(draft.launch.workspaces.is_empty(), "{:?}", draft.launch);
            assert!(
                draft.notices.contains(
                    &"the repository of workspace 'code' is not in the registry; choose one"
                        .to_string()
                ),
                "{:?}",
                draft.notices
            );
        }
    }
}
