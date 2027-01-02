//! What the owner takes into an approval and what they leave out (S1).

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use narsor_protocol::controller::RuntimeKey;
use narsor_shared::qualified_name::set_prefix_problem;
use serde::{Serialize, Serializer};

/// One part of an approval that can be left out.
///
/// Its text is `own`, the prefix of a set, or the name of a runtime
/// (`runtime-runner`, or `team/runtime-runner` for the runtime of a set) for
/// the new upstream versions of its image. A set whose prefix is one of the
/// other names is `set:<prefix>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Choice {
    /// The owner's folder.
    Own,
    /// A catalog set with its registration.
    Set(String),
    /// New versions of the tools and of the base of one runtime.
    Upstream(RuntimeKey),
}

const OWN: &str = "own";
const SET: &str = "set:";

impl Choice {
    /// The choice of a source of catalogue files.
    pub(crate) fn of(source: &narsor_catalog::layout::CatalogSource) -> Self {
        use narsor_catalog::layout::CatalogSource;
        match source {
            CatalogSource::Own => Self::Own,
            CatalogSource::Set(prefix) => Self::Set(prefix.clone()),
        }
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Own => f.write_str(OWN),
            Self::Upstream(key) => write!(f, "{key}"),
            Self::Set(prefix) if plain(prefix).is_some() => write!(f, "{SET}{prefix}"),
            Self::Set(prefix) => f.write_str(prefix),
        }
    }
}

/// The choice that `text` names when it is not a set.
fn plain(text: &str) -> Option<Choice> {
    if text == OWN {
        return Some(Choice::Own);
    }
    RuntimeKey::from_name(text).map(Choice::Upstream)
}

impl FromStr for Choice {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if let Some(choice) = plain(text) {
            return Ok(choice);
        }
        let prefix = text.strip_prefix(SET).unwrap_or(text);
        match set_prefix_problem(prefix) {
            None => Ok(Self::Set(prefix.to_string())),
            Some(_) => Err(
                "name the own folder with 'own', a catalog set with its prefix, or new \
                 versions with 'runtime-runner' or 'runtime-automation', or \
                 '<prefix>/runtime-runner' or '<prefix>/runtime-automation' for a set's"
                    .to_string(),
            ),
        }
    }
}

impl Serialize for Choice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// What an approval takes: everything except [`Self::without`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub without: BTreeSet<Choice>,
    /// Leaves out the new versions of every runtime, whichever runtimes
    /// the catalogue has.
    no_upstream: bool,
    /// Takes this one source and nothing else, whichever sources the
    /// catalogue has.
    only: Option<Choice>,
}

impl Selection {
    pub fn without(choices: impl IntoIterator<Item = Choice>) -> Self {
        Self {
            without: choices.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Everything except new versions of any runtime.
    pub(crate) fn without_upstream() -> Self {
        Self {
            no_upstream: true,
            ..Self::default()
        }
    }

    /// Only the source `choice`: every other source and every new version of
    /// a runtime stay as they are approved.
    pub fn only(choice: &Choice) -> Self {
        Self {
            only: Some(choice.clone()),
            ..Self::default()
        }
    }

    pub fn includes(&self, choice: &Choice) -> bool {
        if let Some(only) = &self.only {
            return choice == only;
        }
        let is_upstream = matches!(choice, Choice::Upstream(_));
        !(self.without.contains(choice) || self.no_upstream && is_upstream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_protocol::controller::RuntimeKind;

    #[test]
    fn only_one_source_leaves_out_every_other_source_and_every_upstream_change() {
        let set = |prefix: &str| Choice::Set(prefix.to_string());
        let runner = Choice::Upstream(RuntimeKind::Runner.into());

        let only = Selection::only(&set("a"));

        assert!(only.includes(&set("a")));
        for left_out in [Choice::Own, set("b"), runner] {
            assert!(!only.includes(&left_out), "{left_out}");
        }
    }

    #[test]
    fn every_choice_is_read_back_from_its_text_also_a_set_named_like_another_one() {
        for (choice, text) in [
            (Choice::Own, "own"),
            (Choice::Set("team".to_string()), "team"),
            (Choice::Set("own".to_string()), "set:own"),
            (
                Choice::Upstream(RuntimeKind::Runner.into()),
                "runtime-runner",
            ),
            (
                Choice::Upstream(RuntimeKey::of_set("team", RuntimeKind::Runner)),
                "team/runtime-runner",
            ),
            (
                Choice::Upstream(RuntimeKey::of_set("team", RuntimeKind::Automation)),
                "team/runtime-automation",
            ),
        ] {
            assert_eq!(choice.to_string(), text);
            assert_eq!(text.parse(), Ok(choice));
        }
        for refused in ["../team", "team/runner", "Team/runtime-runner"] {
            assert!(refused.parse::<Choice>().is_err(), "{refused}");
        }
    }
}
