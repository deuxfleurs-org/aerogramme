use super::*;
use crate::history::History;
use crate::watcher::K2vWatch;
use crate::checkpoint::list_checkpoints;

pub(crate) struct BayouEngine<S: BayouState> {
    pub(crate) history: RwLock<History<S>>,
    pub(crate) watch: Arc<K2vWatch>,
    path: String,
    key: Key,
    storage: storage::Store,
    last_try_checkpoint: RwLock<Option<Instant>>,
}

impl<S: BayouState> BayouEngine<S> {
    pub(crate) async fn new(creds: &Credentials, path: String) -> Result<Self> {
        let watch = K2vWatch::new(creds, &path).await?;

        Ok(Self {
            path,
            storage: creds.storage.clone(),
            key: creds.keys.master.clone(),
            history: RwLock::new(History::new()),
            last_try_checkpoint: RwLock::new(None),
            watch,
        })
    }

    // returns the state obtained after the sync has been done
    pub(crate) async fn sync(&self) -> Result<S> {
        let mut history = self.history.write().await;

        // 1. List checkpoints
        let checkpoints = list_checkpoints(&self.storage, &self.path).await?;
        tracing::debug!("(sync) listed checkpoints: {:?}", checkpoints);

        // 2. Load last checkpoint if different from currently used one
        let checkpoint = if let Some((ts, key)) = checkpoints.last() {
            if ts == &history.checkpoint.0 {
                (*ts, None)
            } else {
                tracing::debug!("(sync) loading checkpoint: {}", key);

                let buf = self
                    .storage
                    .blob_fetch(&storage::BlobRef(key.to_string()))
                    .await?
                    .value;
                tracing::debug!("(sync) checkpoint body length: {}", buf.len());

                let ck = S::open_decode(&buf, &self.key)?;
                (*ts, Some(ck))
            }
        } else {
            (Timestamp::zero(), None)
        };

        if history.checkpoint.0 > checkpoint.0 {
            bail!("Loaded checkpoint is more recent than stored one");
        }

        if let Some(ck) = checkpoint.1 {
            tracing::debug!(
                "(sync) updating checkpoint to loaded state at {:?}",
                checkpoint.0
            );
            history.checkpoint = (checkpoint.0, ck);
        };

        // remove from history events before checkpoint
        history.ops = std::mem::take(&mut history.ops)
            .into_iter()
            .skip_while(|(ts, _, _)| *ts < history.checkpoint.0)
            .collect();

        // 3. List all operations starting from checkpoint
        let ts_ser = history.checkpoint.0.to_string();
        tracing::debug!("(sync) looking up operations starting at {}", ts_ser);
        let ops_map = self
            .storage
            .row_fetch_batch(&storage::Selector::Range {
                shard: &self.path,
                sort_begin: Some(&ts_ser),
                sort_end: None,
            })
            .await?;

        let mut ops = vec![];
        for row_value in ops_map {
            let row = row_value.row_ref;
            let sort_key = row.uid.sort;
            let ts = sort_key
                .parse::<Timestamp>()
                .map_err(|_| anyhow!("Invalid operation timestamp: {}", sort_key))?;

            let val = row_value.value;
            if val.len() != 1 {
                bail!("Invalid operation, has {} values", val.len());
            }
            match &val[0] {
                storage::Alternative::Value(v) => {
                    let op = S::Op::open_decode(v, &self.key)?;
                    tracing::trace!("(sync) operation {}: {:?}", sort_key, op);
                    ops.push((ts, op));
                }
                storage::Alternative::Tombstone => {
                    continue;
                }
            }
        }
        ops.sort_by_key(|(ts, _)| *ts);
        tracing::debug!("(sync) {} operations", ops.len());

        if ops.len() < history.ops.len() {
            bail!("Some operations have disappeared from storage!");
        }

        // 4. Check that first operation has same timestamp as checkpoint (if not zero)
        if history.checkpoint.0 != Timestamp::zero() && ops[0].0 != history.checkpoint.0 {
            bail!(
                "First operation in listing doesn't have timestamp that corresponds to checkpoint"
            );
        }

        // 5. Apply all operations in order
        // Hypothesis: before the loaded checkpoint, operations haven't changed
        // between what's on storage and what we used to calculate the state in RAM here.
        let i0 = history
            .ops
            .iter()
            .zip(ops.iter())
            .take_while(|((ts1, _, _), (ts2, _))| ts1 == ts2)
            .count();

        if ops.len() > i0 {
            // Remove operations from first position where histories differ
            history.ops.truncate(i0);

            // Look up last calculated state which we have saved and start from there.
            let mut last_state = (0, &history.checkpoint.1);
            for (i, (_, _, state_opt)) in history.ops.iter().enumerate().rev() {
                if let Some(state) = state_opt {
                    last_state = (i + 1, state);
                    break;
                }
            }

            // Calculate state at the end of this common part of the history
            let mut state = last_state.1.clone();
            for (_, op, _) in history.ops[last_state.0..].iter() {
                state = state.apply(op);
            }

            // Now, apply all operations retrieved from storage after the common part
            for (ts, op) in ops.drain(i0..) {
                state = state.apply(&op);
                if (history.ops.len() + 1) % KEEP_STATE_EVERY == 0 {
                    history.ops.push((ts, op, Some(state.clone())));
                } else {
                    history.ops.push((ts, op, None));
                }
            }

            // Always save final state as result of last operation
            history.ops.last_mut().unwrap().2 = Some(state.clone());
            Ok(state)
        } else {
            Ok(history.current_state().clone())
        }
    }

    pub(crate) async fn push(&self, op: S::Op) -> Result<()> {
        {
            let mut history = self.history.write().await;

            let ts = Timestamp::after(history.current_timestamp());

            let row_val = storage::RowVal::new(
                storage::RowRef::new(&self.path, &ts.to_string()),
                op.seal_encode(&self.key)?,
            );
            self.storage.row_update(vec![row_val]).await?;

            let new_state = history.current_state().apply(&op);
            history.ops.push((ts, op, Some(new_state)));

            // Clear previously saved state in history if not required
            let hlen = history.ops.len();
            if hlen >= 2 && (hlen - 1) % KEEP_STATE_EVERY != 0 {
                history.ops[hlen - 2].2 = None;
            }
        }

        self.checkpoint().await?;

        Ok(())
    }

    // -- Internal operations

    /// Save a new checkpoint if previous checkpoint is too old
    async fn checkpoint(&self) -> Result<()> {
        {
            match *self.last_try_checkpoint.read().await {
                Some(ts) if Instant::now() - ts < CHECKPOINT_INTERVAL / 5 => return Ok(()),
                _ => (),
            }
        }

        let mut last_try_checkpoint = self.last_try_checkpoint.write().await;
        let res = self.checkpoint_internal().await;
        if res.is_ok() {
            *last_try_checkpoint = Some(Instant::now());
        }
        res
    }

    async fn checkpoint_internal(&self) -> Result<()> {
        self.sync().await?;

        let existing_checkpoints = list_checkpoints(&self.storage, &self.path).await?;
        tracing::debug!("(cp) listed checkpoints: {:?}", existing_checkpoints);

        let (ts_cp, state_cp) = {
            let history = self.history.read().await;

            // Check what would be the possible time for a checkpoint in the history we have
            let now = now_msec() as i128;
            let i_cp = match history
                .ops
                .iter()
                .enumerate()
                .rev()
                .skip_while(|(_, (ts, _, _))| {
                    (now - ts.msec as i128) < CHECKPOINT_INTERVAL.as_millis() as i128
                })
                .map(|(i, _)| i)
                .next()
            {
                Some(i) => i,
                None => {
                    tracing::debug!("(cp) Oldest operation is too recent to trigger checkpoint");
                    return Ok(());
                }
            };

            if i_cp < CHECKPOINT_MIN_OPS {
                tracing::debug!("(cp) Not enough old operations to trigger checkpoint");
                return Ok(());
            }

            let ts_cp = history.ops[i_cp].0;
            tracing::debug!(
                "(cp) we could checkpoint at time {} (index {} in history)",
                ts_cp.to_string(),
                i_cp
            );

            // Check existing checkpoints: if last one is too recent, don't checkpoint again.

            if let Some(last_cp) = existing_checkpoints.last() {
                if (ts_cp.msec as i128 - last_cp.0.msec as i128)
                    < CHECKPOINT_INTERVAL.as_millis() as i128
                {
                    tracing::debug!(
                        "(cp) last checkpoint is too recent: {}, not checkpointing",
                        last_cp.0.to_string()
                    );
                    return Ok(());
                }
            }

            tracing::debug!("(cp) saving checkpoint at {}", ts_cp.to_string());

            // Calculate state at time of checkpoint
            let mut last_known_state = (0, &history.checkpoint.1);
            for (i, (_, _, st)) in history.ops[..i_cp].iter().enumerate() {
                if let Some(s) = st {
                    last_known_state = (i + 1, s);
                }
            }
            let mut state_cp = last_known_state.1.clone();
            for (_, op, _) in history.ops[last_known_state.0..i_cp].iter() {
                state_cp = state_cp.apply(op);
            }

            (ts_cp, state_cp)
        };

        // Serialize and save checkpoint
        let cryptoblob = state_cp.seal_encode(&self.key)?;
        tracing::debug!("(cp) checkpoint body length: {}", cryptoblob.len());

        let blob_val = storage::BlobVal::new(
            storage::BlobRef(format!("{}/checkpoint/{}", self.path, ts_cp.to_string())),
            cryptoblob.into(),
        );
        self.storage.blob_insert(blob_val).await?;

        // Drop old checkpoints (but keep at least CHECKPOINTS_TO_KEEP of them)
        let ecp_len = existing_checkpoints.len();
        if ecp_len + 1 > CHECKPOINTS_TO_KEEP {
            let last_to_keep = ecp_len + 1 - CHECKPOINTS_TO_KEEP;

            // Delete blobs
            for (_ts, key) in existing_checkpoints[..last_to_keep].iter() {
                tracing::debug!("(cp) drop old checkpoint {}", key);
                self.storage
                    .blob_rm(&storage::BlobRef(key.to_string()))
                    .await?;
            }

            // Delete corresponding range of operations
            let ts_ser = existing_checkpoints[last_to_keep].0.to_string();
            self.storage
                .row_delete_batch(&storage::Selector::Range {
                    shard: &self.path,
                    sort_begin: None,
                    sort_end: Some(&ts_ser),
                })
                .await?
        }

        Ok(())
    }
}
