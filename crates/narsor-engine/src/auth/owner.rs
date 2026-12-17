//! The installation owner of a network-mode control plane (R31-R33, R38).
//!
//! A network installation belongs to exactly one OIDC identity, bound in one
//! of two ways:
//!
//! * **by deployment configuration** — `server.owner_subject` names the subject of
//!   the configured issuer; the binding is (re)written at every start, so the
//!   configuration stays the authority;
//! * **by a one-time claim** — with no owner configured or recorded, the
//!   daemon generates a claim code at startup, prints it and stores it `0600`
//!   for the operator. The first identity with a valid token that presents
//!   it becomes the owner; the code is then destroyed. Claims are serialized,
//!   so of concurrent claims exactly one wins.
//!
//! * **by an owner rule** — `server.owner_claim` = `server.owner_value`
//!   ([`OwnerConfig::Rule`]). In `first_binding` mode the first verified
//!   token whose claim matches binds its `(iss, sub)` (lazily, under the
//!   store's lock); in `every_request` mode every request compares the
//!   claim and the owner is the rule itself ([`OwnerRule::owner_ref`]). A
//!   rule never issues a claim code.
//!
//! Every other identity gets no access at all.
//!
//! # Built to change later (R33)
//!
//! The record carries a revision and says how it was bound. Changing the
//! owner is [`OwnerStore::rebind`]: a new revision, the old identity refused
//! from the next request on (and its open streams closed by the gate). No
//! transfer API is exposed in this version; the deployment configuration is
//! the only way to rebind, and tasks keep the owner they were created by.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::controller_protocol::credentials::constant_time_eq;
use crate::persistence::{
    read_json, write_json_atomic_with_mode, PersistenceError, ServerStatePaths,
};

use narsor_protocol::controller::OwnerRef;

use super::oidc::{OidcIdentity, VerifiedToken};

pub use narsor_protocol::api::{OwnerBindingSource, OwnerMatch};

/// Current schema version of [`OwnerRecord`].
pub const OWNER_RECORD_VERSION: u32 = 1;

/// Current schema version of the claim record.
const CLAIM_RECORD_VERSION: u32 = 1;

/// Mode of every file this module writes: the claim code is a credential,
/// and the owner record says whom to impersonate.
const AUTH_FILE_MODE: u32 = 0o600;

/// Prefix of a claim code, so an operator recognises one.
const CLAIM_CODE_PREFIX: &str = "nsclaim";

/// Prefix of the owner ref of an `every_request` rule. No identity ref
/// (`oidc:…`) can start with it.
const RULE_OWNER_REF_PREFIX: &str = "oidc-rule:";

/// Who owns the installation, as the deployment configures it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OwnerConfig {
    /// Nobody: the one-time claim code decides.
    #[default]
    None,
    /// This subject of the configured issuer, bound at every start
    /// (`server.owner_subject`, or a `sub` rule in `first_binding` mode).
    Subject(String),
    /// The identity whose token carries the configured claim value.
    Rule(OwnerRule),
}

/// An owner rule: a claim, its value and how it applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerRule {
    /// The claim name.
    pub claim: String,
    /// The value it must hold, byte for byte.
    pub value: String,
    /// When the rule is consulted.
    pub mode: OwnerMatch,
}

impl OwnerRule {
    /// Whether `token` matches the rule (a JSON string claim equal to the
    /// value; an `email` must also be verified).
    pub fn matches(&self, token: &VerifiedToken) -> bool {
        token.claim_matches(&self.claim, &self.value)
    }

    /// The owner ref of tasks in `every_request` mode:
    /// `oidc-rule:<iss>#<claim>=<value>`, claim and value percent-encoded
    /// so `#` and `=` in them stay unambiguous.
    pub fn owner_ref(&self, issuer: &str) -> OwnerRef {
        OwnerRef::new(format!(
            "{RULE_OWNER_REF_PREFIX}{issuer}#{}={}",
            percent_encode(&self.claim),
            percent_encode(&self.value)
        ))
    }

    fn binding(&self) -> RuleBinding {
        RuleBinding {
            claim: self.claim.clone(),
            value: self.value.clone(),
        }
    }
}

/// The rule an owner record was bound by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleBinding {
    /// The claim name.
    pub claim: String,
    /// The value it held.
    pub value: String,
}

/// What a verified token may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authorization {
    /// The owner; tasks are scoped to this ref.
    Owner(OwnerRef),
    /// Anybody else.
    NotOwner,
}

/// The owner rule in force, for the status routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleState {
    /// How the rule applies.
    pub mode: OwnerMatch,
    /// Whether a matching token can act as the owner now: a `first_binding`
    /// rule bound its owner; an `every_request` rule always is.
    pub bound: bool,
}

/// The durable record of the installation owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRecord {
    /// Schema version.
    pub record_version: u32,
    /// The owner's issuer.
    pub issuer: String,
    /// The owner's subject.
    pub subject: String,
    /// How the binding was made.
    pub bound_by: OwnerBindingSource,
    /// The owner rule that bound it, when one did. Absent in records of
    /// older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<RuleBinding>,
    /// When.
    pub bound_at: DateTime<Utc>,
    /// Grows with every rebinding, so a change of owner is never silent.
    pub revision: u64,
}

impl OwnerRecord {
    /// The owner's identity.
    pub fn identity(&self) -> OidcIdentity {
        OidcIdentity::new(&self.issuer, &self.subject)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaimRecord {
    record_version: u32,
    code_digest: String,
    created_at: DateTime<Utc>,
}

/// A freshly generated claim code. `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct ClaimCode(String);

impl ClaimCode {
    fn generate() -> Self {
        Self(format!(
            "{CLAIM_CODE_PREFIX}-{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ))
    }

    /// The code as the operator hands it on.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ClaimCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaimCode(<redacted>)")
    }
}

/// The ownership situation the daemon starts in.
#[derive(Debug)]
pub enum StartupOwnership {
    /// The installation has an owner.
    Owned(OwnerRecord),
    /// Nobody owns it yet; the code is printed and stored at `code_file`.
    Unclaimed {
        /// The one-time code.
        code: ClaimCode,
        /// Where the operator can read it again.
        code_file: std::path::PathBuf,
    },
    /// An owner rule decides, and no identity is bound yet: a
    /// `first_binding` rule waits for its first matching token; an
    /// `every_request` rule never binds one.
    Ruled(OwnerMatch),
}

/// What a claim achieved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The caller is now the owner.
    Claimed(OwnerRecord),
    /// The caller already was the owner; nothing changed.
    AlreadyOwner(OwnerRecord),
    /// Refused: a wrong or spent code, or another owner. Deliberately one
    /// variant, so the response cannot tell which.
    Refused,
}

/// A failure of the ownership records themselves.
#[derive(Debug, thiserror::Error)]
pub enum OwnerStoreError {
    /// Reading or writing failed.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    /// The record is newer than this binary understands.
    #[error("the owner record has version {0}, newer than this version of narsor supports")]
    UnsupportedVersion(u32),
    /// The recorded owner belongs to another issuer than the configured one,
    /// so nobody could ever act as the owner.
    #[error(
        "the installation is owned by an identity of issuer '{recorded}', but server.oidc.issuer \
         is '{configured}'; set server.owner_subject to rebind the owner to the new issuer"
    )]
    IssuerMismatch {
        /// The recorded owner's issuer.
        recorded: String,
        /// The configured issuer.
        configured: String,
    },
}

struct OwnerState {
    owner: Option<OwnerRecord>,
    claim_digest: Option<String>,
    /// The code of `claim_digest`, kept in memory only, for the internal
    /// status route of the platform admin.
    claim_code: Option<ClaimCode>,
}

/// The installation owner, in memory and on disk.
///
/// Every request consults the in-memory copy; every change is written
/// before it takes effect there, so a crash never leaves the process
/// believing in an owner the disk does not know.
pub struct OwnerStore {
    paths: ServerStatePaths,
    issuer: String,
    rule: Option<OwnerRule>,
    state: Mutex<OwnerState>,
}

impl std::fmt::Debug for OwnerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerStore")
            .field("issuer", &self.issuer)
            .field("owner", &self.owner())
            .finish_non_exhaustive()
    }
}

impl OwnerStore {
    /// Opens the ownership records under `paths` for `issuer`.
    ///
    /// With [`OwnerConfig::Subject`], that identity is (re)bound as the
    /// owner. With [`OwnerConfig::Rule`], no claim code is issued (a leftover
    /// one is removed); a `first_binding` rule keeps a recorded owner only
    /// when that rule of this issuer bound it. With [`OwnerConfig::None`], a
    /// recorded owner stays; with neither, a new claim code is generated — a
    /// restart invalidates the previous one.
    pub fn open(
        paths: &ServerStatePaths,
        issuer: &str,
        config: &OwnerConfig,
    ) -> Result<(Self, StartupOwnership), OwnerStoreError> {
        let store = Self {
            paths: paths.clone(),
            issuer: issuer.to_string(),
            rule: match config {
                OwnerConfig::Rule(rule) => Some(rule.clone()),
                _ => None,
            },
            state: Mutex::new(OwnerState {
                owner: None,
                claim_digest: None,
                claim_code: None,
            }),
        };
        let recorded = store.read_owner()?;
        let startup = match (config, recorded) {
            (OwnerConfig::Rule(rule), recorded) => {
                store.remove_claim()?;
                store.open_with_rule(rule, recorded)
            }
            (OwnerConfig::Subject(subject), recorded) => {
                let identity = OidcIdentity::new(issuer, subject);
                let record = match recorded {
                    Some(record) if record.identity() == identity => record,
                    _ => store.rebind(&identity, OwnerBindingSource::Configuration)?,
                };
                store.lock().owner = Some(record.clone());
                store.remove_claim()?;
                StartupOwnership::Owned(record)
            }
            (OwnerConfig::None, Some(record)) => {
                if record.issuer != issuer {
                    return Err(OwnerStoreError::IssuerMismatch {
                        recorded: record.issuer,
                        configured: issuer.to_string(),
                    });
                }
                store.lock().owner = Some(record.clone());
                store.remove_claim()?;
                StartupOwnership::Owned(record)
            }
            (OwnerConfig::None, None) => {
                let code = store.issue_claim()?;
                StartupOwnership::Unclaimed {
                    code,
                    code_file: paths.claim_code_file(),
                }
            }
        };
        Ok((store, startup))
    }

    /// The configuration is the authority: a recorded owner counts only
    /// when this very rule of this issuer bound it. An `every_request` rule
    /// does not use the record at all.
    fn open_with_rule(&self, rule: &OwnerRule, recorded: Option<OwnerRecord>) -> StartupOwnership {
        if rule.mode == OwnerMatch::EveryRequest {
            return StartupOwnership::Ruled(OwnerMatch::EveryRequest);
        }
        match recorded {
            Some(record)
                if record.rule.as_ref() == Some(&rule.binding())
                    && record.issuer == self.issuer =>
            {
                self.lock().owner = Some(record.clone());
                StartupOwnership::Owned(record)
            }
            recorded => {
                if let Some(record) = recorded {
                    tracing::warn!(
                        subject = %record.subject,
                        "auth: the recorded owner was not bound by the configured owner rule; \
                         waiting for the first matching token"
                    );
                }
                StartupOwnership::Ruled(OwnerMatch::FirstBinding)
            }
        }
    }

    /// What `token` may do: the one ownership decision of every request.
    ///
    /// Without a rule, the token's identity must be the owner's. With a
    /// `first_binding` rule and no owner yet, the first matching token
    /// becomes the owner; the record is written under the store's lock, so
    /// of concurrent matching tokens exactly one binds. With an
    /// `every_request` rule, the claim is compared on every call and the
    /// owner ref is the rule's.
    pub fn authorize(&self, token: &VerifiedToken) -> Result<Authorization, OwnerStoreError> {
        let identity = &token.identity;
        if let Some(rule) = self
            .rule
            .as_ref()
            .filter(|rule| rule.mode == OwnerMatch::EveryRequest)
        {
            return Ok(if identity.issuer == self.issuer && rule.matches(token) {
                Authorization::Owner(rule.owner_ref(&self.issuer))
            } else {
                Authorization::NotOwner
            });
        }
        let mut state = self.lock();
        if let Some(owner) = &state.owner {
            return Ok(if owner.identity() == *identity {
                Authorization::Owner(identity.owner_ref())
            } else {
                Authorization::NotOwner
            });
        }
        let Some(rule) = &self.rule else {
            return Ok(Authorization::NotOwner);
        };
        if identity.issuer != self.issuer || !rule.matches(token) {
            return Ok(Authorization::NotOwner);
        }
        let previous = self.read_owner()?;
        let record = self.write_owner(
            identity,
            OwnerBindingSource::Rule,
            Some(rule.binding()),
            previous.as_ref(),
        )?;
        tracing::info!(
            subject = %record.subject,
            revision = record.revision,
            "auth: the owner rule bound the installation owner"
        );
        state.owner = Some(record);
        Ok(Authorization::Owner(identity.owner_ref()))
    }

    /// The owner ref of the tasks the installation itself creates (queue
    /// tasks): the bound owner's, or an `every_request` rule's.
    pub fn installation_owner_ref(&self) -> Option<OwnerRef> {
        match &self.rule {
            Some(rule) if rule.mode == OwnerMatch::EveryRequest => {
                Some(rule.owner_ref(&self.issuer))
            }
            _ => self.owner().map(|owner| owner.identity().owner_ref()),
        }
    }

    /// The owner rule in force, `None` without one.
    pub fn rule_state(&self) -> Option<RuleState> {
        let rule = self.rule.as_ref()?;
        Some(RuleState {
            mode: rule.mode,
            bound: match rule.mode {
                OwnerMatch::EveryRequest => true,
                OwnerMatch::FirstBinding => self.lock().owner.is_some(),
            },
        })
    }

    /// The configured issuer.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The configured owner rule, `None` without one.
    pub fn rule(&self) -> Option<&OwnerRule> {
        self.rule.as_ref()
    }

    /// The current owner, if the installation has one.
    pub fn owner(&self) -> Option<OwnerRecord> {
        self.lock().owner.clone()
    }

    /// Whether `identity` is the installation owner right now.
    pub fn is_owner(&self, identity: &OidcIdentity) -> bool {
        self.lock()
            .owner
            .as_ref()
            .is_some_and(|owner| owner.identity() == *identity)
    }

    /// Whether somebody owns the installation: a bound owner, or an
    /// `every_request` rule (whoever matches it is the owner).
    pub fn is_claimed(&self) -> bool {
        self.rule
            .as_ref()
            .is_some_and(|rule| rule.mode == OwnerMatch::EveryRequest)
            || self.lock().owner.is_some()
    }

    /// The claim code of this start, only while nobody owns the
    /// installation.
    pub fn pending_claim_code(&self) -> Option<ClaimCode> {
        let state = self.lock();
        if state.owner.is_some() {
            return None;
        }
        state.claim_code.clone()
    }

    /// Lets `identity` claim the unowned installation with `code`.
    ///
    /// Serialized by the store's lock: the first valid claim writes the
    /// owner and destroys the code before the lock is released, so every
    /// concurrent claim after it — the right code or not — is refused.
    /// With an owner rule there is no code, and every claim is refused.
    pub fn claim(
        &self,
        identity: &OidcIdentity,
        code: &str,
    ) -> Result<ClaimOutcome, OwnerStoreError> {
        if self.rule.is_some() {
            return Ok(ClaimOutcome::Refused);
        }
        let mut state = self.lock();
        if let Some(owner) = &state.owner {
            return Ok(if owner.identity() == *identity {
                ClaimOutcome::AlreadyOwner(owner.clone())
            } else {
                ClaimOutcome::Refused
            });
        }
        let valid = state
            .claim_digest
            .as_deref()
            .is_some_and(|stored| constant_time_eq(digest(code).as_bytes(), stored.as_bytes()));
        if !valid || identity.issuer != self.issuer {
            return Ok(ClaimOutcome::Refused);
        }
        let record = self.write_owner(identity, OwnerBindingSource::Claim, None, None)?;
        state.owner = Some(record.clone());
        state.claim_digest = None;
        state.claim_code = None;
        drop(state);
        self.remove_claim()?;
        Ok(ClaimOutcome::Claimed(record))
    }

    /// Binds `identity` as the owner, replacing any previous one (R33).
    ///
    /// The previous owner is refused from the next request on. The only
    /// caller in this version is startup with `server.owner_subject`; a future
    /// transfer flow is meant to go through here too.
    pub fn rebind(
        &self,
        identity: &OidcIdentity,
        source: OwnerBindingSource,
    ) -> Result<OwnerRecord, OwnerStoreError> {
        let previous = self.read_owner()?;
        if let Some(previous) = &previous {
            tracing::warn!(
                previous_subject = %previous.subject,
                subject = %identity.subject,
                "auth: the installation owner changes"
            );
        }
        let record = self.write_owner(identity, source, None, previous.as_ref())?;
        let mut state = self.lock();
        state.owner = Some(record.clone());
        state.claim_digest = None;
        state.claim_code = None;
        Ok(record)
    }

    fn write_owner(
        &self,
        identity: &OidcIdentity,
        source: OwnerBindingSource,
        rule: Option<RuleBinding>,
        previous: Option<&OwnerRecord>,
    ) -> Result<OwnerRecord, OwnerStoreError> {
        let record = OwnerRecord {
            record_version: OWNER_RECORD_VERSION,
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
            bound_by: source,
            rule,
            bound_at: Utc::now(),
            revision: previous.map_or(1, |previous| previous.revision + 1),
        };
        write_json_atomic_with_mode(&self.paths.owner_file(), &record, AUTH_FILE_MODE)?;
        Ok(record)
    }

    fn read_owner(&self) -> Result<Option<OwnerRecord>, OwnerStoreError> {
        let path = self.paths.owner_file();
        if !path.exists() {
            return Ok(None);
        }
        let record: OwnerRecord = read_json(&path)?;
        if record.record_version > OWNER_RECORD_VERSION {
            return Err(OwnerStoreError::UnsupportedVersion(record.record_version));
        }
        Ok(Some(record))
    }

    fn issue_claim(&self) -> Result<ClaimCode, OwnerStoreError> {
        let code = ClaimCode::generate();
        let record = ClaimRecord {
            record_version: CLAIM_RECORD_VERSION,
            code_digest: digest(code.expose()),
            created_at: Utc::now(),
        };
        write_json_atomic_with_mode(&self.paths.claim_file(), &record, AUTH_FILE_MODE)?;
        crate::persistence::write_atomic_with_mode(
            &self.paths.claim_code_file(),
            format!("{}\n", code.expose()).as_bytes(),
            AUTH_FILE_MODE,
        )?;
        let mut state = self.lock();
        state.claim_digest = Some(record.code_digest);
        state.claim_code = Some(code.clone());
        Ok(code)
    }

    fn remove_claim(&self) -> Result<(), OwnerStoreError> {
        for path in [self.paths.claim_file(), self.paths.claim_code_file()] {
            remove_if_present(&path)?;
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, OwnerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn remove_if_present(path: &Path) -> Result<(), OwnerStoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PersistenceError::io(path, error).into()),
    }
}

/// Percent-encodes every byte outside the URI unreserved set, so the result
/// holds no `#`, `=` or `%` of the input.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn digest(code: &str) -> String {
    let hash = Sha256::digest(code.as_bytes());
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier};

    use serde_json::{json, Value};

    use super::*;
    use crate::auth::oidc::TokenClaims;

    const ISSUER: &str = "https://issuer.example";

    /// A state root that deletes itself.
    struct State(PathBuf);

    impl State {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("narsor-owner-{}", uuid::Uuid::new_v4())))
        }

        fn paths(&self) -> ServerStatePaths {
            ServerStatePaths::new(&self.0)
        }

        fn open(&self, config: &OwnerConfig) -> (OwnerStore, StartupOwnership) {
            OwnerStore::open(&self.paths(), ISSUER, config).expect("open the owner store")
        }

        fn recorded(&self) -> Option<OwnerRecord> {
            let path = self.paths().owner_file();
            path.exists()
                .then(|| read_json(&path).expect("read the owner record"))
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn token(subject: &str, claims: Value) -> VerifiedToken {
        let Value::Object(mut claims) = claims else {
            panic!("claims are an object");
        };
        claims.insert("sub".to_string(), json!(subject));
        VerifiedToken {
            identity: OidcIdentity::new(ISSUER, subject),
            expires_at: Utc::now() + chrono::Duration::hours(1),
            claims: TokenClaims::new(claims),
        }
    }

    fn email(subject: &str, address: &str) -> VerifiedToken {
        token(subject, json!({"email": address, "email_verified": true}))
    }

    fn email_rule(value: &str, mode: OwnerMatch) -> OwnerConfig {
        OwnerConfig::Rule(OwnerRule {
            claim: "email".to_string(),
            value: value.to_string(),
            mode,
        })
    }

    fn owner_of(subject: &str) -> Authorization {
        Authorization::Owner(OidcIdentity::new(ISSUER, subject).owner_ref())
    }

    #[test]
    fn a_version_1_record_without_a_rule_loads_and_keeps_its_configured_owner() {
        // R17: records written before owner rules existed.
        let state = State::new();
        let v1 = json!({
            "record_version": 1,
            "issuer": ISSUER,
            "subject": "alice",
            "bound_by": "configuration",
            "bound_at": "2026-10-12T12:00:00Z",
            "revision": 3,
        });
        write_json_atomic_with_mode(&state.paths().owner_file(), &v1, AUTH_FILE_MODE).unwrap();

        let (store, startup) = state.open(&OwnerConfig::Subject("alice".to_string()));

        let StartupOwnership::Owned(record) = startup else {
            panic!("the configured owner stays: {startup:?}");
        };
        assert_eq!((record.revision, record.rule), (3, None), "not rebound");
        assert_eq!(
            store.authorize(&token("alice", json!({}))).unwrap(),
            owner_of("alice")
        );
        let written = std::fs::read_to_string(state.paths().owner_file()).unwrap();
        assert!(
            !written.contains("rule"),
            "no rule field without a rule: {written}"
        );
    }

    #[test]
    fn a_first_binding_rule_binds_the_first_matching_identity_for_good() {
        // AE1, AE2.
        let state = State::new();
        let (store, startup) = state.open(&email_rule("alice@x", OwnerMatch::FirstBinding));
        assert!(matches!(
            startup,
            StartupOwnership::Ruled(OwnerMatch::FirstBinding)
        ));

        let unverified = token("mallory", json!({"email": "alice@x"}));
        assert_eq!(
            store.authorize(&unverified).unwrap(),
            Authorization::NotOwner
        );
        assert_eq!(
            store.authorize(&email("alice", "alice@x")).unwrap(),
            owner_of("alice")
        );

        let record = state.recorded().expect("the binding is written");
        assert_eq!(record.identity(), OidcIdentity::new(ISSUER, "alice"));
        assert_eq!(record.bound_by, OwnerBindingSource::Rule);
        assert_eq!(
            record.rule,
            Some(RuleBinding {
                claim: "email".to_string(),
                value: "alice@x".to_string()
            })
        );
        assert_eq!(
            store.authorize(&email("bob", "alice@x")).unwrap(),
            Authorization::NotOwner,
            "the value moved to another identity after the binding"
        );
        assert_eq!(
            store.authorize(&email("alice", "alice@new")).unwrap(),
            owner_of("alice"),
            "the bound owner no longer needs the claim"
        );
        assert_eq!(
            store.rule_state(),
            Some(RuleState {
                mode: OwnerMatch::FirstBinding,
                bound: true
            })
        );
        assert_eq!(
            store.installation_owner_ref(),
            Some(OidcIdentity::new(ISSUER, "alice").owner_ref())
        );
    }

    #[test]
    fn an_every_request_rule_follows_the_claim_value() {
        // AE3.
        let state = State::new();
        let config = email_rule("alice#1=x@example.com", OwnerMatch::EveryRequest);
        let (store, startup) = state.open(&config);
        assert!(matches!(
            startup,
            StartupOwnership::Ruled(OwnerMatch::EveryRequest)
        ));
        let rule_ref =
            OwnerRef::new("oidc-rule:https://issuer.example#email=alice%231%3Dx%40example.com");

        let alice = email("alice", "alice#1=x@example.com");
        let bob = email("bob", "alice#1=x@example.com");
        assert_eq!(
            store.authorize(&alice).unwrap(),
            Authorization::Owner(rule_ref.clone())
        );
        assert_eq!(
            store.authorize(&bob).unwrap(),
            Authorization::Owner(rule_ref.clone())
        );
        assert_eq!(
            store.authorize(&email("alice", "alice@new")).unwrap(),
            Authorization::NotOwner
        );
        assert_eq!(store.installation_owner_ref(), Some(rule_ref));
        assert!(store.is_claimed());
        assert!(
            state.recorded().is_none(),
            "the record is not used in this mode"
        );
    }

    #[test]
    fn a_rule_issues_no_claim_code_and_refuses_every_claim() {
        // AE6, R4: a rule nobody matches yet leaves the instance unbound.
        let state = State::new();
        let (_, startup) = state.open(&OwnerConfig::None);
        let StartupOwnership::Unclaimed { code, .. } = startup else {
            panic!("no owner, no rule: a claim code");
        };

        let (store, startup) = state.open(&email_rule("nobody@x", OwnerMatch::FirstBinding));

        assert!(matches!(
            startup,
            StartupOwnership::Ruled(OwnerMatch::FirstBinding)
        ));
        assert!(!state.paths().claim_file().exists());
        assert!(!state.paths().claim_code_file().exists());
        assert!(store.pending_claim_code().is_none());
        assert!(!store.is_claimed());
        assert_eq!(
            store.rule_state(),
            Some(RuleState {
                mode: OwnerMatch::FirstBinding,
                bound: false
            })
        );
        let alice = OidcIdentity::new(ISSUER, "alice");
        assert_eq!(
            store.claim(&alice, code.expose()).unwrap(),
            ClaimOutcome::Refused
        );
        assert!(state.recorded().is_none());
    }

    #[test]
    fn a_restart_with_another_rule_value_drops_the_owner_until_a_new_match() {
        let state = State::new();
        let (store, _) = state.open(&email_rule("alice@x", OwnerMatch::FirstBinding));
        store.authorize(&email("alice", "alice@x")).unwrap();
        drop(store);

        let (same, startup) = state.open(&email_rule("alice@x", OwnerMatch::FirstBinding));
        assert!(
            matches!(startup, StartupOwnership::Owned(_)),
            "the same rule keeps it"
        );
        drop(same);

        let (store, startup) = state.open(&email_rule("bob@x", OwnerMatch::FirstBinding));
        assert!(matches!(
            startup,
            StartupOwnership::Ruled(OwnerMatch::FirstBinding)
        ));
        assert_eq!(
            store.authorize(&email("alice", "alice@x")).unwrap(),
            Authorization::NotOwner
        );
        assert_eq!(
            store.authorize(&email("bob", "bob@x")).unwrap(),
            owner_of("bob")
        );
        assert_eq!(state.recorded().unwrap().revision, 2);
    }

    #[test]
    fn of_two_concurrent_matching_tokens_exactly_one_binds() {
        let state = State::new();
        let (store, _) = state.open(&email_rule("shared@x", OwnerMatch::FirstBinding));
        let store = Arc::new(store);
        let barrier = Arc::new(Barrier::new(2));
        let results: Vec<Authorization> = ["alice", "bob"]
            .map(|subject| {
                let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    store.authorize(&email(subject, "shared@x")).unwrap()
                })
            })
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        let owners = results
            .iter()
            .filter(|result| matches!(result, Authorization::Owner(_)))
            .count();
        assert_eq!(owners, 1, "{results:?}");
        assert_eq!(state.recorded().unwrap().revision, 1);
    }
}
