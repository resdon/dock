//! Low-frequency snapshots of connected USB devices from Linux sysfs.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Broad USB device class used to choose an appropriate bundled Papirus icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectedDeviceKind {
    /// USB video-class camera.
    Camera,
    /// USB HID keyboard.
    Keyboard,
    /// USB HID mouse or pointing device.
    Mouse,
    /// Other USB HID input device, commonly a game controller.
    Gamepad,
    /// USB printer-class device.
    Printer,
    /// USB mass-storage device.
    Storage,
    /// USB device without a more specific recognized class.
    Other,
}

impl ConnectedDeviceKind {
    /// Human-readable device category shown in the widget.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Keyboard => "Keyboard",
            Self::Mouse => "Mouse",
            Self::Gamepad => "Input device",
            Self::Printer => "Printer",
            Self::Storage => "Storage",
            Self::Other => "USB device",
        }
    }

    /// Bundled icon filename under `assets/svg/devices/`.
    pub fn icon_filename(self) -> &'static str {
        match self {
            Self::Camera => "camera-web.svg",
            Self::Keyboard => "input-keyboard.svg",
            Self::Mouse => "input-mouse.svg",
            Self::Gamepad => "input-gaming.svg",
            Self::Printer => "printer.svg",
            Self::Storage => "media-flash-memory-stick.svg",
            Self::Other => "drive-multidisk.svg",
        }
    }
}

/// A connected USB device and the broad class used to render its icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectedDevice {
    /// Stable sysfs USB device directory name for this connection.
    pub id: String,
    /// Manufacturer and product name, or a vendor/product identifier fallback.
    pub name: String,
    /// Best-effort class based on the USB device and interface descriptors.
    pub kind: ConnectedDeviceKind,
}

/// Starts a background monitor that sends periodic connected-device snapshots.
///
/// A disconnected receiver ends the worker after its current scan. The bounded
/// channel prevents snapshots from accumulating if the Wayland event loop is busy;
/// the one-second minimum interval avoids frequent sysfs reads while the panel is open.
pub fn spawn_connected_device_monitor(
    sender: SyncSender<Result<Vec<ConnectedDevice>, String>>,
    interval: Duration,
) -> io::Result<JoinHandle<()>> {
    let interval = interval.max(Duration::from_secs(1));
    thread::Builder::new()
        .name("connected-device-monitor".to_owned())
        .spawn(move || loop {
            let snapshot = scan_connected_devices().map_err(|error| error.to_string());
            match sender.try_send(snapshot) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => break,
            }
            thread::sleep(interval);
        })
}

/// Scans Linux sysfs for connected USB devices, excluding USB hubs and interfaces.
pub fn scan_connected_devices() -> io::Result<Vec<ConnectedDevice>> {
    scan_connected_devices_at(Path::new("/sys/bus/usb/devices"))
}

fn scan_connected_devices_at(root: &Path) -> io::Result<Vec<ConnectedDevice>> {
    let entries = std::fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    let mut interfaces: HashMap<String, Vec<(u8, u8)>> = HashMap::new();
    for entry in &entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((device, _)) = name.split_once(':') else {
            continue;
        };
        let path = entry.path();
        let class = read_hex_byte(&path.join("bInterfaceClass"));
        let protocol = read_hex_byte(&path.join("bInterfaceProtocol"));
        if let Some(class) = class {
            interfaces
                .entry(device.to_owned())
                .or_default()
                .push((class, protocol.unwrap_or_default()));
        }
    }

    let mut devices = Vec::new();
    for entry in entries {
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.contains(':') || !entry.path().is_dir() {
            continue;
        }
        let path = entry.path();
        let device_class = read_hex_byte(&path.join("bDeviceClass")).unwrap_or_default();
        if device_class == 0x09 {
            continue;
        }
        let product = read_trimmed(&path.join("product"));
        let manufacturer = read_trimmed(&path.join("manufacturer"));
        let vendor_id = read_trimmed(&path.join("idVendor"));
        let product_id = read_trimmed(&path.join("idProduct"));
        let name = device_display_name(
            manufacturer.as_deref(),
            product.as_deref(),
            vendor_id.as_deref(),
            product_id.as_deref(),
        );
        let kind = classify_device(
            device_class,
            interfaces.get(&id).map(Vec::as_slice).unwrap_or_default(),
            &name,
        );
        devices.push(ConnectedDevice { id, name, kind });
    }
    devices.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(devices)
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn read_hex_byte(path: &Path) -> Option<u8> {
    let value = read_trimmed(path)?;
    u8::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

fn device_display_name(
    manufacturer: Option<&str>,
    product: Option<&str>,
    vendor_id: Option<&str>,
    product_id: Option<&str>,
) -> String {
    match (manufacturer, product) {
        (Some(manufacturer), Some(product)) if !product.starts_with(manufacturer) => {
            format!("{manufacturer} {product}")
        }
        (_, Some(product)) => product.to_owned(),
        (Some(manufacturer), None) => manufacturer.to_owned(),
        (None, None) => match (vendor_id, product_id) {
            (Some(vendor), Some(product)) => format!("USB device {vendor}:{product}"),
            _ => "USB device".to_owned(),
        },
    }
}

fn classify_device(device_class: u8, interfaces: &[(u8, u8)], name: &str) -> ConnectedDeviceKind {
    if device_class == 0x0e || interfaces.iter().any(|(class, _)| *class == 0x0e) {
        return ConnectedDeviceKind::Camera;
    }
    if device_class == 0x07 || interfaces.iter().any(|(class, _)| *class == 0x07) {
        return ConnectedDeviceKind::Printer;
    }
    if device_class == 0x08 || interfaces.iter().any(|(class, _)| *class == 0x08) {
        return ConnectedDeviceKind::Storage;
    }
    if interfaces
        .iter()
        .any(|(class, protocol)| *class == 0x03 && *protocol == 0x01)
    {
        return ConnectedDeviceKind::Keyboard;
    }
    if interfaces
        .iter()
        .any(|(class, protocol)| *class == 0x03 && *protocol == 0x02)
    {
        return ConnectedDeviceKind::Mouse;
    }
    if interfaces.iter().any(|(class, _)| *class == 0x03) {
        return ConnectedDeviceKind::Gamepad;
    }

    let name = name.to_ascii_lowercase();
    if name.contains("webcam") || name.contains("camera") {
        ConnectedDeviceKind::Camera
    } else if name.contains("keyboard") {
        ConnectedDeviceKind::Keyboard
    } else if name.contains("mouse") || name.contains("trackball") {
        ConnectedDeviceKind::Mouse
    } else if name.contains("gamepad") || name.contains("controller") {
        ConnectedDeviceKind::Gamepad
    } else if name.contains("printer") {
        ConnectedDeviceKind::Printer
    } else if name.contains("flash") || name.contains("storage") || name.contains("drive") {
        ConnectedDeviceKind::Storage
    } else {
        ConnectedDeviceKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::{scan_connected_devices_at, ConnectedDeviceKind};
    use std::path::Path;

    fn write_file(directory: &Path, name: &str, value: &str) {
        std::fs::write(directory.join(name), value).unwrap();
    }

    #[test]
    fn scans_usb_devices_by_interface_class_and_skips_hubs() {
        let root = std::env::temp_dir().join(format!(
            "dock-connected-devices-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let keyboard = root.join("1-2");
        let keyboard_interface = root.join("1-2:1.0");
        let storage = root.join("1-3");
        let hub = root.join("usb1");
        for directory in [&keyboard, &keyboard_interface, &storage, &hub] {
            std::fs::create_dir_all(directory).unwrap();
        }
        write_file(&keyboard, "bDeviceClass", "00");
        write_file(&keyboard, "manufacturer", "Dock Labs");
        write_file(&keyboard, "product", "Keyboard");
        write_file(&keyboard_interface, "bInterfaceClass", "03");
        write_file(&keyboard_interface, "bInterfaceProtocol", "01");
        write_file(&storage, "bDeviceClass", "08");
        write_file(&storage, "product", "Flash Storage");
        write_file(&hub, "bDeviceClass", "09");

        let devices = scan_connected_devices_at(&root).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Dock Labs Keyboard");
        assert_eq!(devices[0].kind, ConnectedDeviceKind::Keyboard);
        assert_eq!(devices[1].kind, ConnectedDeviceKind::Storage);
        assert_eq!(
            devices[1].kind.icon_filename(),
            "media-flash-memory-stick.svg"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn device_name_uses_vendor_product_ids_when_descriptors_are_missing() {
        let root = std::env::temp_dir().join(format!(
            "dock-connected-device-name-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let device = root.join("1-1");
        std::fs::create_dir_all(&device).unwrap();
        write_file(&device, "bDeviceClass", "00");
        write_file(&device, "idVendor", "1234");
        write_file(&device, "idProduct", "abcd");

        let devices = scan_connected_devices_at(&root).unwrap();
        assert_eq!(devices[0].name, "USB device 1234:abcd");
        assert_eq!(devices[0].kind, ConnectedDeviceKind::Other);

        std::fs::remove_dir_all(root).unwrap();
    }
}
