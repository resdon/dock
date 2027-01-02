//! Shared lifecycle state for long-running background services.

use parking_lot::Mutex;
use std::sync::Arc;

/// Observable lifecycle state for a service or worker group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceState {
    /// The service has not started, or has completed shutdown.
    #[default]
    Stopped,
    /// The service is active and able to perform work.
    Running,
    /// The service encountered a terminal failure.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    state: ServiceState,
    error: Option<String>,
}

/// Thread-safe status shared by a service owner and its background workers.
#[derive(Clone)]
pub struct ServiceHealth {
    name: &'static str,
    snapshot: Arc<Mutex<Snapshot>>,
}

impl ServiceHealth {
    /// Create a stopped service status with a stable diagnostic name.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
        }
    }

    /// Mark the service as running and clear any previous failure.
    pub fn mark_running(&self) {
        self.transition(ServiceState::Running, None);
    }

    /// Record a terminal service failure and its diagnostic message.
    pub fn mark_failed(&self, error: impl Into<String>) {
        self.transition(ServiceState::Failed, Some(error.into()));
    }

    /// Mark the service stopped and clear its previous failure.
    pub fn mark_stopped(&self) {
        self.transition(ServiceState::Stopped, None);
    }

    /// Read the current lifecycle state and most recent failure, if any.
    pub fn snapshot(&self) -> (ServiceState, Option<String>) {
        let snapshot = self.snapshot.lock();
        (snapshot.state, snapshot.error.clone())
    }

    fn transition(&self, state: ServiceState, error: Option<String>) {
        let mut snapshot = self.snapshot.lock();
        if snapshot.state == state && snapshot.error == error {
            return;
        }

        match (&state, &error) {
            (ServiceState::Failed, Some(error)) => {
                tracing::error!(service = self.name, %error, "Background service failed");
            }
            (ServiceState::Running, _) => {
                tracing::info!(service = self.name, "Background service running");
            }
            (ServiceState::Stopped, _) => {
                tracing::debug!(service = self.name, "Background service stopped");
            }
            _ => {}
        }

        snapshot.state = state;
        snapshot.error = error;
    }
}

#[cfg(test)]
mod tests {
    use super::{ServiceHealth, ServiceState};

    #[test]
    fn service_can_fail_restart_and_stop() {
        let health = ServiceHealth::new("test-service");
        assert_eq!(health.snapshot(), (ServiceState::Stopped, None));

        health.mark_running();
        assert_eq!(health.snapshot(), (ServiceState::Running, None));

        health.mark_failed("connection lost");
        assert_eq!(
            health.snapshot(),
            (ServiceState::Failed, Some("connection lost".to_owned()))
        );

        health.mark_running();
        assert_eq!(health.snapshot(), (ServiceState::Running, None));

        health.mark_stopped();
        assert_eq!(health.snapshot(), (ServiceState::Stopped, None));
    }
}
