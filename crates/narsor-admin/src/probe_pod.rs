//! `doctor`'s probe Pod: it sends the dry-runs of the checks made as the
//! controller's service account, for a cluster that refuses to impersonate
//! it.
//!
//! The Pod only asks and prints the answers; the rules are in
//! `commands/doctor.rs`, the same for both ways to ask. It runs
//! `probe_pod.sh` in the server image, which has `curl` in every release.
//! "Only dry-runs" is a property of that script: the service account has
//! the controller's real rights.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::cluster::{DryRun, CREATED_BY, CREATED_BY_LABEL};
use crate::{AdminError, Result};

/// The label that only probe Pods carry; the cleanup selects by it.
pub const PROBE_LABEL: &str = "narsor.dev/doctor-probe";
/// How long the Pod may run. `narsor-admin` waits as long for it, which
/// includes the pull of the image.
pub const PROBE_TIMEOUT_SECS: u64 = 180;

const SCRIPT: &str = include_str!("probe_pod.sh");
/// Where the kubelet mounts the service account's token.
const ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
/// What each answer line of the script starts with.
const ANSWER: &str = "narsor-probe";

/// One dry-run as the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Create the unchanged task Pod.
    ControlPod,
    /// Create the privileged task Pod.
    PrivilegedPod,
    /// Create the task Pod with a `hostPath` volume.
    HostPathPod,
    /// Create the task Pod whose `runner` container adds `NET_ADMIN`.
    NetAdminPod,
    /// Create the task Pod without the egress filter.
    WithoutFilterPod,
    /// Delete the controller's state PVC.
    StatePvcDelete,
}

impl Request {
    /// The request's name in the script's output.
    fn name(self) -> &'static str {
        match self {
            Request::ControlPod => "control",
            Request::PrivilegedPod => "privileged",
            Request::HostPathPod => "host-path",
            Request::NetAdminPod => "net-admin",
            Request::WithoutFilterPod => "without-filter",
            Request::StatePvcDelete => "state-pvc",
        }
    }
}

/// The task Pods the dry-runs create.
pub struct TaskPods {
    pub control: Value,
    pub privileged: Value,
    pub host_path: Value,
    pub net_admin: Value,
    pub without_filter: Value,
}

/// The environment of the script.
fn script_env(namespace: &str, state_pvc: &str, pods: &TaskPods) -> Vec<(&'static str, String)> {
    vec![
        ("PROBE_ACCOUNT_DIR", ACCOUNT_DIR.to_string()),
        ("PROBE_NAMESPACE", namespace.to_string()),
        ("PROBE_STATE_PVC", state_pvc.to_string()),
        ("PROBE_CONTROL", pods.control.to_string()),
        ("PROBE_PRIVILEGED", pods.privileged.to_string()),
        ("PROBE_HOST_PATH", pods.host_path.to_string()),
        ("PROBE_NET_ADMIN", pods.net_admin.to_string()),
        ("PROBE_WITHOUT_FILTER", pods.without_filter.to_string()),
    ]
}

/// The probe Pod `name`: it fits Pod Security `restricted` and a quota
/// without a LimitRange. It carries no label of a task Pod, which the
/// controller watches, and none of the server or the controller.
pub fn probe_pod(
    name: &str,
    namespace: &str,
    service_account: &str,
    image: &str,
    state_pvc: &str,
    pods: &TaskPods,
) -> Value {
    let env: Vec<Value> = script_env(namespace, state_pvc, pods)
        .into_iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {
                "app.kubernetes.io/part-of": "narsor",
                CREATED_BY_LABEL: CREATED_BY,
                PROBE_LABEL: "true",
            },
        },
        "spec": {
            "restartPolicy": "Never",
            "activeDeadlineSeconds": PROBE_TIMEOUT_SECS,
            "terminationGracePeriodSeconds": 1,
            "serviceAccountName": service_account,
            "automountServiceAccountToken": true,
            "enableServiceLinks": false,
            "securityContext": {
                "runAsNonRoot": true,
                "runAsUser": 65532,
                "runAsGroup": 65532,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [{
                "name": "probe",
                "image": image,
                "command": ["/bin/sh", "-c", SCRIPT],
                "env": env,
                "resources": {
                    "requests": {"cpu": "50m", "memory": "32Mi"},
                    "limits": {"cpu": "100m", "memory": "64Mi"},
                },
                "securityContext": {
                    "privileged": false,
                    "allowPrivilegeEscalation": false,
                    "readOnlyRootFilesystem": true,
                    "capabilities": {"drop": ["ALL"]},
                },
            }],
        },
    })
}

/// The API server's answers that a probe Pod printed.
pub struct ProbeAnswers {
    answers: BTreeMap<String, DryRun>,
    /// Why the script stopped early.
    unreachable: Option<String>,
    /// The last line that is not an answer: an error of the shell.
    other: Option<String>,
}

impl ProbeAnswers {
    /// Reads the log of a probe Pod.
    pub fn parse(log: &str) -> Self {
        let mut parsed = Self {
            answers: BTreeMap::new(),
            unreachable: None,
            other: None,
        };
        for line in log.lines() {
            let mut fields = line.split(' ');
            let (Some(ANSWER), Some(name), Some(status), Some(text)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                parsed.other = Some(line.to_string());
                continue;
            };
            let (Ok(status), Some(text)) = (status.parse::<u16>(), unhex(text)) else {
                continue;
            };
            let answer = match status {
                0 => {
                    parsed.unreachable = Some(text.trim().to_string());
                    continue;
                }
                200..=299 => DryRun::Accepted,
                _ => DryRun::Refused(status_message(text)),
            };
            parsed.answers.insert(name.to_string(), answer);
        }
        parsed
    }

    /// The answer to `request`; an error when there is none.
    pub fn get(&self, request: Request) -> Result<DryRun> {
        self.answers.get(request.name()).cloned().ok_or_else(|| {
            AdminError::Cluster(match (&self.unreachable, &self.other) {
                (Some(reason), _) => {
                    format!("the probe Pod cannot reach the API server: {reason}")
                }
                (None, Some(line)) => format!("the probe Pod printed no answer, but: {line}"),
                (None, None) => "the probe Pod printed no answer".to_string(),
            })
        })
    }
}

/// The message of a Kubernetes `Status`, else the whole answer.
fn status_message(answer: String) -> String {
    serde_json::from_str::<Value>(&answer)
        .ok()
        .and_then(|status| status["message"].as_str().map(str::to_string))
        .unwrap_or(answer)
}

fn unhex(text: &str) -> Option<String> {
    let bytes = text
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    use super::*;

    /// A log line as the script prints it.
    pub(crate) fn answer_line(name: &str, status: u16, answer: &str) -> String {
        let hex: String = answer.bytes().map(|byte| format!("{byte:02x}")).collect();
        format!("{ANSWER} {name} {status:03} {hex}\n")
    }

    fn pods() -> TaskPods {
        let pod = |name: &str| json!({"kind": "Pod", "metadata": {"name": name, "note": "it's \"x\" $HOME"}});
        TaskPods {
            control: pod("control"),
            privileged: pod("privileged"),
            host_path: pod("host-path"),
            net_admin: pod("net-admin"),
            without_filter: pod("without-filter"),
        }
    }

    /// Runs the script with `curl` replaced by `curl_script`; the script's
    /// output and the arguments of each call, one per line.
    fn run_script(dir: &Path, curl_script: &str) -> (String, Vec<Vec<String>>) {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("token"), "secret-token").unwrap();
        let curl = bin.join("curl");
        std::fs::write(
            &curl,
            format!(
                "#!/bin/sh\ncat > \"$CALLS.stdin\"\nprintf '%s\\n' \"$@\" >> \"$CALLS\"\n\
                 echo == >> \"$CALLS\"\n{curl_script}"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let calls = dir.join("calls");
        let path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new("sh")
            .args(["-c", SCRIPT])
            .envs(script_env("team-ns", "narsor-controller-state", &pods()))
            .env("PROBE_ACCOUNT_DIR", dir)
            .env("KUBERNETES_SERVICE_HOST", "fd00::1")
            .env("KUBERNETES_SERVICE_PORT", "443")
            .env("CALLS", &calls)
            .env("PATH", format!("{}:{path}", bin.display()))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert!(std::fs::read_to_string(dir.join("calls.stdin"))
            .unwrap()
            .contains("Bearer secret-token"));
        let calls = std::fs::read_to_string(calls)
            .unwrap()
            .split("==\n")
            .filter(|call| !call.is_empty())
            .map(|call| call.lines().map(str::to_string).collect())
            .collect();
        (String::from_utf8(output.stdout).unwrap(), calls)
    }

    #[test]
    fn the_probe_sends_only_dry_runs_and_its_answers_are_read_back() {
        let dir = std::env::temp_dir().join(format!("narsor-admin-{}", uuid::Uuid::new_v4()));
        // Accepts the control; refuses the rest with a Status of two lines.
        let (log, calls) = run_script(
            &dir,
            r#"case "$*" in
*'"name":"control"'*) printf '{"kind": "Pod"}\n201' ;;
*) printf '{"kind": "Status",\n "message": "admission webhook \\"k\\" denied the request: ż"}\n\n403' ;;
esac
"#,
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let base = "https://[fd00::1]:443/api/v1/namespaces/team-ns";
        let create = format!("{base}/pods?dryRun=All");
        let delete = format!("{base}/persistentvolumeclaims/narsor-controller-state?dryRun=All");
        let sent: Vec<(&str, &str)> = calls
            .iter()
            .map(|call| {
                let at = call.iter().position(|arg| arg == "--request").unwrap();
                (call[at + 1].as_str(), call.last().unwrap().as_str())
            })
            .collect();
        assert_eq!(
            sent,
            [
                ("POST", create.as_str()),
                ("POST", &create),
                ("POST", &create),
                ("POST", &create),
                ("POST", &create),
                ("DELETE", &delete),
            ]
        );
        // The API server ignores the URL's dryRun of a DELETE with a body.
        assert!(
            !calls[5].iter().any(|arg| arg.starts_with("--data")),
            "{:?}",
            calls[5]
        );
        for (call, pod) in calls.iter().zip([
            pods().control,
            pods().privileged,
            pods().host_path,
            pods().net_admin,
            pods().without_filter,
        ]) {
            assert!(call.contains(&pod.to_string()), "{call:?}");
        }
        assert!(
            !log.contains("secret") && !calls.concat().concat().contains("secret-token"),
            "the token is neither printed nor an argument"
        );

        let answers = ProbeAnswers::parse(&log);
        assert_eq!(answers.get(Request::ControlPod).unwrap(), DryRun::Accepted);
        for request in [
            Request::PrivilegedPod,
            Request::HostPathPod,
            Request::NetAdminPod,
            Request::WithoutFilterPod,
            Request::StatePvcDelete,
        ] {
            assert_eq!(
                answers.get(request).unwrap(),
                DryRun::Refused("admission webhook \"k\" denied the request: ż".to_string())
            );
        }
    }

    #[test]
    fn a_missing_answer_is_an_error_with_its_reason() {
        let cut = format!("{}sh: noise\n", answer_line("control", 201, ""));
        let cut = ProbeAnswers::parse(&cut);
        assert_eq!(cut.get(Request::ControlPod).unwrap(), DryRun::Accepted);
        let error = cut.get(Request::PrivilegedPod).unwrap_err().to_string();
        assert!(error.contains("sh: noise"), "{error}");

        let unreachable = ProbeAnswers::parse(&answer_line(
            "control",
            0,
            "curl: (28) Connection timed out",
        ));
        let error = unreachable
            .get(Request::StatePvcDelete)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Connection timed out"), "{error}");
    }

    #[test]
    fn the_probe_pod_is_restricted_and_not_a_task_pod() {
        let pod = probe_pod(
            "p",
            "ns",
            "narsor-controller",
            "r/x@sha256:0",
            "state",
            &pods(),
        );
        let container = &pod["spec"]["containers"][0];
        for kind in ["requests", "limits"] {
            for resource in ["cpu", "memory"] {
                assert!(container["resources"][kind][resource].is_string());
            }
        }
        assert_eq!(pod["spec"]["securityContext"]["runAsNonRoot"], true);
        assert!(pod["spec"].get("volumes").is_none());
        assert_eq!(pod["spec"]["activeDeadlineSeconds"], PROBE_TIMEOUT_SECS);
        let labels = pod["metadata"]["labels"].as_object().unwrap();
        for task_or_workload in ["app.kubernetes.io/managed-by", "app.kubernetes.io/name"] {
            assert!(!labels.contains_key(task_or_workload));
        }
    }
}
