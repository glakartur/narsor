//! Image resolution for an environment: every image a task pulls is pinned
//! to a digest.

use narsor_model::domain::{ImageDigest, ImageError, ImageSource, ImageSpec, ResolvedImage};
use narsor_protocol::controller::TaskImageReference;
use thiserror::Error;

/// `spec`, pinned: refused unless it carries a digest. `field` names the
/// configuration it came from in the error.
pub fn resolve_image(
    field: &str,
    spec: &ImageSpec,
    source: ImageSource,
) -> Result<ResolvedImage, ImageProblem> {
    let (reference, digest) = spec.check().map_err(|error| ImageProblem {
        field: field.to_string(),
        error,
    })?;
    Ok(ResolvedImage {
        reference: spec.reference.clone(),
        pinned: reference.pinned(&digest),
        digest,
        source,
    })
}

/// An image that cannot be used, with the field that names it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{field}: {error}")]
pub struct ImageProblem {
    /// The configuration field, such as `the runtime bundle`.
    pub field: String,
    /// What is wrong with the image.
    pub error: ImageError,
}

/// The published task image `image` as a task pins it
/// ([`ImageSource::PublishedTaskImage`]).
///
/// A registry image is pinned as `repository@digest`. A local image id
/// (`sha256:…`, an image of one Docker daemon) has no repository, so its
/// reference, digest and pinned form are all the id: `docker run` takes
/// the id as it is, and the identity of the environment still covers the
/// exact image. Only the local controller on that daemon accepts it.
pub fn published_image(image: &TaskImageReference) -> Result<ResolvedImage, ImageProblem> {
    const FIELD: &str = "the published task image";
    match image {
        TaskImageReference::Registry { reference } => resolve_image(
            FIELD,
            &ImageSpec::pinned(reference.clone()),
            ImageSource::PublishedTaskImage,
        ),
        TaskImageReference::Local { id, .. } => {
            let digest = ImageDigest::parse(id.as_str()).map_err(|error| ImageProblem {
                field: FIELD.to_string(),
                error,
            })?;
            Ok(ResolvedImage {
                reference: id.clone(),
                pinned: id.clone(),
                digest,
                source: ImageSource::PublishedTaskImage,
            })
        }
        TaskImageReference::Unrecognized => Err(ImageProblem {
            field: FIELD.to_string(),
            error: ImageError::InvalidReference {
                reference: String::new(),
                reason: "its kind is unknown to this controller".to_string(),
            },
        }),
    }
}
