use std::net::SocketAddr;

use anyhow::Result;
use futures::FutureExt;
use prometheus_hyper::Server as PrometheusServer;
use tokio::sync::watch;

use aero_user::config::*;

pub struct MetricServer {
    bind_addr: SocketAddr,
}

/// We expose the default registry
impl MetricServer {
    pub fn new(config: PrometheusEndpointConfig) -> Result<Self> {
        Ok(Self {
            bind_addr: config.bind_addr,
        })
    }

    pub async fn run(self, mut must_exit: watch::Receiver<bool>) -> Result<()> {
        tracing::info!("Metric server available at {:#}", self.bind_addr);
        PrometheusServer::run(
            prometheus::default_registry(),
            self.bind_addr,
            must_exit.changed().map(|_| ()),
        )
        .await?;
        Ok(())
    }
}
