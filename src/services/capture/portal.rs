//! ScreenCast D-Bus operations and validated portal metadata helpers.

use futures_util::StreamExt;
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use zbus::zvariant::{OwnedVariant, Variant};
use zbus::{Fd, OwnedObjectPath, Proxy};

/// Parse a positive portal stream size from its `(width, height)` structure.
pub(crate) fn parse_stream_size(value: &Variant<'_>) -> Option<(u32, u32)> {
    let Variant::Structure(size) = value else {
        return None;
    };
    let fields = size.fields();
    let width = match fields.first()? {
        Variant::I32(value) => u32::try_from(*value).ok()?,
        Variant::U32(value) => *value,
        _ => return None,
    };
    let height = match fields.get(1)? {
        Variant::I32(value) => u32::try_from(*value).ok()?,
        Variant::U32(value) => *value,
        _ => return None,
    };
    (width > 0 && height > 0).then_some((width, height))
}

/// Clamp unusable portal dimensions to the existing 1920×1080 fallback.
pub(crate) fn preferred_capture_size(size: Option<(u32, u32)>) -> (u32, u32) {
    size.filter(|(width, height)| (1..=7680).contains(width) && (1..=4320).contains(height))
        .unwrap_or((1920, 1080))
}

fn next_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("dock_{}", n)
}

fn request_object_path(unique_name: Option<&str>, handle_token: &str) -> Option<String> {
    let unique = unique_name?.trim_start_matches(':');
    if unique.is_empty() {
        return None;
    }
    let bus_name = unique.replace('.', "_");
    Some(format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    ))
}

/// Create a ScreenCast session and return the portal-owned session path.
pub(crate) async fn create_session(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
) -> Result<OwnedObjectPath, Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();
    let session_handle_token = next_token();

    let request_path = request_object_path(
        connection.unique_name().map(|name| name.as_str()),
        &handle_token,
    )
    .ok_or_else(|| std::io::Error::other("D-Bus connection has no unique name"))?;

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;

    let mut signal = request.receive_signal("Response").await?;

    let options: HashMap<String, Variant<'_>> = HashMap::from([
        (
            "handle_token".to_string(),
            Variant::Str(handle_token.as_str().into()),
        ),
        (
            "session_handle_token".to_string(),
            Variant::Str(session_handle_token.as_str().into()),
        ),
        (
            "desktop_file".to_string(),
            Variant::Str("list-widget.desktop".into()),
        ),
    ]);

    desktop.call_method("CreateSession", &(options,)).await?;

    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "CreateSession timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("Signal stream ended")?;

    let (response, session_path): (u32, OwnedObjectPath) = match sig.body().deserialize() {
        Ok(result) => result,
        Err(_) => {
            let (resp, props) = match sig
                .body()
                .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
            {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!("Failed to deserialize portal response: {}", error);
                    return Err("Failed to parse portal CreateSession response".into());
                }
            };
            if let Some(value) = props.get("session_handle") {
                if let Variant::Str(path_text) = &**value {
                    if let Ok(path) = OwnedObjectPath::try_from(path_text.as_str()) {
                        if resp != 0 {
                            return Err(format!("Session creation failed: {}", resp).into());
                        }
                        return Ok(path);
                    } else {
                        tracing::warn!("Invalid session path in portal response");
                    }
                }
            }
            if let Some(value) = props.get("session") {
                if let Variant::ObjectPath(path) = &**value {
                    if resp != 0 {
                        return Err(format!("Session creation failed: {}", resp).into());
                    }
                    return Ok(OwnedObjectPath::from(path.clone()));
                }
            }
            return Err("No session path in portal response dict".into());
        }
    };
    if response != 0 {
        return Err(format!("Session creation failed: {}", response).into());
    }
    Ok(session_path)
}

/// Select screen/window sources in a previously created ScreenCast session.
pub(crate) async fn select_sources(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
    restore_token: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();

    let unique = connection
        .unique_name()
        .ok_or("No unique D-Bus name")?
        .as_str()
        .trim_start_matches(':');
    let bus_name = unique.replace('.', "_");
    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    );

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;

    let mut signal = request.receive_signal("Response").await?;

    let mut options: HashMap<String, Variant<'_>> = HashMap::from([
        (
            "handle_token".to_string(),
            Variant::Str(handle_token.as_str().into()),
        ),
        ("types".to_string(), Variant::U32(3)),
        ("multiple".to_string(), Variant::Bool(true)),
        ("cursor_mode".to_string(), Variant::U32(1)),
        ("persist_mode".to_string(), Variant::U32(2)),
    ]);
    if let Some(token) = restore_token {
        options.insert("restore_token".to_string(), Variant::Str(token.into()));
    }

    desktop
        .call_method("SelectSources", &(session, options))
        .await?;

    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "SelectSources timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("SelectSources signal stream ended")?;
    let response: u32 = if let Ok((response,)) = sig.body().deserialize::<(u32,)>() {
        response
    } else if let Ok((response, _props)) = sig
        .body()
        .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
    {
        response
    } else {
        tracing::warn!("Failed to deserialize SelectSources response");
        return Err("Failed to parse SelectSources response".into());
    };
    if response != 0 {
        return Err(format!("SelectSources canceled (response={})", response).into());
    }
    Ok(())
}

/// Start capture and decode stream identifiers, properties, and restore token.
pub(crate) async fn start_capture(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
) -> Result<
    (
        Vec<(u32, HashMap<String, String>, Option<(u32, u32)>)>,
        Option<String>,
    ),
    Box<dyn std::error::Error + Send + Sync>,
> {
    let handle_token = next_token();

    let unique = connection
        .unique_name()
        .ok_or("No unique D-Bus name")?
        .as_str()
        .trim_start_matches(':');
    let bus_name = unique.replace('.', "_");
    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    );

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;
    let mut signal = request.receive_signal("Response").await?;

    let options: HashMap<String, Variant<'_>> = HashMap::from([(
        "handle_token".to_string(),
        Variant::Str(handle_token.as_str().into()),
    )]);

    desktop
        .call_method("Start", &(session, handle_token.as_str(), options))
        .await?;

    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "Start timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("Start signal stream ended")?;
    let (response, props): (u32, HashMap<String, OwnedVariant>) = sig.body().deserialize()?;
    if response != 0 {
        return Err(format!("Start failed: {}", response).into());
    }

    let mut streams = Vec::new();
    let mut restore_token = None;
    for (key, value) in &props {
        if key == "streams" {
            if let Variant::Array(array) = &**value {
                for item in array.inner() {
                    if let Variant::Structure(tuple) = item {
                        let mut node_id = 0u32;
                        let mut stream_props = HashMap::new();
                        let mut stream_size = None;
                        for (index, field) in tuple.fields().iter().enumerate() {
                            match field {
                                Variant::U32(id) if index == 0 => node_id = *id,
                                Variant::Dict(dict) if index == 1 => {
                                    for (key, value) in dict.iter() {
                                        if let Variant::Str(key_str) = key {
                                            if key_str == "size" {
                                                stream_size = parse_stream_size(value);
                                            }
                                            stream_props
                                                .insert(key_str.to_string(), format!("{}", value));
                                        }
                                    }
                                }
                                Variant::Array(dict_array) if index == 1 => {
                                    for entry in dict_array.inner() {
                                        if let Variant::Structure(entry_tuple) = entry {
                                            let mut entry_key = String::new();
                                            let mut entry_value = String::new();
                                            for (field_index, entry_field) in
                                                entry_tuple.fields().iter().enumerate()
                                            {
                                                match entry_field {
                                                    Variant::Str(key) if field_index == 0 => {
                                                        entry_key = key.to_string();
                                                    }
                                                    _ if field_index == 1 => {
                                                        if entry_key == "size" {
                                                            stream_size =
                                                                parse_stream_size(entry_field);
                                                        }
                                                        entry_value = format!("{}", entry_field);
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            if !entry_key.is_empty() {
                                                stream_props.insert(entry_key, entry_value);
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        streams.push((node_id, stream_props, stream_size));
                    }
                }
            }
        } else if key == "restore_token" {
            if let Variant::Str(token) = &**value {
                restore_token = Some(token.to_string());
            }
        }
    }

    Ok((streams, restore_token))
}

/// Open the portal's PipeWire remote and return an owned descriptor.
pub(crate) async fn open_pipewire_remote(
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
) -> Result<OwnedFd, Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();
    let options: HashMap<String, Variant<'_>> = HashMap::from([(
        "handle_token".to_string(),
        Variant::Str(handle_token.as_str().into()),
    )]);

    let message = desktop
        .call_method("OpenPipeWireRemote", &(session, options))
        .await?;
    let body = message.body();
    let fd: Fd<'_> = body
        .deserialize()
        .map_err(|_| "Failed to deserialize PipeWire FD")?;

    match fd {
        Fd::Borrowed(borrowed) => borrowed
            .try_clone_to_owned()
            .map_err(|_| "Failed to clone file descriptor".into()),
        Fd::Owned(owned) => Ok(owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_path_uses_a_sanitized_unique_name() {
        assert_eq!(
            request_object_path(Some(":1.42"), "dock_7"),
            Some("/org/freedesktop/portal/desktop/request/1_42/dock_7".to_string())
        );
    }

    #[test]
    fn request_path_rejects_a_missing_or_empty_unique_name() {
        assert_eq!(request_object_path(None, "dock_7"), None);
        assert_eq!(request_object_path(Some(":"), "dock_7"), None);
    }

    #[test]
    fn preferred_capture_size_uses_valid_dimensions_and_bounds_extremes() {
        assert_eq!(preferred_capture_size(Some((1280, 720))), (1280, 720));
        assert_eq!(preferred_capture_size(None), (1920, 1080));
        assert_eq!(preferred_capture_size(Some((0, 720))), (1920, 1080));
        assert_eq!(preferred_capture_size(Some((7681, 720))), (1920, 1080));
        assert_eq!(preferred_capture_size(Some((1920, 4321))), (1920, 1080));
    }
}
