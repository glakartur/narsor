//! What an approval would do now: the composed catalogue in a directory of
//! its own, validated and compared with the active version.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use narsor_catalog::manifest::{content_digest, content_of};
use narsor_catalog::sets::SetStore;
use narsor_catalog::validate::validate;
use narsor_docker::task_image::definition_hash;
use narsor_model::domain::canonical_sha256;
use narsor_protocol::controller::{
    docker_does_not_answer, CatalogueContent, CatalogueRefusal, CatalogueStatusResponse,
    ImageCapability, RuntimeKey, TaskImageRecord, MAX_CATALOGUE_BYTES,
};

use crate::choice::{Choice, Selection};
use crate::compose::{compose, registrations, set_prefixes, FetchedSet, Parts};
use crate::consent::{
    components_with_scripts, waiting_components, waiting_registrations, ConsentId,
};
use crate::differences::{compare, Side, SourceDifferences};
use crate::error::Error;
use crate::facts::Facts;
use crate::files::{read_tree, set_dir, Files, Version};
use crate::folder::{Collected, REGISTRATIONS};
use crate::images::{need, ImageNeed, RuntimeWork};
use crate::local_files::fill;
use crate::overview::{BaseView, ImageView, ProblemView, Proposal, ProposalId, UpstreamView};
use crate::secrets::{needs, LocalSecrets};
use crate::shown::Shown;
use crate::state::{Base, InstanceState, Staged, StateStore, UpstreamState};

/// The active version with its meaning.
pub(crate) struct Active {
    pub version: Version,
    pub facts: Facts,
}

/// Everything a decision is made from, read at one moment.
pub(crate) struct Situation {
    pub store: StateStore,
    pub status: CatalogueStatusResponse,
    pub active: Option<std::sync::Arc<Active>>,
    pub state: InstanceState,
    /// The base of the present folder.
    pub base: Option<Base>,
    /// `None`: there is no folder.
    pub folder: Option<Collected>,
    pub now: DateTime<Utc>,
    pub local_secrets: Option<LocalSecrets>,
    /// The owner's home directory, for local files named with `~/`.
    pub home: Option<PathBuf>,
    /// The runtimes whose approved image is no longer in the container engine
    /// of this computer, which the controller uses.
    pub gone_images: BTreeSet<RuntimeKey>,
}

impl Situation {
    pub fn base_view(&self) -> BaseView {
        let Some(base) = &self.base else {
            return BaseView::None;
        };
        let number = base.id.number;
        if self.status.active_id() == Some(&base.id) {
            BaseView::Current { number }
        } else if self
            .status
            .history
            .iter()
            .any(|record| record.id == base.id)
        {
            BaseView::Newer { number }
        } else {
            BaseView::OtherHistory { number }
        }
    }

    pub fn active_files(&self) -> Files {
        self.active
            .as_ref()
            .map(|active| active.version.files.clone())
            .unwrap_or_default()
    }

    pub fn active_facts(&self) -> &Facts {
        static NOTHING: LazyLock<Facts> = LazyLock::new(Facts::default);
        self.active
            .as_ref()
            .map_or(&*NOTHING, |active| &active.facts)
    }

    /// Whether the controller of the instance runs images. One that has not
    /// reported counts as such.
    pub fn runs_images(&self) -> bool {
        !matches!(self.status.target, Some(ImageCapability::None))
    }

    /// What `files` with `facts` change in the active version.
    pub fn differences(
        &self,
        files: &Files,
        facts: &Facts,
        prefixes: &BTreeSet<String>,
        selection: &Selection,
    ) -> Vec<SourceDifferences> {
        let before = Side {
            files: &self.active_files(),
            facts: self.active_facts(),
        };
        let after = Side { files, facts };
        compare(before, after, prefixes, selection, self.runs_images())
    }

    /// [`Self::differences`] of a complete version, from which nothing is left
    /// out.
    pub fn differences_of_version(&self, files: &Files, facts: &Facts) -> Vec<SourceDifferences> {
        let prefixes = set_prefixes(&Parts {
            folder: files,
            active: &self.active_files(),
            fetched: &BTreeMap::new(),
        });
        self.differences(files, facts, &prefixes, &Selection::default())
    }

    fn approved_image(&self, key: &RuntimeKey) -> Option<&TaskImageRecord> {
        let active = self.active.as_ref()?;
        active.version.manifest.content.images.get(key)
    }

    /// The upstream changes that were found for exactly this definition and
    /// this record.
    fn upstream(&self, work: &RuntimeWork) -> Option<&UpstreamState> {
        let found = self.state.upstream.get(&work.definition.key)?;
        (found.definition_hash == definition_hash(&work.definition.image)
            && found.compared_with == compared_with(work.approved.as_ref()))
        .then_some(found)
    }

    /// The copies in the cache of this computer.
    fn fetched(&self) -> Result<BTreeMap<String, FetchedSet>, Error> {
        let store = SetStore::new(self.store.paths.fetched_dir());
        let mut fetched = BTreeMap::new();
        for (prefix, registration) in &self.state.fetched {
            let Some(copy) = store.resolve(prefix).map_err(Error::disk)? else {
                continue;
            };
            let files = read_tree(&copy, &set_dir(prefix)).map_err(Error::disk)?;
            let registration = registration.clone();
            fetched.insert(
                prefix.clone(),
                FetchedSet {
                    registration,
                    files,
                },
            );
        }
        Ok(fetched)
    }
}

/// What names a record for [`UpstreamState::compared_with`].
pub(crate) fn compared_with(record: Option<&TaskImageRecord>) -> Option<String> {
    let value = serde_json::to_value(record?).expect("a record is always JSON");
    Some(canonical_sha256(&value))
}

/// What names a list of upstream changes, to skip exactly these.
pub(crate) fn upstream_key(changes: &[String]) -> String {
    canonical_sha256(&serde_json::json!(changes))
}

/// An approval that is ready to be confirmed.
pub(crate) struct Draft {
    pub proposal: Proposal,
    pub staged: Staged,
    pub files: Files,
    /// The files and sets of the staged directory with the images that stay.
    pub content: CatalogueContent,
    /// The runtimes that get a new image.
    pub builds: Vec<RuntimeWork>,
    /// The runtimes whose image stays: a check looks for new versions of them.
    pub kept: Vec<RuntimeWork>,
    /// Every component with a script for this computer.
    pub scripts: BTreeMap<String, ConsentId>,
    /// The components whose scripts the builds run. The approval needs a
    /// consent for each, and runs no other script.
    pub build_scripts: BTreeSet<String>,
    /// The chosen sets that have no copy yet.
    pub never_fetched: Vec<String>,
}

/// Composes, stages, validates and compares. It runs no script and no git.
pub(crate) fn draft(
    situation: &Situation,
    folder: &Collected,
    selection: &Selection,
) -> Result<Draft, Error> {
    let active_files = situation.active_files();
    let fetched = situation.fetched()?;
    let parts = Parts {
        folder: &folder.files,
        active: &active_files,
        fetched: &fetched,
    };
    let prefixes = set_prefixes(&parts);
    let mut composed = compose(&parts, selection, situation.now);
    let filled = fill(
        &mut composed.files,
        &fetched,
        selection,
        situation.home.as_deref(),
    );
    let staged = situation.store.stage(&composed.files)?;

    // Without the own folder only its registrations are used.
    let takes_own = selection.includes(&Choice::Own);
    let mut problems: Vec<_> = folder
        .problems
        .iter()
        .filter(|problem| takes_own || problem.file == REGISTRATIONS)
        .cloned()
        .collect();
    problems.extend(filled.problems);
    problems.extend(validate(&staged.dir));
    let mut content = content_of(&staged.dir).map_err(Error::disk)?;
    let digest = content_digest(&content);
    let facts = Facts::read(&staged.dir, &composed.files);

    let target = situation.status.target.as_ref();
    let mut images = Vec::new();
    let (mut builds, mut kept) = (Vec::new(), Vec::new());
    let mut upstream = Vec::new();
    let mut reasons = Vec::new();
    for (key, definition) in &facts.runtimes {
        let approved = situation.approved_image(key);
        let Some(need) = target.and_then(|target| need(definition, approved, target)) else {
            continue;
        };
        let work = RuntimeWork {
            definition: definition.clone(),
            approved: approved.cloned(),
        };
        let found = situation
            .upstream(&work)
            .map(|found| upstream_view(situation, selection, key, found));
        let takes_upstream = found.as_ref().is_some_and(|found| found.is_selected);
        let build = match need {
            ImageNeed::Build(reason) => Some(reason),
            ImageNeed::Keep(_) if situation.gone_images.contains(key) => {
                Some("the present image is no longer in the container engine")
            }
            ImageNeed::Keep(_) if takes_upstream => Some("new versions are taken"),
            ImageNeed::Keep(record) => {
                content.images.insert(key.clone(), *record);
                None
            }
        };
        if let Some(found) = found {
            if takes_upstream {
                reasons.push((key.clone(), found.changes.clone()));
            }
            upstream.push(found);
        }
        match build {
            Some(_) => builds.push(work),
            None => kept.push(work),
        }
        images.push(ImageView {
            runtime: key.clone(),
            name: key.to_string(),
            build: build.map(Shown::line),
        });
    }

    let runs_images = situation.runs_images();
    let scripts = if runs_images {
        components_with_scripts(&composed.files, &facts)
    } else {
        BTreeMap::new()
    };
    let build_scripts: BTreeSet<String> = builds
        .iter()
        .flat_map(|work| &work.definition.image.components)
        .map(|component| &component.name)
        .filter(|name| scripts.contains_key(*name))
        .cloned()
        .collect();
    let agreed = &situation.state.consents;
    let mut waiting = waiting_registrations(registrations(&folder.files).usable(), agreed);
    waiting.extend(waiting_components(
        &composed.files,
        &scripts,
        agreed,
        &build_scripts,
    ));

    let has_changes = !builds.is_empty() || !is_active(situation, &content, runs_images);
    let mut blockers = blockers(situation, !builds.is_empty());
    blockers.extend(composed.never_fetched.iter().map(|prefix| {
        format!(
            "the catalog set '{prefix}' was never fetched: fetch it with `narsor-cli catalog \
             approve --sets`, or leave it out with `--without {prefix}`"
        )
    }));
    if !problems.is_empty() {
        blockers.push("the catalogue is not valid: correct the listed problems".to_string());
    }
    let bytes: u64 = composed
        .files
        .values()
        .map(|file| file.bytes.0.len() as u64)
        .sum();
    if bytes > MAX_CATALOGUE_BYTES {
        blockers.push(CatalogueRefusal::too_large().message);
    }
    let is_up_to_date = !has_changes && blockers.is_empty();
    if !has_changes {
        blockers.push("there is nothing to approve: the active version is the same".to_string());
    }

    let id = canonical_sha256(&serde_json::json!({
        "content": digest,
        "expected": situation.status.active_id(),
        "images": content.images,
        "builds": images,
        "upstream": reasons,
    }));
    let proposal = Proposal {
        id: ProposalId(id),
        digest,
        has_changes,
        is_up_to_date,
        sources: situation.differences(&composed.files, &facts, &prefixes, selection),
        images,
        upstream,
        secrets: needs(
            situation.active_facts(),
            &facts,
            target,
            situation.local_secrets.as_ref(),
        ),
        unused_components: facts
            .unused_components(&composed.files)
            .iter()
            .map(Shown::line)
            .collect(),
        waiting,
        local_files: filled.views,
        local_file_warnings: filled.warnings,
        problems: problems.into_iter().map(ProblemView::from).collect(),
        blockers: blockers.into_iter().map(Shown::line).collect(),
    };
    Ok(Draft {
        proposal,
        staged,
        files: composed.files,
        content,
        builds,
        kept,
        scripts,
        build_scripts,
        never_fetched: composed.never_fetched,
    })
}

fn upstream_view(
    situation: &Situation,
    selection: &Selection,
    key: &RuntimeKey,
    found: &UpstreamState,
) -> UpstreamView {
    let choice = Choice::Upstream(key.clone());
    let is_skipped = situation.state.skipped.get(key) == Some(&upstream_key(&found.changes));
    UpstreamView {
        is_selected: !found.changes.is_empty() && !is_skipped && selection.includes(&choice),
        choice,
        changes: found.changes.iter().map(Shown::line).collect(),
        unread: found.unread.iter().map(Shown::line).collect(),
        is_skipped,
    }
}

/// Whether `content` is what is active. A controller without images needs no
/// record, so the records that are there are no difference.
fn is_active(situation: &Situation, content: &CatalogueContent, runs_images: bool) -> bool {
    situation.active.as_ref().is_some_and(|active| {
        let active = &active.version.manifest.content;
        active.files == content.files
            && active.sets == content.sets
            && (!runs_images || active.images == content.images)
    })
}

/// The reasons against an approval that are not about its content.
fn blockers(situation: &Situation, builds: bool) -> Vec<String> {
    let mut blockers = Vec::new();
    let merging = situation
        .base
        .as_ref()
        .and_then(|base| base.merging.as_ref());
    if let Some(merging) = merging {
        blockers.push(format!(
            "{} items changed here and on another computer: resolve each conflict first",
            merging.open.len()
        ));
    } else if matches!(situation.base_view(), BaseView::Newer { .. }) {
        blockers.push("another computer approved a newer version: merge it first".to_string());
    }
    match &situation.status.target {
        None => blockers.push(
            "no controller has reported to this instance, so it is not known which images it \
             can run: start the controller and try again"
                .to_string(),
        ),
        Some(ImageCapability::Unrecognized) => blockers.push(
            "the controller of this instance is newer than this program: update Narsor here"
                .to_string(),
        ),
        Some(_) if builds && docker_does_not_answer(situation.status.docker_answers) => blockers
            .push("the container engine of the controller does not answer: start it".to_string()),
        Some(_) => {}
    }
    blockers
}
