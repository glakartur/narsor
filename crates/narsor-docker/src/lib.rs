//! The `docker` CLI behind a trait, an in-memory Docker for tests, and the
//! task image check and build, shared by the local controller's Docker mode
//! and its one-shot `local image check|build`.
//!
//! - [`docker`]: the `docker` CLI behind the [`docker::DockerTransport`] trait.
//! - [`docker_fake`]: an in-memory Docker for tests.
//! - [`task_image`]: the Dockerfile, build context and build of a task image,
//!   and the check of a definition against the published record.

pub mod docker;
pub mod docker_fake;
mod supervise;
pub mod task_image;
