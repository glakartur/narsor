//! Changes one entry of `catalog-sets.yaml` as text.
//!
//! The file is the owner's. A new YAML file from the parsed list would drop
//! every comment, so [`with_entry`] replaces the lines of one entry, or adds
//! the entry at the end, and keeps every other byte. It then parses the result
//! and gives it only when the parsed list is the old one with that one entry
//! changed or added. A form that it cannot keep safe (flow style, tabs, a
//! quoted key) is refused, and the owner edits the file by hand.

use narsor_catalog::domain::catalog_set::{RegisteredSet, Registrations};

/// The text of the file with the entry of `set`. An entry of the same prefix
/// is replaced in place; another prefix goes to the end of `sets`. `text` is
/// empty when there is no file.
pub(crate) fn with_entry(text: &str, set: &RegisteredSet) -> Result<String, String> {
    let old = parse_old(text)?;
    let position = old.iter().position(|old| old.prefix == set.prefix);
    let mut set = set.clone();
    if let Some(position) = position {
        // The editor does not show the fetch secret: it stays.
        set.secret.clone_from(&old[position].secret);
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let written = match position {
        Some(_) => replace(&lines, &set, newline),
        None => append(&lines, &set, newline),
    }
    .ok_or_else(|| BY_HAND.to_string())?;

    let mut expected = old;
    match position {
        Some(position) => expected[position] = set,
        None => expected.push(set),
    }
    match Registrations::parse(&written) {
        Ok(parsed) if parsed.sets == expected => Ok(written),
        _ => Err(BY_HAND.to_string()),
    }
}

const BY_HAND: &str = "catalog-sets.yaml has a form that the editor cannot change in place (flow \
    style, anchors, tabs or a quoted key); edit it by hand";

/// The sets of the file. A file with no sets, or with `sets:` and no value,
/// has none.
fn parse_old(text: &str) -> Result<Vec<RegisteredSet>, String> {
    match Registrations::parse(text) {
        Ok(parsed) => Ok(parsed.sets),
        Err(error) => match serde_yaml::from_str::<serde_yaml::Value>(text) {
            Ok(serde_yaml::Value::Null) => Ok(Vec::new()),
            Ok(serde_yaml::Value::Mapping(map))
                if map.len() == 1 && map.get("sets").is_some_and(serde_yaml::Value::is_null) =>
            {
                Ok(Vec::new())
            }
            _ => Err(error),
        },
    }
}

/// Where the block `sets:` is, and how its entries are written.
struct Block {
    /// The line of `sets:`.
    start: usize,
    /// The line after the block: the next key of the top level, or the end.
    end: usize,
    /// The indent of the entry keys; 2 when there is no entry.
    indent: usize,
    /// How much more the lines of an entry are indented than its key; 2 when
    /// there is no entry.
    step: usize,
    /// Whether `sets:` has no entry.
    is_empty: bool,
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// A line with no content: blank, or only a comment.
fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn find_block(lines: &[&str]) -> Option<Option<Block>> {
    let Some(start) = lines.iter().position(|line| {
        line.strip_prefix("sets:")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\r', '\n']))
    }) else {
        return Some(None);
    };
    let rest = lines[start].trim_end()["sets:".len()..].trim();
    let value = rest.split('#').next().unwrap_or("").trim();
    if !value.is_empty() && value != "{}" {
        return None;
    }
    let end = lines[start + 1..]
        .iter()
        .position(|line| !is_blank_or_comment(line) && indent_of(line) == 0)
        .map_or(lines.len(), |offset| start + 1 + offset);
    let first = lines[start + 1..end]
        .iter()
        .find(|line| !is_blank_or_comment(line));
    let is_empty = first.is_none();
    if !is_empty && value == "{}" {
        return None;
    }
    let indent = first.map_or(2, |line| indent_of(line));
    let step = lines[start + 1..end]
        .iter()
        .skip_while(|line| is_blank_or_comment(line))
        .skip(1)
        .find(|line| !is_blank_or_comment(line) && indent_of(line) > indent)
        .map_or(2, |line| indent_of(line) - indent);
    Some(Some(Block {
        start,
        end,
        indent,
        step,
        is_empty,
    }))
}

/// The lines of the entry, indented for the block, with no `sets:` line.
fn render(set: &RegisteredSet, indent: usize, step: usize, newline: &str) -> Vec<String> {
    let one = Registrations {
        sets: vec![set.clone()],
    };
    let yaml = serde_yaml::to_string(&one).expect("a registration serializes");
    yaml.lines()
        .skip(1)
        .map(|line| {
            // serde writes the keys of the entries at 2, and each level 2 more.
            let levels = indent_of(line).saturating_sub(2) / 2;
            format!(
                "{}{}{newline}",
                " ".repeat(indent + levels * step),
                line.trim_start_matches(' ')
            )
        })
        .collect()
}

/// Whether `line` is the key line of the entry `prefix` in a block.
fn is_key_of(line: &str, indent: usize, prefix: &str) -> bool {
    indent_of(line) == indent
        && line[indent..]
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|rest| rest.trim().is_empty() || rest.trim().starts_with('#'))
}

fn replace(lines: &[&str], set: &RegisteredSet, newline: &str) -> Option<String> {
    let block = find_block(lines)??;
    let key =
        (block.start + 1..block.end).find(|&at| is_key_of(lines[at], block.indent, &set.prefix))?;
    // The body goes on while lines are more indented; blank lines and comments
    // in a row after the last such line belong to what follows.
    let mut last = key;
    for (at, line) in lines.iter().enumerate().take(block.end).skip(key + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent_of(line) <= block.indent {
            break;
        }
        last = at;
    }
    let comments: Vec<&str> = lines[key + 1..=last]
        .iter()
        .copied()
        .filter(|line| line.trim_start().starts_with('#'))
        .collect();
    let rendered = render(set, block.indent, block.step, newline);
    let mut out = String::new();
    out.extend(lines[..key].iter().copied());
    // The key line stays as it is, also with a comment after it.
    out.push_str(lines[key]);
    if !lines[key].ends_with('\n') {
        out.push_str(newline);
    }
    out.extend(comments.iter().copied().map(|line| {
        if line.ends_with('\n') {
            line.to_string()
        } else {
            format!("{line}{newline}")
        }
    }));
    out.extend(rendered.iter().skip(1).map(String::as_str));
    out.extend(lines[last + 1..].iter().copied());
    Some(out)
}

fn append(lines: &[&str], set: &RegisteredSet, newline: &str) -> Option<String> {
    let block = find_block(lines)?;
    let mut out = String::new();
    let Some(block) = block else {
        out.extend(lines.iter().copied());
        end_line(&mut out, newline);
        out.push_str("sets:");
        out.push_str(newline);
        out.extend(render(set, 2, 2, newline).iter().map(String::as_str));
        return Some(out);
    };
    let rendered = render(set, block.indent, block.step, newline);
    if block.is_empty {
        // `sets:` or `sets: {}` becomes the block with the first entry. The
        // line stays as it is without its `{}`, so a comment after it stays.
        out.extend(lines[..block.start].iter().copied());
        let rest = &lines[block.start]["sets:".len()..];
        out.push_str("sets:");
        out.push_str(
            rest.trim_start_matches(' ')
                .strip_prefix("{}")
                .unwrap_or(rest),
        );
        end_line(&mut out, newline);
        out.extend(rendered.iter().map(String::as_str));
        out.extend(lines[block.start + 1..].iter().copied());
    } else if block.end == lines.len() {
        // The block is the end of the file: the old text stays in front.
        out.extend(lines.iter().copied());
        end_line(&mut out, newline);
        out.extend(rendered.iter().map(String::as_str));
    } else {
        // After the last line of the block with content; the comments in front
        // of the next key stay with it.
        let after = (block.start + 1..block.end)
            .rev()
            .find(|&at| !is_blank_or_comment(lines[at]))
            .map_or(block.start + 1, |at| at + 1);
        out.extend(lines[..after].iter().copied());
        end_line(&mut out, newline);
        out.extend(rendered.iter().map(String::as_str));
        out.extend(lines[after..].iter().copied());
    }
    Some(out)
}

/// Ends the text with a line break when it is not empty and has none.
fn end_line(out: &mut String, newline: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(newline);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const THREE: &str = "\
# My sets
# Keep this file in git.

sets:
  a:
    url: https://git.example.com/a.git
    file: narsor-set.yaml

  # The second set is pinned.
  b:
    url: https://git.example.com/b.git
    ref: v1  # the release
    file: narsor-set.yaml
    credentials:
      - token-b

  # Third, for the lab.
  c:
    url: https://git.example.com/c.git
    file: set.yaml
    local_files:
      lint:
        agents: ~/agents.md

# End of the file.
";

    fn set(prefix: &str, url: &str, git_ref: Option<&str>) -> RegisteredSet {
        RegisteredSet {
            prefix: prefix.to_string(),
            url: url.to_string(),
            git_ref: git_ref.map(str::to_string),
            file: "narsor-set.yaml".to_string(),
            secret: None,
            credentials: Vec::new(),
            local_files: BTreeMap::new(),
        }
    }

    fn sets_of(text: &str) -> Vec<RegisteredSet> {
        Registrations::parse(text).expect("the text parses").sets
    }

    #[test]
    fn an_edit_of_one_set_changes_only_its_lines() {
        let old = sets_of(THREE);
        let mut edited = old[1].clone();
        edited.git_ref = Some("v2".to_string());

        let new = with_entry(THREE, &edited).unwrap();

        let before_b = THREE.find("  # The second set").unwrap();
        let after_b = THREE.find("  # Third, for the lab.").unwrap();
        assert_eq!(&new[..before_b], &THREE[..before_b]);
        assert!(new.ends_with(&THREE[after_b..]));
        let mut expected = old.clone();
        expected[1].git_ref = Some("v2".to_string());
        assert_eq!(sets_of(&new), expected);
    }

    #[test]
    fn a_new_set_goes_to_the_end_and_the_old_text_stays_a_prefix() {
        let new = with_entry(THREE, &set("d", "https://git.example.com/d.git", None)).unwrap();

        assert!(new.starts_with(THREE));
        let parsed = sets_of(&new);
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[3].prefix, "d");
        assert_eq!(parsed[..3], sets_of(THREE)[..]);
    }

    #[test]
    fn a_file_without_sets_gets_the_first_set() {
        for old in [
            "",
            "# only a comment\n",
            "sets:\n",
            "sets: {}\n",
            "sets: {}  # none\n",
        ] {
            let new = with_entry(old, &set("team", "https://git.example.com/t.git", None))
                .unwrap_or_else(|error| panic!("{old:?}: {error}"));
            let parsed = sets_of(&new);
            assert_eq!(parsed.len(), 1, "{old:?}");
            assert_eq!(parsed[0].prefix, "team");
            if old.starts_with("# only") {
                assert!(new.starts_with(old), "{new}");
            }
            if old.contains("# none") {
                assert!(new.starts_with("sets:  # none\n"), "{new}");
            }
        }
    }

    #[test]
    fn a_ref_that_looks_like_a_number_and_a_url_with_a_hash_read_back_the_same() {
        let mut tricky = set("team", "https://git.example.com/t.git#x", Some("1.0"));
        tricky.credentials = vec!["gitlab-token".to_string()];

        let new = with_entry("", &tricky).unwrap();

        assert_eq!(sets_of(&new), vec![tricky]);
    }

    #[test]
    fn a_new_entry_uses_the_indent_of_the_file() {
        let old =
            "sets:\n    a:\n        url: https://git.example.com/a.git\n        file: f.yaml\n";

        let new = with_entry(old, &set("b", "https://git.example.com/b.git", None)).unwrap();

        assert!(new.starts_with(old));
        assert!(new.contains("\n    b:\n        url: "), "{new}");
        assert_eq!(sets_of(&new).len(), 2);
    }

    #[test]
    fn an_edit_keeps_the_fetch_secret_of_the_entry() {
        let old = "sets:\n  b:\n    url: https://git.example.com/b.git\n    file: f.yaml\n    secret: team-token\n";
        let edited = set("b", "https://git.example.com/other.git", None);

        let new = with_entry(old, &edited).unwrap();

        let parsed = sets_of(&new);
        assert_eq!(parsed[0].secret.as_deref(), Some("team-token"));
        assert_eq!(parsed[0].url, "https://git.example.com/other.git");
    }

    #[test]
    fn a_comment_line_inside_the_entry_stays_below_its_key() {
        let old = "sets:\n  b:\n    url: https://git.example.com/b.git\n    # pinned for the release\n    ref: v1\n    file: f.yaml\n  c:\n    url: https://git.example.com/c.git\n    file: f.yaml\n";
        let mut edited = sets_of(old)[0].clone();
        edited.git_ref = Some("v2".to_string());

        let new = with_entry(old, &edited).unwrap();

        assert!(
            new.contains("  b:\n    # pinned for the release\n    url: "),
            "{new}"
        );
        assert!(new.ends_with("  c:\n    url: https://git.example.com/c.git\n    file: f.yaml\n"));
    }

    #[test]
    fn a_form_that_cannot_be_kept_safe_is_refused() {
        let flow = "sets: {a: {url: 'https://git.example.com/a.git', file: f.yaml}}\n";
        let quoted = "sets:\n  \"a\":\n    url: https://git.example.com/a.git\n    file: f.yaml\n";
        for old in [flow, quoted] {
            let error =
                with_entry(old, &set("a", "https://git.example.com/x.git", None)).expect_err(old);
            assert!(error.contains("edit it by hand"), "{old:?}: {error}");
        }
        // A file that is not YAML is named, not rewritten.
        let tabs = "sets:\n\ta:\n\t\turl: https://git.example.com/a.git\n";
        let error = with_entry(tabs, &set("a", "https://git.example.com/x.git", None)).unwrap_err();
        assert!(error.contains("catalog-sets.yaml"), "{error}");
    }
}
