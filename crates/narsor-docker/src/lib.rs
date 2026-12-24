//! The `docker` CLI behind a trait, an in-memory Docker for tests, and the
//! task image build, shared by the local controller's Docker mode and the
//! approval of a catalogue.
//!
//! - [`docker`]: the `docker` CLI behind the [`docker::DockerTransport`] trait.
//! - [`docker_fake`]: an in-memory Docker for tests.
//! - [`task_image`]: the Dockerfile, build context and build of a task image.

pub mod docker;
pub mod docker_fake;
mod supervise;
pub mod task_image;
