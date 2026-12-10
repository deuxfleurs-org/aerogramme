use prometheus::{
    register_histogram_vec, register_int_counter, register_int_counter_vec, register_int_gauge,
    HistogramVec, IntCounter, IntCounterVec, IntGauge,
};

use crate::storage::*;

// --- Metrics definition
lazy_static::lazy_static! {
    pub static ref STORAGE_INSTANCE_LIVE: IntGauge = register_int_gauge!(
        "storage_instance_live",
        "Number of storage instances in memory.",
    ).unwrap();

    pub static ref STORAGE_INSTANCE_CREATED: IntCounter = register_int_counter!(
        "storage_instance_created_total",
        "Total number of storage instances created.",
    ).unwrap();

    pub static ref STORAGE_ROW_QUERY_DURATION: HistogramVec = register_histogram_vec!(
        "storage_row_query_duration_seconds",
        "Row queries duration",
        &["op", "batch"],
    ).unwrap();

    pub static ref STORAGE_ROW_QUERY_ERRORS: IntCounterVec = register_int_counter_vec!(
        "storage_row_query_errors_total",
        "Number of row query errors",
        &["op", "batch", "error"],
    ).unwrap();

    pub static ref STORAGE_BLOB_QUERY_DURATION: HistogramVec = register_histogram_vec!(
        "storage_blob_query_duration_seconds",
        "Row queries duration",
        &["op"],
    ).unwrap();

    pub static ref STORAGE_BLOB_QUERY_ERRORS: IntCounterVec = register_int_counter_vec!(
        "storage_blob_query_errors_total",
        "Number of blob query errors",
        &["op", "error"],
    ).unwrap();
}

// --- Decorator

#[derive(Debug)]
pub struct CollectStoreMetrics<T>(T);

impl<T> CollectStoreMetrics<T> {
    pub fn new(inner: T) -> Self {
        STORAGE_INSTANCE_CREATED.inc();
        STORAGE_INSTANCE_LIVE.inc();
        Self(inner)
    }

    fn register_row_error(&self, op: &str, batch: &str, e: &StorageError) {
        let err_label = match e {
            StorageError::NotFound => "not_found",
            _ => "internal",
        };
        STORAGE_ROW_QUERY_ERRORS
            .with_label_values(&[op, batch, err_label])
            .inc();
    }

    fn register_blob_error(&self, op: &str, e: &StorageError) {
        let err_label = match e {
            StorageError::NotFound => "not_found",
            _ => "internal",
        };
        STORAGE_BLOB_QUERY_ERRORS
            .with_label_values(&[op, err_label])
            .inc();
    }
}

impl<T> Drop for CollectStoreMetrics<T> {
    fn drop(&mut self) {
        STORAGE_INSTANCE_LIVE.dec();
    }
}

#[async_trait]
impl<T: IStore + std::marker::Sync> IStore for CollectStoreMetrics<T> {
    async fn row_fetch(&self, shard: &str, sort: &str) -> Result<ConcurrentRowVal, StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["fetch", "false"]);
        let timer = metric.start_timer();
        let res = self.0.row_fetch(shard, sort).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("fetch", "false", e);
        }

        // Forward
        res
    }

    async fn row_fetch_batch<'a>(
        &self,
        select: &Selector<'a>,
    ) -> Result<Vec<ConcurrentRowVal>, StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["fetch", "true"]);
        let timer = metric.start_timer();
        let res = self.0.row_fetch_batch(select).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("fetch", "true", e);
        }

        // Forward
        res
    }

    async fn row_delete_batch<'a>(&self, select: &Selector<'a>) -> Result<(), StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["delete", "true"]);
        let timer = metric.start_timer();
        let res = self.0.row_delete_batch(select).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("delete", "true", e);
        }

        // Forward
        res
    }

    async fn row_update(&self, values: Vec<RowVal>) -> Result<(), StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["update", "true"]);
        let timer = metric.start_timer();
        let res = self.0.row_update(values).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("update", "true", e);
        }

        // Forward
        res
    }

    async fn row_poll(&self, row_ref: &RowRef) -> Result<ConcurrentRowVal, StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["poll", "false"]);
        let timer = metric.start_timer();
        let res = self.0.row_poll(row_ref).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("poll", "false", e);
        }

        // Forward
        res
    }

    async fn row_poll_range<'a>(
        &self,
        select: &RangeSelector<'a>,
        seen_marker: Option<&str>,
    ) -> Result<PollRangeResult, StorageError> {
        // Timing
        let metric = STORAGE_ROW_QUERY_DURATION.with_label_values(&["poll", "true"]);
        let timer = metric.start_timer();
        let res = self.0.row_poll_range(select, seen_marker).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_row_error("poll", "true", e);
        }

        // Forward
        res
    }

    async fn blob_fetch(&self, blob_ref: &BlobRef) -> Result<BlobVal, StorageError> {
        // Timing
        let metric = STORAGE_BLOB_QUERY_DURATION.with_label_values(&["fetch"]);
        let timer = metric.start_timer();
        let res = self.0.blob_fetch(blob_ref).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_blob_error("fetch", e);
        }

        // Forward
        res
    }

    async fn blob_insert(&self, blob_val: BlobVal) -> Result<String, StorageError> {
        // Timing
        let metric = STORAGE_BLOB_QUERY_DURATION.with_label_values(&["insert"]);
        let timer = metric.start_timer();
        let res = self.0.blob_insert(blob_val).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_blob_error("insert", e);
        }

        // Forward
        res
    }

    async fn blob_copy(&self, src: &BlobRef, dst: &BlobRef) -> Result<(), StorageError> {
        // Timing
        let metric = STORAGE_BLOB_QUERY_DURATION.with_label_values(&["copy"]);
        let timer = metric.start_timer();
        let res = self.0.blob_copy(src, dst).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_blob_error("copy", e);
        }

        // Forward
        res
    }

    async fn blob_list(&self, prefix: &str) -> Result<Vec<BlobRef>, StorageError> {
        // Timing
        let metric = STORAGE_BLOB_QUERY_DURATION.with_label_values(&["list"]);
        let timer = metric.start_timer();
        let res = self.0.blob_list(prefix).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_blob_error("list", e);
        }

        // Forward
        res
    }

    async fn blob_rm(&self, blob_ref: &BlobRef) -> Result<(), StorageError> {
        // Timing
        let metric = STORAGE_BLOB_QUERY_DURATION.with_label_values(&["delete"]);
        let timer = metric.start_timer();
        let res = self.0.blob_rm(blob_ref).await;
        timer.observe_duration();

        // Error path
        if let Err(ref e) = res {
            self.register_blob_error("delete", e);
        }

        // Forward
        res
    }

    fn unique(&self) -> UnicityBuffer {
        self.0.unique()
    }
}
