//! `narsor-egress-filter init`: applies the ruleset of [`crate::nft`]
//! with `nft -f -` and exits.

use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};

use narsor_model::domain::task_egress::{
    EGRESS_FILTER_DNS_PORT, EGRESS_FILTER_TCP_PORT, EGRESS_FILTER_UID,
};

/// Applies `ruleset` by piping it to `command` with the arguments `-f -`. The error says in English
/// why the ruleset is not in place.
pub fn apply(command: Command, ruleset: &str) -> Result<(), String> {
    let mut command = command;
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .arg("-f")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => {
                format!("'{program}' was not found: the egress-init image must contain nftables")
            }
            _ => format!("'{program}' could not start: {error}"),
        })?;
    let written = child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(ruleset.as_bytes());
    let output = child
        .wait_with_output()
        .map_err(|error| format!("'{program}' did not finish: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "'{program}' refused the egress ruleset ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    written.map_err(|error| format!("the egress ruleset could not reach '{program}': {error}"))
}

/// Renders the ruleset for the filter's UID and ports and applies it with
/// `nft`. Returns the process exit code: 0 when the rules are in place.
pub fn run() -> i32 {
    let ruleset = crate::nft::ruleset(
        EGRESS_FILTER_UID,
        EGRESS_FILTER_TCP_PORT,
        EGRESS_FILTER_DNS_PORT,
    );
    match apply(Command::new("nft"), &ruleset) {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!(
                "narsor-egress-filter init: the task egress rules are not in place: {reason}"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_failing_nft_is_an_error_that_says_why() {
        let missing = Command::new("narsor-test-no-such-nft");
        let mut failing = Command::new("sh");
        failing.args([
            "-c",
            "cat >/dev/null; echo 'syntax error in line 3' >&2; exit 1",
            "nft",
        ]);

        let missing = apply(missing, "table ip t {}\n").expect_err("a missing nft fails");
        let failing = apply(failing, "table ip t {}\n").expect_err("a failing nft fails");

        assert!(
            missing.contains("narsor-test-no-such-nft") && missing.contains("not found"),
            "{missing}"
        );
        assert!(failing.contains("syntax error in line 3"), "{failing}");
    }
}
