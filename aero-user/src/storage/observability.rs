use crate::storage::*;

#[derive(Debug)]
pub struct CollectStoreMetrics<T>(T);

impl<T> CollectStoreMetrics<T> {
    pub fn new(inner: T) -> Self {
        Self(inner)
    }
}

#[async_trait]
impl<T: IStore + std::marker::Sync> IStore for CollectStoreMetrics<T> {
    async fn row_fetch(&self, shard: &str, sort: &str) -> Result<ConcurrentRowVal, StorageError> {
        self.0.row_fetch(shard, sort).await
    }

    async fn row_fetch_batch<'a>(
        &self,
        select: &Selector<'a>,
    ) -> Result<Vec<ConcurrentRowVal>, StorageError> {
        self.0.row_fetch_batch(select).await
    }

    async fn row_delete_batch<'a>(&self, select: &Selector<'a>) -> Result<(), StorageError> {
        self.0.row_delete_batch(select).await
    }

    async fn row_update(&self, values: Vec<RowVal>) -> Result<(), StorageError> {
        self.0.row_update(values).await
    }

    async fn row_poll(&self, row_ref: &RowRef) -> Result<ConcurrentRowVal, StorageError> {
        self.0.row_poll(row_ref).await
    }

    async fn row_poll_range<'a>(
        &self,
        select: &RangeSelector<'a>,
        seen_marker: Option<&str>,
    ) -> Result<PollRangeResult, StorageError> {
        self.0.row_poll_range(select, seen_marker).await
    }

    async fn blob_fetch(&self, blob_ref: &BlobRef) -> Result<BlobVal, StorageError> {
        self.0.blob_fetch(blob_ref).await
    }

    async fn blob_insert(&self, blob_val: BlobVal) -> Result<String, StorageError> {
        self.0.blob_insert(blob_val).await
    }

    async fn blob_copy(&self, src: &BlobRef, dst: &BlobRef) -> Result<(), StorageError> {
        self.0.blob_copy(src, dst).await
    }

    async fn blob_list(&self, prefix: &str) -> Result<Vec<BlobRef>, StorageError> {
        self.0.blob_list(prefix).await
    }

    async fn blob_rm(&self, blob_ref: &BlobRef) -> Result<(), StorageError> {
        self.0.blob_rm(blob_ref).await
    }

    fn unique(&self) -> UnicityBuffer {
        self.0.unique()
    }
}
