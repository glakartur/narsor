//! Bootstrap enrollment (plan C, Task 1): the server registers a pre-shared
//! one-time code for one named backend, and ignores it once that backend
//! has a controller identity.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use narsor_engine::auth::ControllerKey;
use narsor_engine::controller_protocol::wire::CreateEnrollmentRequest;
use narsor_engine::controller_protocol::{BootstrapOutcome, ProtocolError, ProtocolService};
use narsor_engine::orchestration::{Clock, ControlPlane};
use narsor_engine::persistence::ServerStatePaths;

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CODE: &str = "nse.enr-0123456789abcdef0123456789abcdef.0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Debug, Default)]
struct ShiftedClock(std::sync::Mutex<chrono::Duration>);

impl ShiftedClock {
    fn advance(&self, by: chrono::Duration) {
        *self.0.lock().expect("the shift") += by;
    }
}

impl Clock for ShiftedClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + *self.0.lock().expect("the shift")
    }
}

struct Fixture {
    service: ProtocolService,
    clock: Arc<ShiftedClock>,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A control plane with the backend `k8s` registered.
fn fixture() -> Fixture {
    let root = std::env::temp_dir().join(format!("narsor-bootstrap-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).expect("state root");
    let launch = crate::environment_support::seeded_resolver(&root);
    narsor_engine::environment::EnvironmentCatalog::new(&root)
        .save_backend(&crate::environment_support::backend("k8s"))
        .expect("register the backend");
    let clock = Arc::new(ShiftedClock::default());
    let service = ProtocolService::new(
        ControlPlane::with_clock(
            ServerStatePaths::new(&root),
            Arc::clone(&clock) as Arc<dyn Clock>,
        ),
        launch,
    );
    Fixture {
        service,
        clock,
        root,
    }
}

fn register(service: &ProtocolService, code: &str) -> Result<BootstrapOutcome, ProtocolError> {
    service.register_bootstrap_enrollment("k8s", Some("narsor-controller".to_string()), code)
}

fn enroll(service: &ProtocolService, code: &str) -> Result<String, ProtocolError> {
    service
        .enroll(narsor_engine::auth::pop::signed_enrollment_request(
            code,
            &ControllerKey::generate(),
        ))
        .map(|enrolled| enrolled.controller_id)
}

fn refusal_code(error: ProtocolError) -> String {
    match error {
        ProtocolError::BadRequest { code, .. } => code.to_string(),
        other => format!("{other:?}"),
    }
}

#[test]
fn a_bootstrap_code_enrolls_one_controller_of_its_backend() {
    let fixture = fixture();
    let outcome = register(&fixture.service, CODE).expect("register");
    assert!(
        matches!(outcome, BootstrapOutcome::Registered { .. }),
        "{outcome:?}"
    );

    let controller_id = enroll(&fixture.service, CODE).expect("the code enrolls");
    let record = fixture
        .service
        .credentials()
        .controller(&controller_id)
        .expect("read")
        .expect("the identity exists");
    assert_eq!(record.backend_id.as_str(), "k8s");
    assert_eq!(record.name.as_deref(), Some("narsor-controller"));

    let again = enroll(&fixture.service, CODE).expect_err("a code enrolls once");
    assert!(matches!(again, ProtocolError::Unauthorized), "{again:?}");
}

#[test]
fn bootstrap_is_ignored_once_the_backend_has_a_controller() {
    for row in ["bootstrap-redeemed", "owner-enrolled", "revoked"] {
        let fixture = fixture();
        match row {
            "bootstrap-redeemed" => {
                register(&fixture.service, CODE).expect("register");
                enroll(&fixture.service, CODE).expect("enroll");
            }
            _ => {
                let code = fixture
                    .service
                    .create_enrollment("k8s", CreateEnrollmentRequest::default())
                    .expect("owner code");
                let id = enroll(&fixture.service, &code.enrollment_code).expect("enroll");
                if row == "revoked" {
                    fixture.service.revoke_controller(&id).expect("revoke");
                }
            }
        }
        let outcome = register(&fixture.service, CODE).expect("register again");
        assert!(
            matches!(outcome, BootstrapOutcome::ControllerExists),
            "{row}: {outcome:?}"
        );
        assert!(
            enroll(&fixture.service, CODE).is_err(),
            "{row}: the code must not enroll"
        );
    }
}

#[test]
fn a_restart_before_enrollment_rearms_the_same_code() {
    let fixture = fixture();
    register(&fixture.service, CODE).expect("register");
    fixture.clock.advance(chrono::Duration::hours(25));
    assert!(
        enroll(&fixture.service, CODE).is_err(),
        "an expired code enrolls nobody"
    );

    let outcome = register(&fixture.service, CODE).expect("register after the restart");
    assert!(
        matches!(outcome, BootstrapOutcome::Registered { .. }),
        "{outcome:?}"
    );
    enroll(&fixture.service, CODE).expect("the re-armed code enrolls");
}

#[test]
fn bootstrap_inputs_are_refused() {
    let fixture = fixture();
    let local = fixture
        .service
        .register_bootstrap_enrollment("local", None, CODE)
        .expect_err("local is refused");
    assert_eq!(refusal_code(local), "invalid_bootstrap_backend");

    let missing = fixture
        .service
        .register_bootstrap_enrollment("missing", None, CODE)
        .expect("an unknown backend is an outcome");
    assert!(
        matches!(missing, BootstrapOutcome::BackendMissing),
        "{missing:?}"
    );

    let bad_codes = [
        String::new(),
        "abc".to_string(),
        "nse.enr-x.short".to_string(),
        format!("nsr.enr-x.{SECRET}"),
        format!("nse.enr/x.{SECRET}"),
    ];
    for code in bad_codes {
        let error = register(&fixture.service, &code).expect_err("a malformed code is refused");
        assert_eq!(refusal_code(error), "invalid_bootstrap_code", "{code:?}");
    }
}
