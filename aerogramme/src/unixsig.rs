use std::sync::Arc;

#[cfg(feature = "backtrace")]
use tokio::runtime::Handle;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
#[cfg(feature = "backtrace")]
use tokio::time::{timeout, Duration};

pub fn warm_shutdown() -> (watch::Receiver<bool>, Arc<watch::Sender<bool>>) {
    let (send_cancel, watch_cancel) = watch::channel(false);
    let send_cancel = Arc::new(send_cancel);
    let send_cancel_2 = send_cancel.clone();
    tokio::spawn(async move {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install CTRL+C signal handler");
        tracing::info!("Received CTRL+C, shutting down.");
        send_cancel.send(true).unwrap();
    });
    (watch_cancel, send_cancel_2)
}

pub(crate) async fn backtrace_manager(mut must_exit: watch::Receiver<bool>) {
    let mut sigusr1 = match signal(SignalKind::user_defined1()) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("SIGUSR1 not supported. {}", e);
            return;
        }
    };

    loop {
        let maybe_sig = tokio::select! {
            sigres = sigusr1.recv() => sigres,
            _ = must_exit.changed() => {
                tracing::info!("Quitting backtrace loop");
                return;
            },
        };

        if maybe_sig.is_none() {
            tracing::warn!("Failed to instantiate SIGUSR1 signal handler");
            return;
        }

        tracing::info!("Received SIGUSR1, dumping a backtrace.");

        #[cfg(feature = "backtrace")]
        {
            let handle = Handle::current();
            if let Ok(dump) = timeout(Duration::from_secs(2), handle.dump()).await {
                for (i, task) in dump.tasks().iter().enumerate() {
                    let trace = task.trace();
                    println!("TASK {i}:");
                    println!("{trace}\n");
                }
            }
        }

        #[cfg(not(feature = "backtrace"))]
        {
            tracing::warn!(
                "Task backtrace dump is not enabled or not supported on this architecture."
            );
        }
    }
}
