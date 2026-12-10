use prometheus::{register_histogram_vec, register_int_counter_vec, HistogramVec, IntCounterVec};

use super::*;

// --- Metrics definition
lazy_static::lazy_static! {
    pub static ref LOGIN_DURATION: HistogramVec = register_histogram_vec!(
        "login_duration_seconds",
        "Login duration",
        &["mode"],
    ).unwrap();

    pub static ref LOGIN_ERROR: IntCounterVec = register_int_counter_vec!(
        "login_errors_total",
        "Login errors",
        &["mode"],
    ).unwrap();
}

// --- Decorator
pub struct CollectLoginMetrics<T>(T);

impl<T> CollectLoginMetrics<T> {
    pub fn new(inner: T) -> Self {
        Self(inner)
    }
}

#[async_trait]
impl<T: LoginProvider + std::marker::Sync> LoginProvider for CollectLoginMetrics<T> {
    async fn login(&self, username: &str, password: &str) -> Result<Credentials> {
        // Timing
        let metric = LOGIN_DURATION.with_label_values(&["private"]);
        let timer = metric.start_timer();
        let res = self.0.login(username, password).await;
        timer.observe_duration();

        // Error
        if res.is_err() {
            LOGIN_ERROR.with_label_values(&["private"]).inc();
        }

        // Forward
        res
    }

    async fn public_login(&self, email: &str) -> Result<PublicCredentials> {
        // Timing
        let metric = LOGIN_DURATION.with_label_values(&["public"]);
        let timer = metric.start_timer();
        let res = self.0.public_login(email).await;
        timer.observe_duration();

        // Error
        if res.is_err() {
            LOGIN_ERROR.with_label_values(&["public"]).inc();
        }

        // Forward
        res
    }
}
