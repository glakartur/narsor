//! The form of the decision on a permission the agent asked for.

use serde_json::Value;

use super::{
    value_of, Builder, PanelContextLine, PanelEntry, PanelField, PanelPlan, MESSAGE_FIELD,
};
use crate::api::{
    bash_grant_rules, bash_pattern_rule, is_approvable_permission_reason, BashGrantScope,
    PendingHumanInputView, PermissionDecisionDto, PermissionDecisionKindDto, PermissionDenialView,
    PermissionGrantScopeDto,
};
use crate::harness::{display_name, CLAUDE_CODE};

/// The field the operator types a Bash pattern into.
pub const PATTERN_FIELD: &str = "Wzorzec polecenia";

impl Builder {
    pub(super) fn build_permission_info(&mut self, pending: &PendingHumanInputView) {
        let denials = pending
            .permission
            .as_ref()
            .map(|permission| permission.denials.as_slice())
            .unwrap_or_default();
        let resumable = pending
            .agent_session_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        let mut exact: Vec<Option<Vec<String>>> = Vec::new();
        let mut group: Vec<Option<Vec<String>>> = Vec::new();
        for denial in denials {
            let command = denial_command(denial);
            self.context.push(PanelContextLine::problem(match command {
                Some(command) => format!("{}: {command}", denial.tool_name),
                None => format!("{}: {}", denial.tool_name, denial.input),
            }));
            self.context
                .push(PanelContextLine::dim(format!("directory: {}", denial.cwd)));
            let rules = |scope| grant_rules(denial, scope);
            let (denial_exact, denial_group) =
                (rules(BashGrantScope::Exact), rules(BashGrantScope::Group));
            match (&denial_exact, why_not_grantable(denial, resumable)) {
                (Some(rules), None) => self.context.push(PanelContextLine::dim(format!(
                    "permission rules: {}",
                    rules.join(", ")
                ))),
                (_, Some(why)) => {
                    self.context.push(PanelContextLine::plain(format!(
                        "permission not available: {why}"
                    )));
                    if let Some(reason) = denial.reason.as_deref() {
                        self.context.push(PanelContextLine::dim(reason));
                    }
                }
                (None, None) => {}
            }
            exact.push(denial_exact.filter(|_| resumable));
            group.push(denial_group.filter(|_| resumable));
        }

        let many = denials.len() > 1;
        let all = |grants: &[Option<Vec<String>>]| -> Option<Vec<String>> {
            let mut rules: Vec<String> = Vec::new();
            for grant in grants {
                for rule in grant.as_ref()? {
                    if !rules.contains(rule) {
                        rules.push(rule.clone());
                    }
                }
            }
            (!rules.is_empty()).then_some(rules)
        };
        // A command no rule can pin down could still be approved in simpler
        // parts: the engine asks the agent for them along with the refusal.
        let unpinnable = denials.iter().any(|denial| {
            denial.tool_name == "Bash"
                && is_approvable_permission_reason(denial.reason_type.as_deref())
                && grant_rules(denial, BashGrantScope::Exact).is_none()
        });
        let decision = |denial_index, decision, scope| PanelPlan::Permission {
            decision: PermissionDecisionDto {
                denial_index,
                decision,
                scope,
                pattern: None,
                message: None,
            },
        };
        self.push(
            PanelEntry::new(
                if many { "Deny all" } else { "Deny" },
                if unpinnable {
                    "The agent resumes this session and is asked to run the commands without a \
                     permission rule as simple commands that you can permit."
                } else {
                    "The agent resumes this session and learns that these operations are blocked."
                },
            )
            .with_field(PanelField::multiline(MESSAGE_FIELD)),
            decision(None, PermissionDecisionKindDto::Deny, None),
        );
        if let Some(rules) = all(&exact) {
            self.push(
                PanelEntry::new(
                    if many {
                        "Allow exactly these commands"
                    } else {
                        "Allow exactly this command"
                    },
                    format!(
                        "The agent resumes its session and can run them. Rules for the current \
                         task only: {}",
                        rules.join(", ")
                    ),
                ),
                decision(
                    None,
                    PermissionDecisionKindDto::Allow,
                    Some(PermissionGrantScopeDto::ExactOperation),
                ),
            );
        } else if many {
            // Not every denial can be granted: offer the ones that can.
            for (index, rules) in exact.iter().enumerate() {
                let (Some(rules), Some(command)) = (rules, denial_command(&denials[index])) else {
                    continue;
                };
                self.push(
                    PanelEntry::new(
                        format!("Allow exactly: {command}"),
                        format!("Rules for the current task only: {}", rules.join(", ")),
                    ),
                    decision(
                        Some(index),
                        PermissionDecisionKindDto::Allow,
                        Some(PermissionGrantScopeDto::ExactOperation),
                    ),
                );
            }
        }
        if let Some(rules) = all(&group).filter(|rules| Some(rules) != all(&exact).as_ref()) {
            self.push(
                PanelEntry::new(
                    format!("Allow the group: {}", rules.join(", ")),
                    "The permission covers these command groups until the end of the current task.",
                ),
                decision(
                    None,
                    PermissionDecisionKindDto::Allow,
                    Some(PermissionGrantScopeDto::CommandGroup),
                ),
            );
        }
        // The operator's own rule, for what the rules above do not cover:
        // a program outside the group list, or `*` for every command.
        let patternable = !denials.is_empty()
            && denials.iter().all(|denial| {
                denial.tool_name == "Bash"
                    && is_approvable_permission_reason(denial.reason_type.as_deref())
            });
        if resumable && patternable {
            let first = denial_command(&denials[0]).unwrap_or_default();
            self.push(
                PanelEntry::new(
                    "Allow by pattern…",
                    "Type the whole command or its start with * at the end, for example npm run *. \
                     The permission covers the matching Bash commands until the end of the current task.",
                )
                .with_field(
                    PanelField::text(PATTERN_FIELD)
                        .required()
                        .with_value(first)
                        .described(format!(
                            "{} checks a compound command (&&, ;, |, loop) part by part: \
                             then only * helps. A lone * allows EVERY Bash command.",
                            display_name(CLAUDE_CODE)
                        )),
                ),
                decision(
                    None,
                    PermissionDecisionKindDto::Allow,
                    Some(PermissionGrantScopeDto::Pattern),
                ),
            );
        }
    }
}

/// The pattern typed for a `pattern` grant, refused when no rule can carry
/// it; `None` for every other decision.
pub(super) fn pattern(
    decision: &PermissionDecisionDto,
    values: &[(String, String)],
) -> Result<Option<String>, String> {
    if decision.scope != Some(PermissionGrantScopeDto::Pattern) {
        return Ok(None);
    }
    let pattern = value_of(values, PATTERN_FIELD).unwrap_or_default().trim();
    if bash_pattern_rule(pattern).is_none() {
        return Err(
            "The pattern cannot be empty or contain brackets or control characters.".to_string(),
        );
    }
    Ok(Some(pattern.to_string()))
}

/// The allow rules that would grant `denial` at `scope`, the same the
/// engine grants ([`bash_grant_rules`]).
fn grant_rules(denial: &PermissionDenialView, scope: BashGrantScope) -> Option<Vec<String>> {
    if denial.tool_name != "Bash" || !is_approvable_permission_reason(denial.reason_type.as_deref())
    {
        return None;
    }
    bash_grant_rules(denial_command(denial)?, scope)
}

/// The trimmed command of a Bash denial; `None` when the input has none.
fn denial_command(denial: &PermissionDenialView) -> Option<&str> {
    denial
        .input
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
}

/// Why `denial` cannot be granted, in a few words; `None` when it can.
fn why_not_grantable(denial: &PermissionDenialView, resumable: bool) -> Option<String> {
    if !is_approvable_permission_reason(denial.reason_type.as_deref()) {
        return Some(format!(
            "{} policy block ({})",
            display_name(CLAUDE_CODE),
            denial.reason_type.as_deref().unwrap_or("no reason")
        ));
    }
    if denial.tool_name != "Bash" {
        return Some(format!(
            "you can permit only Bash commands, not {}",
            denial.tool_name
        ));
    }
    if grant_rules(denial, BashGrantScope::Exact).is_none() {
        return Some(
            "the command has a construct that a rule cannot describe exactly \
             ($(…), variable, glob, redirect to a file, brackets)"
                .to_string(),
        );
    }
    (!resumable).then(|| "the agent session cannot be resumed".to_string())
}
