//! The four calls that the approval makes to the server of an instance.

use futures::future::BoxFuture;
use narsor_api_client::api::{ApiClient, CatalogueWriteError, ClientError};
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueCommitResponse, CatalogueStatusResponse, CatalogueVersionId,
    CatalogueVersionResponse,
};

/// The server of one instance. [`ApiClient`] is the real one.
pub trait CatalogueServer: Send + Sync {
    fn status(&self) -> BoxFuture<'_, Result<CatalogueStatusResponse, ClientError>>;

    /// The active or the previous version, with its files.
    fn version(&self, number: u64) -> BoxFuture<'_, Result<CatalogueVersionResponse, ClientError>>;

    fn commit<'a>(
        &'a self,
        request: &'a CatalogueCommitRequest,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>>;

    fn restore<'a>(
        &'a self,
        expected: &'a CatalogueVersionId,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>>;
}

impl CatalogueServer for ApiClient {
    fn status(&self) -> BoxFuture<'_, Result<CatalogueStatusResponse, ClientError>> {
        Box::pin(self.catalogue_status())
    }

    fn version(&self, number: u64) -> BoxFuture<'_, Result<CatalogueVersionResponse, ClientError>> {
        Box::pin(self.catalogue_version(number))
    }

    fn commit<'a>(
        &'a self,
        request: &'a CatalogueCommitRequest,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        Box::pin(self.commit_catalogue(request))
    }

    fn restore<'a>(
        &'a self,
        expected: &'a CatalogueVersionId,
    ) -> BoxFuture<'a, Result<CatalogueCommitResponse, CatalogueWriteError>> {
        Box::pin(self.restore_catalogue(expected))
    }
}
