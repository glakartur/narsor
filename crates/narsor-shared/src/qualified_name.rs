//! Qualified names `<prefix>/<name>` of the items of a shared catalog set,
//! and the rule for a set prefix.
//!
//! Shared by the model (which checks names in definitions), the server
//! (which resolves set items) and the API client (which encodes a
//! qualified name as one path segment).

/// Longest set prefix.
pub const MAX_SET_PREFIX_LEN: usize = 32;

/// The separator of a qualified name `<prefix>/<name>`.
pub const QUALIFIED_SEPARATOR: char = '/';

/// Why `value` is not a valid set prefix, if it is not:
/// 1–[`MAX_SET_PREFIX_LEN`] characters of `[a-z0-9-]`, starting with a
/// letter or a digit.
pub fn set_prefix_problem(value: &str) -> Option<String> {
    let valid = value.len() <= MAX_SET_PREFIX_LEN
        && value
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    (!valid).then(|| {
        format!(
            "'{value}' is not valid: use 1-{MAX_SET_PREFIX_LEN} characters of [a-z0-9-], \
             starting with a letter or a digit"
        )
    })
}

/// The prefix and the plain name of a qualified name `<prefix>/<name>`:
/// exactly one `/`, with both parts non-empty. `None` for a plain name or
/// any other shape. The parts are not checked against their rules.
pub fn split_qualified(name: &str) -> Option<(&str, &str)> {
    let (prefix, plain) = name.split_once(QUALIFIED_SEPARATOR)?;
    (!prefix.is_empty() && !plain.is_empty() && !plain.contains(QUALIFIED_SEPARATOR))
        .then_some((prefix, plain))
}

/// The qualified name `<prefix>/<plain>`: the counterpart of
/// [`split_qualified`]. The parts are not checked.
pub fn qualify(prefix: &str, plain: &str) -> String {
    format!("{prefix}{QUALIFIED_SEPARATOR}{plain}")
}

/// The plain part of `name`: `api` for the qualified name `team/api`, and
/// `name` itself when it is not a qualified name.
pub fn plain_part(name: &str) -> &str {
    split_qualified(name).map_or(name, |(_, plain)| plain)
}

/// Where a reference to a catalog item is written, which decides how a
/// name is looked up (KTD12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup<'a> {
    /// In an item of the set with this prefix: a set queue, a set
    /// workflow, a task that a run of a set automation creates.
    InSet(&'a str),
    /// In the local catalogue: a local queue, a local workflow, a task that
    /// a run of a local automation creates. A set item needs its qualified
    /// name here.
    LocalCatalog,
    /// In a request of a person or a client: a task that the owner creates.
    Request,
}

/// The name a reference `written` to an item of `kind` (`"workflow"`,
/// `"queue"`, …) stands for, by the lookup rule of catalog sets (KTD12).
///
/// `lookup` says where the reference is written. `has(set, plain)` says
/// whether the item `plain` is there: in the local catalogue for `None`, in
/// the copy of that set otherwise (an invalid item counts: it is there).
/// `sets` lists the registered set prefixes; it is read only for a plain
/// name that is not local, outside a set.
///
/// | written | `InSet(P)` | `LocalCatalog` | `Request` |
/// |---|---|---|---|
/// | `P/x`, `Q/x` | refused: a set does not know its prefix | `P/x` | `P/x` |
/// | `x` | `P/x` when `P` has it, else `x` | `x`; when only sets have it, refused with the qualified names to use | `x` when local, else `S/x` of the one set `S` that has it; refused when two or more sets have it |
///
/// A name that is not found anywhere is returned as written: the caller
/// reports it as not found. A name with a `/` that is not a qualified name
/// with a valid prefix (an absolute path, a git remote) is returned as
/// written too.
pub fn resolve_reference(
    kind: &str,
    written: &str,
    lookup: Lookup<'_>,
    has: impl Fn(Option<&str>, &str) -> bool,
    sets: impl FnOnce() -> Vec<String>,
) -> Result<String, String> {
    let qualified =
        split_qualified(written).filter(|(prefix, _)| set_prefix_problem(prefix).is_none());
    if qualified.is_some() {
        return match lookup {
            Lookup::InSet(_) => Err(format!(
                "{kind} '{written}': an item of a catalog set names other items by their plain \
                 name (its own set's item, else a local one); the prefix is chosen by the \
                 instance, not by the set"
            )),
            _ => Ok(written.to_string()),
        };
    }
    if written.contains(QUALIFIED_SEPARATOR) {
        return Ok(written.to_string());
    }
    if let Lookup::InSet(prefix) = lookup {
        return Ok(if has(Some(prefix), written) {
            qualify(prefix, written)
        } else {
            written.to_string()
        });
    }
    if has(None, written) {
        return Ok(written.to_string());
    }
    let mut found: Vec<String> = sets()
        .iter()
        .filter(|prefix| has(Some(prefix), written))
        .map(|prefix| qualify(prefix, written))
        .collect();
    found.sort();
    found.dedup();
    match (lookup, found.len()) {
        (_, 0) => Ok(written.to_string()),
        (Lookup::LocalCatalog, _) => Err(format!(
            "{kind} '{written}' is not in the local catalogue; the local catalogue names a \
             set item by its qualified name: {}",
            found.join(", ")
        )),
        (_, 1) => Ok(found.remove(0)),
        _ => Err(format!(
            "{kind} '{written}' is in more than one catalog set: {}; use the qualified name",
            found.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The local catalogue has `local` and `both`; set `team` has `review`,
    /// `both` and `shared`; set `ops` has `shared`.
    fn resolve(written: &str, lookup: Lookup<'_>) -> Result<String, String> {
        let has = |set: Option<&str>, plain: &str| match set {
            None => ["local", "both"].contains(&plain),
            Some("team") => ["review", "both", "shared"].contains(&plain),
            Some("ops") => plain == "shared",
            Some(_) => false,
        };
        resolve_reference("workflow", written, lookup, has, || {
            vec!["team".into(), "ops".into()]
        })
    }

    #[test]
    fn resolves_a_reference_by_the_rules_of_catalog_sets() {
        use Lookup::{InSet, LocalCatalog, Request};
        let cases = [
            // In a set: plain names only, its own item first, then the
            // local one; never another set.
            ("both", InSet("team"), Ok("team/both")),
            ("local", InSet("team"), Ok("local")),
            ("missing", InSet("team"), Ok("missing")),
            ("review", InSet("ops"), Ok("review")),
            ("git@host:org/api", InSet("team"), Ok("git@host:org/api")),
            // The local catalogue: as written, never a search of the sets.
            ("ops/shared", LocalCatalog, Ok("ops/shared")),
            ("both", LocalCatalog, Ok("both")),
            ("missing", LocalCatalog, Ok("missing")),
            // A request: as written, local first, then the one set.
            ("ops/shared", Request, Ok("ops/shared")),
            ("both", Request, Ok("both")),
            ("review", Request, Ok("team/review")),
            ("missing", Request, Ok("missing")),
            ("/srv/git/api", Request, Ok("/srv/git/api")),
        ];
        for (written, lookup, expected) in cases {
            assert_eq!(
                resolve(written, lookup),
                expected.map(str::to_string),
                "{written} in {lookup:?}"
            );
        }
    }

    #[test]
    fn refuses_a_qualified_name_in_a_set_a_plain_set_item_locally_and_an_ambiguous_request() {
        for written in ["team/review", "ops/shared"] {
            let refused = resolve(written, Lookup::InSet("team")).unwrap_err();
            assert!(
                refused.contains("the prefix is chosen by the instance"),
                "{refused}"
            );
        }

        let local = resolve("review", Lookup::LocalCatalog).unwrap_err();
        assert!(
            local.ends_with("by its qualified name: team/review"),
            "{local}"
        );

        assert_eq!(
            resolve("shared", Lookup::Request).unwrap_err(),
            "workflow 'shared' is in more than one catalog set: ops/shared, team/shared; \
             use the qualified name"
        );
    }
}
