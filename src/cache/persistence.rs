//! Persistent storage for Dock configuration and versioned application pins.

use launch_core::{PinDocument, PIN_SCHEMA_VERSION};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

fn get_config_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".config").join("dock")
}

fn get_config_path() -> PathBuf {
    get_config_dir().join("pins.json")
}

/// Load the versioned pin document from `~/.config/dock/pins.json`.
///
/// Legacy string arrays are migrated in place when possible. A failed migration
/// write does not hide the successfully decoded legacy pins from this run.
pub fn load_pin_document() -> PinDocument {
    let path = get_config_path();
    match load_pin_document_from(&path) {
        Ok(document) => document,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Failed to load pin document");
            PinDocument::default()
        }
    }
}

/// Load pins as legacy app IDs for existing rendering and interaction code.
pub fn load_pinned_apps() -> Vec<String> {
    load_pin_document().app_id_projection()
}

fn load_pin_document_from(path: &Path) -> io::Result<PinDocument> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(PinDocument::default()),
        Err(error) => return Err(error),
    };
    let value: serde_json::Value = serde_json::from_str(&data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

    if value.is_array() {
        let legacy: Vec<String> = serde_json::from_value(value)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let document = PinDocument::from_legacy_app_ids(&legacy);
        if let Err(error) = save_pin_document_to(path, &document) {
            tracing::warn!(path = %path.display(), %error, "Could not persist migrated pins");
        }
        return Ok(document);
    }

    let document: PinDocument = serde_json::from_value(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if document.schema_version != PIN_SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported pins schema version {}",
                document.schema_version
            ),
        ));
    }
    Ok(document)
}

/// Save an ordered versioned pin document to `~/.config/dock/pins.json`.
pub fn save_pin_document(document: &PinDocument) -> io::Result<()> {
    save_pin_document_to(&get_config_path(), document)
}

fn save_pin_document_to(path: &Path, document: &PinDocument) -> io::Result<()> {
    if document.schema_version != PIN_SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "cannot save pins schema version {}",
                document.schema_version
            ),
        ));
    }
    if document
        .pins
        .iter()
        .filter_map(|pin| pin.targets.linux.as_ref())
        .any(|target| target.validate().is_err())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pin document contains an invalid Linux target",
        ));
    }
    let mut pin_ids = HashSet::new();
    if document
        .pins
        .iter()
        .any(|pin| pin.id.0.trim().is_empty() || !pin_ids.insert(pin.id.clone()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pin document contains an empty or duplicate stable pin ID",
        ));
    }

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let data = serde_json::to_vec(document)?;
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary_path = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let mut temporary = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary_path)?;
    let write_result = (|| {
        temporary.write_all(&data)?;
        temporary.sync_all()?;
        drop(temporary);
        fs::rename(&temporary_path, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    write_result
}

/// Save the UI-facing app-ID order while retaining records for unchanged pins.
///
/// Creates the config directory if necessary and atomically replaces the file.
pub fn save_pinned_apps(pinned: &[String]) -> io::Result<()> {
    let path = get_config_path();
    let mut document = load_pin_document_from(&path)?;
    document.reconcile_app_id_projection(pinned);
    save_pin_document_to(&path, &document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "dock-persistence-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn load_pinned_apps_returns_empty_when_missing() {
        let directory = TestDirectory::new();
        assert!(load_pin_document_from(&directory.0.join("pins.json"))
            .unwrap()
            .pins
            .is_empty());
    }

    #[test]
    fn legacy_array_migrates_in_order_with_stable_pin_ids() {
        let directory = TestDirectory::new();
        let path = directory.0.join("pins.json");
        let legacy = vec!["firefox.desktop", "missing-app", "firefox.desktop"];
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        let migrated = load_pin_document_from(&path).unwrap();

        assert_eq!(migrated.app_id_projection(), legacy);
        assert_ne!(migrated.pins[0].id, migrated.pins[2].id);
        let written: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(written["schema_version"], PIN_SCHEMA_VERSION);
        assert_eq!(written["pins"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn versioned_document_round_trips_targets_hints_and_overrides() {
        let directory = TestDirectory::new();
        let path = directory.0.join("pins.json");
        let mut document = PinDocument::from_legacy_app_ids(&["example.desktop".to_owned()]);
        document.pins[0].display_name = Some("Example".to_owned());
        document.pins[0]
            .match_hints
            .linux
            .app_ids
            .push("example-app".to_owned());
        document.pins[0].targets.other_platforms.insert(
            "windows".to_owned(),
            serde_json::json!({"aumid": "Example.App"}),
        );
        document.pins[0].match_hints.other_platforms.insert(
            "macos".to_owned(),
            serde_json::json!({"bundle_ids": ["org.example.App"]}),
        );
        document.pins[0].overrides.cwd = Some("/tmp/example".to_owned());
        document.pins[0]
            .overrides
            .env_set
            .insert("EXAMPLE".to_owned(), "1".to_owned());
        save_pin_document_to(&path, &document).unwrap();

        assert_eq!(load_pin_document_from(&path).unwrap(), document);
    }

    #[test]
    fn projection_save_keeps_existing_record_metadata_and_order() {
        let directory = TestDirectory::new();
        let path = directory.0.join("pins.json");
        let mut document =
            PinDocument::from_legacy_app_ids(&["one.desktop".to_owned(), "two.desktop".to_owned()]);
        document.pins[0].display_name = Some("One".to_owned());
        document.pins[0]
            .overrides
            .env_remove
            .push("REMOVE_ME".to_owned());
        save_pin_document_to(&path, &document).unwrap();

        let mut document = load_pin_document_from(&path).unwrap();
        document.reconcile_app_id_projection(&["two.desktop".to_owned(), "one.desktop".to_owned()]);
        save_pin_document_to(&path, &document).unwrap();
        let reloaded = load_pin_document_from(&path).unwrap();

        assert_eq!(reloaded.app_id_projection(), ["two.desktop", "one.desktop"]);
        assert_eq!(reloaded.pins[1].display_name.as_deref(), Some("One"));
        assert_eq!(reloaded.pins[1].overrides.env_remove, ["REMOVE_ME"]);
    }

    #[test]
    fn unknown_schema_is_not_downgraded_or_overwritten() {
        let directory = TestDirectory::new();
        let path = directory.0.join("pins.json");
        let original = br#"{"schema_version":99,"pins":[]}"#;
        fs::write(&path, original).unwrap();

        assert!(load_pin_document_from(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }
}
