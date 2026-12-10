pub mod timestamp;
mod engine;
mod history;
mod watcher;
mod checkpoint;

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use log::error;
use tokio::sync::{Notify, RwLock};

use aero_user::cryptoblob::*;
use aero_user::login::Credentials;
use aero_user::migrate::Migrate;
use aero_user::storage;

use crate::timestamp::*;
use crate::engine::BayouEngine;

const KEEP_STATE_EVERY: usize = 64;

// Checkpointing interval constants: a checkpoint is not made earlier
// than CHECKPOINT_INTERVAL time after the last one, and is not made
// if there are less than CHECKPOINT_MIN_OPS new operations since last one.
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const CHECKPOINT_MIN_OPS: usize = 16;
// HYPOTHESIS: processes are able to communicate in a synchronous
// fashion in times that are small compared to CHECKPOINT_INTERVAL.
// More precisely, if a process tried to save an operation within the last
// CHECKPOINT_INTERVAL, we are sure to read it from storage if it was
// successfully saved (and if we don't read it, it means it has been
// definitely discarded due to an error).

// Keep at least two checkpoints, here three, to avoid race conditions
// between processes doing .checkpoint() and those doing .sync()
const CHECKPOINTS_TO_KEEP: usize = 3;

pub trait BayouState: Default + Clone + Migrate + Send + Sync {
    type Op: Clone + Migrate + std::fmt::Debug + Send + Sync;

    fn apply(&self, op: &Self::Op) -> Self;
}

/// A `Bayou<S>` is a handle over a value of type `S` that is stored in remote
/// storage and synchronized with other threads and replicas of aerogramme.
///
/// The core operations are:
/// - `state` to read the current state, i.e. a value of type `S`
/// - `push` to modify the state by applying a new operation
/// - `sync` to synchronize the state with the other replicas, importing their changes.
///
/// Note that remote changes (calls to `push` made from other replicas or
/// threads) are *only* made visible after calling `sync`. If `sync` is not
/// called, then a `Bayou<S>` behaves exactly like a local value of type `S`
/// (read by `state` and modified by `push`).
///
/// Also note that calls to `push` are immediately made available to other
/// replicas (as soon as they call `sync` themselves). In other words, `sync`
/// imports operations pushed from other replicas and makes them visible
/// locally.
///
/// It is thus *recommended* to call `sync` often, and preferably as soon as
/// possible before applying new operations with `push`: this way, the
/// operations apply to an up-to-date state, which minimizes the chances of
/// conflicts between concurrent operations.
///
/// A `Bayou<S>` is cheap to clone: copies share the same underlying resources.
/// Cloning is the recommended way of sharing access to the same underlying
/// storage. (Note: `S` should be itself cheap to clone. E.g. using immutable
/// structures datastructures is recommended.)
#[derive(Clone)]
pub struct Bayou<S: BayouState> {
    engine: Arc<BayouEngine<S>>,
    state: S,
}

impl<S: BayouState> Bayou<S> {
    /// Initialize a new instance of Bayou.
    ///
    /// This operation is not cheap. If you have an existing instance of `Bayou`
    /// for the same `creds` and `path`, you should instead `.clone()` it
    /// instead of creating a new one.
    pub async fn new(creds: &Credentials, path: String) -> Result<Self> {
        let engine = Arc::new(BayouEngine::<S>::new(creds, path).await?);
        let state = engine.history.read().await.current_state().clone();
        Ok(Self { engine, state })
    }

    /// Read the current state
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Applies a new operation on the state. Once this function returns,
    /// the operation has been safely persisted to storage backend.
    ///
    /// It is recommended to call `.sync()` before doing this, and even before
    /// calculating the `op` argument given here.
    pub async fn push(&mut self, op: S::Op) -> Result<()> {
        tracing::debug!("(push) add operation: {:?}", op);
        let new_state = self.state.apply(&op);
        self.engine.push(op).await?;
        self.state = new_state;
        Ok(())
    }

    /// Update the state by importing remote operations from the persistent
    /// storage backend.
    pub async fn sync(&mut self) -> Result<()> {
        self.state = self.engine.sync().await?;
        Ok(())
    }

    /// Returns a `Notify` object which sends a notification each time there are
    /// remote updates available. These updates are not visible immediately (the
    /// current state is not modified), one must call `sync` to import them.
    pub fn notifier(&self) -> std::sync::Weak<Notify> {
        Arc::downgrade(&self.engine.watch.learnt_remote_update)
    }

    /// This function can be called, as an optimization, to make Bayou perform
    /// some *internal* sync work. For instance, this can be called concurrently
    /// with some other I/O work.
    ///
    /// Importantly, *this function makes no observable changes to the state*.
    /// It only performs internal work that can speed up later `sync` calls.
    pub async fn internal_sync_hint(&mut self) {
        let _ = self.engine.sync().await;
    }

    /// Return a weak reference to this Bayou instance.
    pub fn downgrade(&self) -> BayouWeak<S> {
        BayouWeak {
            engine: Arc::downgrade(&self.engine),
            state: self.state.clone(),
        }
    }
}

/// A "weak reference" to an instance of Bayou.
///
/// `Bayou`/`BayouWeak` work similarly to `Arc`/`Weak`.
///
/// This is useful to reference the Bayou in a cache while allowing the
/// corresponding resources to be destroyed if it is not used elsewhere.
pub struct BayouWeak<S: BayouState> {
    engine: Weak<BayouEngine<S>>,
    state: S,
}

impl<S: BayouState> BayouWeak<S> {
    pub fn upgrade(&self) -> Option<Bayou<S>> {
        let engine = self.engine.upgrade()?;
        Some(Bayou {
            engine,
            state: self.state.clone(),
        })
    }
}
