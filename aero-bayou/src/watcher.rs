use super::*;
use crate::checkpoint::list_checkpoints;

// ---- Bayou watch in K2V ----

pub(crate) struct K2vWatch {
    pub(crate) learnt_remote_update: Arc<Notify>,
}

impl K2vWatch {
    /// Creates a new watch and launches subordinate threads.
    /// These threads hold Weak pointers to the struct;
    /// they exit when the Arc is dropped.
    pub(crate) async fn new(creds: &Credentials, path: &str) -> Result<Arc<Self>> {
        let storage = creds.storage.clone();
        let learnt_remote_update = Arc::new(Notify::new());

        let watch = Arc::new(K2vWatch {
            learnt_remote_update,
        });

        tokio::spawn(Self::background_task(
            Arc::downgrade(&watch),
            path.to_string(),
            storage,
        ));

        Ok(watch)
    }

    pub(crate) async fn background_task(
        self_weak: Weak<Self>,
        path: String,
        storage: storage::Store,
    ) {
        let remote_update = match Weak::upgrade(&self_weak) {
            None => return,
            Some(this) => this.learnt_remote_update.clone(),
        };

        let mut seen_marker: Option<String> = None;
        let mut start_poll_at: Option<String> = None;

        while let Some(this) = Weak::upgrade(&self_weak) {
            tracing::debug!("bayou k2v watch bg loop iter ({})", &path);

            let range_select = storage::RangeSelector::Range {
                shard: &path,
                sort_begin: start_poll_at.as_deref(),
                sort_end: None,
            };
            tokio::select!(
                // Needed to exit: will force a loop iteration every minutes,
                // that will stop the loop if other Arc references have been dropped
                // and free resources. Otherwise we would be blocked waiting forever...
                _ = tokio::time::sleep(Duration::from_secs(60)) => continue,

                // Watch if another instance has modified the log
                update = storage.row_poll_range(&range_select, seen_marker.as_deref()) => {
                    match update {
                        Err(e) => {
                            error!("Error in bayou k2v wait value changed: {}", e);
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        Ok(res) => {
                            // The two codepaths that modify the log are:
                            // - when pushing a new log entry (`.push()`)
                            // - when deleting old log entries during checkpointing (`.checkpoint()`)
                            //
                            // We want to send an update in the first case, but
                            // not in the second case, which corresponds to
                            // internal bookkeeping.
                            //
                            // We thus discard updated values that are older
                            // than the latest checkpoint. As a small
                            // optimization we also continue to poll only
                            // starting from that checkpoint.
                            seen_marker = Some(res.seen_marker);
                            match list_checkpoints(&storage, &path).await {
                                Err(e) => {
                                    error!("Error in bayou k2v listing checkpoints: {}", e)
                                },
                                Ok(checkpoints) => {
                                    if let Some((_, last_checkpoint)) = checkpoints.last() {
                                        // in the future, start watching from this checkpoint
                                        start_poll_at = Some(last_checkpoint.to_string());
                                        if res.value.iter().all(|cv| cv.row_ref.uid.sort < *last_checkpoint) {
                                            // do not notify if all the updated values are before the checkpoint
                                            continue;
                                        }
                                    }
                                }
                            }
                            tracing::debug!(values=?res.value, "(watch) learnt remote update, notifying");
                            this.learnt_remote_update.notify_waiters();
                        }
                    }
                }
            );
        }

        // unblock listeners
        remote_update.notify_waiters();
        tracing::info!("bayou k2v watch bg loop exiting");
    }
}
