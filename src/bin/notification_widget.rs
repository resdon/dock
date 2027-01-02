#[path = "shared/status_widget.rs"]
mod status_widget;

use std::process::{Command, Stdio};

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--daemon") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime
            .block_on(library::services::notifications::run_daemon())
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        return Ok(());
    }

    ensure_notification_daemon();
    status_widget::run(status_widget::StatusWidgetKind::Notifications)
}

fn ensure_notification_daemon() {
    let daemon_running = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|runtime| {
            runtime
                .block_on(async {
                    let connection = zbus::Connection::session().await.ok()?;
                    let proxy = zbus::Proxy::new(
                        &connection,
                        "org.resdon.Dock.NotificationCenter",
                        "/org/resdon/Dock/NotificationCenter",
                        "org.resdon.Dock.NotificationCenter",
                    )
                    .await
                    .ok()?;
                    proxy.call::<_, _, String>("GetSnapshot", &()).await.ok()
                })
                .map(|_| ())
        })
        .is_some();
    if daemon_running {
        return;
    }

    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    if let Err(error) = Command::new(executable)
        .arg("--daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        tracing::warn!(%error, "Could not start notification service");
    }
}
