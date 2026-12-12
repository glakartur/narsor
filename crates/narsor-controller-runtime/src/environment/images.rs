//! Image resolution for an environment: every image a task pulls is pinned
//! to a digest.

use narsor_model::domain::runtime_catalog::TaskImageConfig;
use narsor_model::domain::{ImageError, ImageSource, ImageSpec, ResolvedImage};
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
    /// The configuration field, such as `runtime.yaml bundle`.
    pub field: String,
    /// What is wrong with the image.
    pub error: ImageError,
}

/// Why the global task image cannot be the base of a task that runs in an
/// image.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TaskImageProblem {
    /// The image has components and no built image is recorded.
    #[error(
        "the global task image has components and was never built: run `narsor-cli image \
         build --push <registry-prefix>` and update the catalogue, or name an image in \
         'globals.image' of the workflow"
    )]
    NeedsBuild,
    /// A component copies host configuration, which an image cannot carry.
    #[error(
        "task image component '{component}' copies host files into HOME ('home'), which a \
         task that runs in an image cannot do: install the files in the image or deliver them \
         as a secret file"
    )]
    HomeUnsupported {
        /// The component.
        component: String,
    },
    /// The recorded image was built from another definition.
    #[error(
        "the built task image '{image}' was built from another task_image (its base or \
         components changed): run `narsor-cli image build --push <registry-prefix>` again and \
         update the catalogue"
    )]
    Stale {
        /// The recorded image.
        image: String,
    },
    /// The base or the built image is unusable.
    #[error(transparent)]
    Image(#[from] ImageProblem),
}

/// The global task image as a task that runs in an image uses it: its base
/// when it has no components, else the image `narsor-cli image build`
/// recorded for the current definition.
pub fn global_task_image(global: &TaskImageConfig) -> Result<ResolvedImage, TaskImageProblem> {
    if global.components.is_empty() {
        return Ok(resolve_image(
            "runtime.yaml task_image.base",
            &global.base,
            ImageSource::GlobalTaskImage,
        )?);
    }
    let Some(built) = &global.built else {
        return Err(TaskImageProblem::NeedsBuild);
    };
    // `home` first: a rebuild would not fix it.
    if let Some(component) = global.components.iter().find(|c| !c.home.is_empty()) {
        return Err(TaskImageProblem::HomeUnsupported {
            component: component.name.clone(),
        });
    }
    if built.fingerprint != global.fingerprint() {
        return Err(TaskImageProblem::Stale {
            image: built.image.clone(),
        });
    }
    Ok(resolve_image(
        "runtime.yaml task_image.built.image",
        &ImageSpec::pinned(built.image.clone()),
        ImageSource::GlobalTaskImage,
    )?)
}
