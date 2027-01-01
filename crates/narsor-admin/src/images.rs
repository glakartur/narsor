//! The image set of a release (`images.json`, schema 1), from a file or
//! from a release tag.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::{AdminError, Result};

/// Where an image set comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagesSource {
    /// A local `images.json`.
    File(PathBuf),
    /// A release tag (`v1.4.0`), fetched from the release URL template.
    Tag(String),
}

impl ImagesSource {
    /// An existing file wins; otherwise the argument must be a release tag
    /// `v<major>.<minor>.<patch>[-+suffix]`.
    pub fn parse(arg: &str) -> Result<Self> {
        if Path::new(arg).is_file() {
            return Ok(Self::File(PathBuf::from(arg)));
        }
        if is_release_tag(arg) {
            return Ok(Self::Tag(arg.to_string()));
        }
        Err(AdminError::Invalid(format!(
            "--images '{arg}' is neither an existing images.json file nor a release tag like v1.4.0"
        )))
    }
}

fn is_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let (core, suffix) = match rest.find(['-', '+']) {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && suffix.is_none_or(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// The images of one release, every one pinned by digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSet {
    /// The release version, without a leading `v`.
    pub version: String,
    /// The server image.
    pub server: String,
    /// The controller image.
    pub controller: String,
    /// The runtime image: the runtime bundle of the task Pods.
    pub runtime: String,
    /// The `egress-init` image: applies the firewall rules of a task Pod.
    pub egress_init: String,
    /// The `egress-filter` image: the filter sidecar of a task Pod.
    pub egress_filter: String,
    /// Every other image of the release (`gateway`, and `task-base`, which
    /// releases still ship as a base for task images but the instance
    /// chart does not use).
    pub extra: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ImagesJson {
    schema: u32,
    version: String,
    images: BTreeMap<String, String>,
}

impl ImageSet {
    /// Parses an `images.json`. With `expected_tag`, its `version` must be
    /// that tag without the `v`.
    pub fn parse(json: &str, expected_tag: Option<&str>) -> Result<Self> {
        let refuse = |why: String| AdminError::Invalid(format!("images.json is refused: {why}"));
        let file: ImagesJson =
            serde_json::from_str(json).map_err(|error| refuse(error.to_string()))?;
        if file.schema != 1 {
            return Err(refuse(format!(
                "schema {} is not supported (this narsor-admin reads schema 1)",
                file.schema
            )));
        }
        if let Some(tag) = expected_tag {
            let expected = tag.strip_prefix('v').unwrap_or(tag);
            if file.version != expected {
                return Err(refuse(format!(
                    "it names version {}, but {tag} was asked for",
                    file.version
                )));
            }
        }
        for (key, image) in &file.images {
            check_image(image).map_err(|why| refuse(format!("images.{key}: {why}")))?;
        }
        let mut images = file.images;
        let mut take = |key: &str| {
            images
                .remove(key)
                .ok_or_else(|| refuse(format!("images.{key} is missing")))
        };
        Ok(Self {
            version: file.version,
            server: take("server")?,
            controller: take("controller")?,
            runtime: take("runtime")?,
            egress_init: take("egress-init")?,
            egress_filter: take("egress-filter")?,
            extra: images,
        })
    }

    /// Loads the image set of `source`; a tag is fetched from
    /// `url_template` with `{tag}` replaced.
    pub fn load(source: &ImagesSource, url_template: &str) -> Result<Self> {
        match source {
            ImagesSource::File(path) => {
                let text = std::fs::read_to_string(path).map_err(|error| {
                    AdminError::Invalid(format!("cannot read {}: {error}", path.display()))
                })?;
                Self::parse(&text, None)
            }
            ImagesSource::Tag(tag) => {
                let url = url_template.replace("{tag}", tag);
                let fetch_error = |error: reqwest::Error| {
                    AdminError::Failed(format!("cannot fetch {url}: {error}"))
                };
                let text = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .map_err(fetch_error)?
                    .get(&url)
                    .send()
                    .and_then(reqwest::blocking::Response::error_for_status)
                    .and_then(reqwest::blocking::Response::text)
                    .map_err(fetch_error)?;
                Self::parse(&text, Some(tag))
            }
        }
    }
}

/// `<lower-case name>@sha256:<64 hex>`.
pub(crate) fn check_image(image: &str) -> std::result::Result<(), String> {
    let Some((name, digest)) = image.split_once('@') else {
        return Err(format!("'{image}' is not pinned by digest (name@sha256:…)"));
    };
    let hex = digest.strip_prefix("sha256:").unwrap_or("");
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!(
            "'{image}' has no sha256 digest of 64 lower-case hex characters"
        ));
    }
    let repository = name.rsplit('/').next().unwrap_or(name);
    let valid_name = !name.is_empty()
        && name.contains('/')
        && !repository.contains(':')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"./_:-".contains(&b));
    if !valid_name {
        return Err(format!(
            "'{name}' is not a lower-case <registry>/<repository> name without a tag"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn images_json(schema: u32, version: &str, server: &str, skip: Option<&str>) -> String {
        let mut images = serde_json::Map::new();
        for key in [
            "server",
            "controller",
            "runtime",
            "task-base",
            "gateway",
            "egress-init",
            "egress-filter",
        ] {
            if Some(key) == skip {
                continue;
            }
            let image = if key == "server" {
                server.to_string()
            } else {
                format!("ghcr.io/x/narsor-{key}@{DIGEST}")
            };
            images.insert(key.to_string(), image.into());
        }
        serde_json::json!({"schema": schema, "version": version, "images": images}).to_string()
    }

    #[test]
    fn image_sets_are_refused() {
        let server = format!("ghcr.io/x/narsor-server@{DIGEST}");
        for (json, tag, problem) in [
            (images_json(2, "1.4.0", &server, None), None, "schema 2"),
            (
                images_json(1, "1.4.0", &server, Some("controller")),
                None,
                "images.controller",
            ),
            (
                images_json(1, "1.4.0", "ghcr.io/x/narsor-server:1.4.0", None),
                None,
                "images.server",
            ),
            (
                images_json(
                    1,
                    "1.4.0",
                    &format!("ghcr.io/X/Narsor-server@{DIGEST}"),
                    None,
                ),
                None,
                "images.server",
            ),
            (
                images_json(1, "1.3.0", &server, None),
                Some("v1.4.0"),
                "version 1.3.0",
            ),
        ] {
            let error = ImageSet::parse(&json, tag).expect_err(problem).to_string();
            assert!(error.contains(problem), "{problem}: {error}");
        }

        let set = ImageSet::parse(&images_json(1, "1.4.0", &server, None), Some("v1.4.0"))
            .expect("a valid set");
        assert_eq!(set.server, server);
        assert_eq!(
            set.extra.get("gateway").map(String::as_str),
            Some(format!("ghcr.io/x/narsor-gateway@{DIGEST}").as_str())
        );
    }

    #[test]
    fn images_json_with_the_egress_images_fills_the_chart_values() {
        let server = format!("ghcr.io/x/narsor-server@{DIGEST}");
        let set = ImageSet::parse(&images_json(1, "1.4.0", &server, None), None).unwrap();
        assert_eq!(
            set.egress_init,
            format!("ghcr.io/x/narsor-egress-init@{DIGEST}")
        );
        assert_eq!(
            set.egress_filter,
            format!("ghcr.io/x/narsor-egress-filter@{DIGEST}")
        );
        assert!(!set.extra.contains_key("egress-init"));
    }

    #[test]
    fn an_images_json_without_egress_images_is_refused_for_this_release() {
        let server = format!("ghcr.io/x/narsor-server@{DIGEST}");
        for key in ["egress-init", "egress-filter"] {
            let error = ImageSet::parse(&images_json(1, "1.4.0", &server, Some(key)), None)
                .expect_err(key)
                .to_string();
            assert!(
                error.contains(&format!("images.{key} is missing")),
                "{error}"
            );
        }
    }

    #[test]
    fn images_source_parse() {
        let dir = std::env::temp_dir().join(format!("narsor-admin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("images.json");
        std::fs::write(&file, "{}").unwrap();
        let path = file.to_str().unwrap();
        assert_eq!(
            ImagesSource::parse(path).unwrap(),
            ImagesSource::File(file.clone())
        );
        assert_eq!(
            ImagesSource::parse("v1.4.0").unwrap(),
            ImagesSource::Tag("v1.4.0".to_string())
        );
        assert!(ImagesSource::parse("v1.4.0-rc.1").is_ok());
        assert!(ImagesSource::parse("1.4.0").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
