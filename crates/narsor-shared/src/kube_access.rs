//! How a component reaches the Kubernetes API server of its own cluster:
//! the address, the service-account token (re-read on every request — the
//! kubelet rotates it) and the cluster's CA bundle, the only roots trusted.
//! Shared by `narsor-controller` and `narsor-gateway`.

use std::fmt;
use std::path::{Path, PathBuf};

/// Where the in-cluster service-account files are mounted.
pub const SERVICE_ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

/// Where a bearer token comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// No `Authorization` header (a test API server, a proxy that adds it).
    None,
    /// A fixed token.
    Static(String),
    /// A file re-read on every request.
    File(PathBuf),
}

impl fmt::Debug for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Static(_) => f.write_str("Static(<redacted>)"),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
        }
    }
}

/// How to reach one namespace of one API server.
#[derive(Debug, Clone)]
pub struct ClusterAccess {
    /// Base URL of the API server, e.g. `https://10.0.0.1:443`.
    pub api_server: String,
    /// The namespace task resources live in.
    pub namespace: String,
    /// The bearer token.
    pub token: TokenSource,
    /// PEM CA bundle the API server's certificate must chain to; `None`
    /// uses the platform's web roots (rarely right for a cluster).
    pub ca_pem: Option<Vec<u8>>,
}

impl ClusterAccess {
    /// Explicit access, for tests and for a controller outside the cluster.
    pub fn explicit(api_server: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            api_server: api_server.into(),
            namespace: namespace.into(),
            token: TokenSource::None,
            ca_pem: None,
        }
    }

    /// The access a Pod has to its own cluster: `KUBERNETES_SERVICE_HOST` /
    /// `_PORT`, the mounted service-account token and CA bundle, and — unless
    /// `namespace` overrides it — the Pod's own namespace.
    pub fn in_cluster(namespace: Option<String>) -> Result<Self, String> {
        Self::in_cluster_from(Path::new(SERVICE_ACCOUNT_DIR), namespace, |name| {
            std::env::var(name).ok()
        })
    }

    /// [`Self::in_cluster`] with the directory and environment supplied.
    pub fn in_cluster_from(
        dir: &Path,
        namespace: Option<String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let host = env("KUBERNETES_SERVICE_HOST")
            .filter(|host| !host.is_empty())
            .ok_or("KUBERNETES_SERVICE_HOST is not set: not running inside a cluster")?;
        let port = env("KUBERNETES_SERVICE_PORT").unwrap_or_else(|| "443".to_string());
        // An IPv6 service address needs brackets in a URL.
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        let ca_path = dir.join("ca.crt");
        let ca_pem = std::fs::read(&ca_path)
            .map_err(|error| format!("cannot read {}: {error}", ca_path.display()))?;
        let namespace = match namespace {
            Some(namespace) => namespace,
            None => {
                let path = dir.join("namespace");
                std::fs::read_to_string(&path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?
                    .trim()
                    .to_string()
            }
        };
        Ok(Self {
            api_server: format!("https://{host}:{port}"),
            namespace,
            token: TokenSource::File(dir.join("token")),
            ca_pem: Some(ca_pem),
        })
    }
}

impl TokenSource {
    /// The token, `None` without one; a file is re-read on every call.
    pub fn read(&self) -> Result<Option<String>, String> {
        match self {
            Self::None => Ok(None),
            Self::Static(token) => Ok(Some(token.clone())),
            Self::File(path) => std::fs::read_to_string(path)
                .map(|token| Some(token.trim().to_string()))
                .map_err(|error| format!("cannot read the API token {}: {error}", path.display())),
        }
    }
}

impl ClusterAccess {
    /// A reqwest client from `builder` trusting only the cluster's CA bundle,
    /// when it has one.
    pub fn http_client(
        &self,
        mut builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::Client, String> {
        if let Some(pem) = &self.ca_pem {
            let certificates = reqwest::Certificate::from_pem_bundle(pem)
                .map_err(|error| format!("invalid CA bundle: {error}"))?;
            if certificates.is_empty() {
                return Err("the CA bundle holds no certificate".to_string());
            }
            // Only the cluster's CA: a public CA must not be able to stand in
            // for the API server.
            builder = builder.tls_certs_only(certificates);
        }
        builder
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_cluster_access_reads_the_mounted_service_account() {
        let dir = std::env::temp_dir().join(format!("narsor-sa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ca.crt"), b"pem").unwrap();
        std::fs::write(dir.join("namespace"), b"narsor-tasks\n").unwrap();
        let env = |name: &str| match name {
            "KUBERNETES_SERVICE_HOST" => Some("fd00::1".to_string()),
            "KUBERNETES_SERVICE_PORT" => Some("6443".to_string()),
            _ => None,
        };
        let access = ClusterAccess::in_cluster_from(&dir, None, env).unwrap();
        assert_eq!(access.api_server, "https://[fd00::1]:6443");
        assert_eq!(access.namespace, "narsor-tasks");
        assert_eq!(access.token, TokenSource::File(dir.join("token")));
        let overridden = ClusterAccess::in_cluster_from(&dir, Some("other".into()), env).unwrap();
        assert_eq!(overridden.namespace, "other");
        assert!(ClusterAccess::in_cluster_from(&dir, None, |_| None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_static_token_never_prints() {
        assert!(!format!("{:?}", TokenSource::Static("hunter2".into())).contains("hunter2"));
    }

    #[test]
    fn a_token_file_is_read_again_on_every_call() {
        let path = std::env::temp_dir().join(format!("narsor-token-{}", std::process::id()));
        std::fs::write(&path, "first\n").unwrap();
        let source = TokenSource::File(path.clone());
        assert_eq!(source.read().unwrap().as_deref(), Some("first"));
        std::fs::write(&path, "second").unwrap();
        assert_eq!(source.read().unwrap().as_deref(), Some("second"));
        let _ = std::fs::remove_file(&path);
        assert!(source.read().is_err());
    }
}
