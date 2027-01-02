//! Portal session closure and de-duplication helpers for Dock capture.

use std::collections::HashSet;
use zbus::{OwnedObjectPath, Proxy};

const RESTORE_TOKEN_PATH: &str = ".config/dock/pipewire_restore_token";

/// Load the saved portal restore token from the user's Dock configuration.
pub(crate) fn load_restore_token() -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let path = format!("{}/{}", home, RESTORE_TOKEN_PATH);
    std::fs::read_to_string(path).ok()
}

/// Save the portal restore token under the user's Dock configuration.
pub(crate) fn save_restore_token(token: &str) {
    let home = match std::env::var("HOME") {
        Ok(home) => home,
        Err(_) => return,
    };
    let dir = format!("{}/.config/dock", home);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(format!("{}/pipewire_restore_token", dir), token);
}

/// Close a ScreenCast session with a bounded wait, logging but not propagating
/// errors because cleanup can run after a portal or stream has already failed.
pub(crate) async fn close_portal_session(connection: &zbus::Connection, session: &OwnedObjectPath) {
    let proxy = match Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        session.as_str(),
        "org.freedesktop.portal.Session",
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(error) => {
            tracing::debug!(session = %session, %error, "Failed to create portal session close proxy");
            return;
        }
    };

    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        proxy.call_method("Close", &()),
    )
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::debug!(session = %session, %error, "Failed to close portal session");
        }
        Err(_) => {
            tracing::warn!(session = %session, "Timed out closing portal session");
        }
    }
}

/// Return each removed portal session once, unless an active stream still uses it.
pub(crate) fn portal_sessions_to_close(
    removed_sessions: impl IntoIterator<Item = OwnedObjectPath>,
    active_sessions: impl IntoIterator<Item = OwnedObjectPath>,
) -> Vec<OwnedObjectPath> {
    let active_sessions: HashSet<_> = active_sessions.into_iter().collect();
    let mut seen = HashSet::new();
    removed_sessions
        .into_iter()
        .filter(|session| !active_sessions.contains(session) && seen.insert(session.clone()))
        .collect()
}
