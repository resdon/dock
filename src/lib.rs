//! Dock application library.
//!
//! Re-exports all public modules for use by the binary crate.

#![allow(clippy::manual_strip)]
// src/lib.rs

use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::path::Path;

pub mod app;
pub mod cache;
pub mod config;
pub mod data_files;
pub mod desktop_config;
pub mod diagnostics;
pub mod dock_control;
pub mod error;
pub mod errors;
pub mod events;
// FIX (v1.5.5): Frame scheduler enforces 75 FPS animation limit and eliminates
// unnecessary redraws by tracking whether visual content actually changed.
pub mod frame_scheduler;
pub mod geometry;
pub mod graphics;
pub mod gui;
pub mod handlers;
pub mod init;
pub mod interaction;
pub mod launch;
pub mod listeners;
pub mod models;
pub mod pointer;
pub mod recovery;
pub mod registry;
pub mod render;
pub mod resolvers;
pub mod services;
pub mod state;
pub mod types;
pub use data_files::find_dock_data_file;
pub mod widget_config;

pub use geometry::*;

// Re-exports for public crate API backwards-compatibility
pub use graphics::animation::{self as animations, Frame, IconAnimation};
pub use models::{
    AudioAction, AudioDevice, AudioSliderTarget, AudioSnapshot, AudioStream, BadgeUpdate,
    BluetoothAction, BluetoothDevice, BluetoothSnapshot, DockItem, MediaControl, MediaSource,
    MediaWindowLink, ProcessEntry, ProcessSnapshot, ProcessSort, RcloneMount, RcloneSnapshot,
    SystemBarSnapshot, TrayAction, TrayActionKind, TrayIcon, TrayItem, TraySnapshot,
};
pub use registry::SystemRegistry;
pub use resolvers::desktop::{
    clean_exec_field, find_desktop_file_by_exec, find_desktop_file_by_name, get_desktop_actions,
    parse_desktop_actions, DesktopAction,
};
pub use resolvers::icon::{self as icon_utils, extract_icon_name, get_icon_path};
pub use resolvers::steam::resolve_steam_game_details;
pub use state::AppState;
pub use terminal_graphics::load_image_raw_rgba;
pub use types::{
    DockInstance, DockRenderState, InteractionState, MediaWindowState, MenuState, PopupSurface,
    WindowListState,
};

static SVG_FONT_RESOLVER: std::sync::OnceLock<resvg::usvg::FontdbResolver> =
    std::sync::OnceLock::new();

/// Parses SVG data using the shared, lazily loaded system-font database.
///
/// System fonts are loaded only when SVG text requires them and the resolver is
/// reused by later parses. Default SVG image-resource handling is preserved.
pub fn parse_svg(
    data: &[u8],
    options: &resvg::usvg::Options,
) -> Result<resvg::usvg::Tree, resvg::usvg::Error> {
    let font = SVG_FONT_RESOLVER.get_or_init(resvg::usvg::FontdbResolver::system);
    let resolvers = resvg::usvg::Resolvers {
        font,
        ..Default::default()
    };
    resvg::usvg::Tree::from_data(data, options, &resolvers)
}

pub mod terminal_graphics {
    use super::*;
    use std::fs;
    use std::io::Read;

    /// Pre-cache directory for rasterized SVG icons.
    /// SVGs are rasterized once to PNG and cached here, avoiding per-frame CPU rasterization.
    const SVG_CACHE_DIR: &str = ".icon_cache";
    const MAX_SVG_DATA_SIZE: u64 = 16 * 1024 * 1024;

    fn svg_cache_path(svg_path: &Path, target_size: u32) -> Option<String> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        svg_path.hash(&mut hasher);
        target_size.hash(&mut hasher);

        let cache_key = format!("{:x}", hasher.finish());
        let cache_dir = dirs::cache_dir()?.join("dock").join(SVG_CACHE_DIR);
        fs::create_dir_all(&cache_dir).ok()?;
        Some(
            cache_dir
                .join(format!("{}_{}.png", cache_key, target_size))
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub fn load_image_raw_rgba(path: &Path, target_size: u32) -> Option<(u32, u32, Vec<u8>)> {
        load_image_raw_rgba_with_cache(path, target_size, true)
    }

    fn load_image_raw_rgba_with_cache(
        path: &Path,
        target_size: u32,
        use_svg_cache: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let extension = path.extension().and_then(|s| s.to_str())?.to_lowercase();

        if extension == "svg" || extension == "svgz" {
            // Try to load pre-cached PNG first
            if use_svg_cache {
                if let Some(cache_path) = svg_cache_path(path, target_size) {
                    if let Ok(img) = image::open(&cache_path) {
                        let rgba = img.to_rgba8();
                        return Some((rgba.width(), rgba.height(), rgba.into_raw()));
                    }
                }
            }

            let svg_data = if extension == "svgz" {
                let decoder = flate2::read::GzDecoder::new(fs::File::open(path).ok()?);
                let mut svg_data = Vec::new();
                decoder
                    .take(MAX_SVG_DATA_SIZE + 1)
                    .read_to_end(&mut svg_data)
                    .ok()?;
                if svg_data.len() as u64 > MAX_SVG_DATA_SIZE {
                    return None;
                }
                svg_data
            } else {
                fs::read(path).ok()?
            };

            let tree = crate::parse_svg(&svg_data, &resvg::usvg::Options::default()).ok()?;
            let mut pixmap = resvg::tiny_skia::Pixmap::new(target_size, target_size)?;

            let transform = resvg::tiny_skia::Transform::from_scale(
                target_size as f32 / tree.size().width(),
                target_size as f32 / tree.size().height(),
            );
            resvg::render(&tree, transform, &mut pixmap.as_mut());

            // Cache the rasterized SVG as PNG for future loads
            if use_svg_cache {
                if let Some(cache_path) = svg_cache_path(path, target_size) {
                    let img: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
                        image::ImageBuffer::from_raw(
                            target_size,
                            target_size,
                            pixmap.data().to_vec(),
                        )?;
                    let _ = img.save(&cache_path);
                }
            }

            Some((target_size, target_size, pixmap.data().to_vec()))
        } else {
            let img = image::open(path).ok()?;
            let scaled = img.resize_exact(
                target_size,
                target_size,
                image::imageops::FilterType::Lanczos3,
            );
            let rgba = scaled.to_rgba8();
            Some((rgba.width(), rgba.height(), rgba.into_raw()))
        }
    }

    pub fn generate_terminal_image_string(app_id: &str, target_size: u32) -> String {
        let icon_path = match get_icon_path(app_id) {
            Some(path) => path,
            None => return "📁 [No Icon Found]".to_string(),
        };

        if let Some((w, h, raw_bytes)) = load_image_raw_rgba(&icon_path, target_size) {
            let b64_data = STANDARD.encode(&raw_bytes);
            format!("\x1b_Ga=T,f=32,s={},v={};{}\x1b\\", w, h, b64_data)
        } else {
            "📁 [Rasterize Error]".to_string()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn temp_svgz_path() -> std::path::PathBuf {
            std::env::temp_dir().join(format!(
                "dock-svgz-icon-test-{}-{}.svgz",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        }

        #[test]
        fn compressed_svg_icons_are_rasterized() {
            let path = temp_svgz_path();
            let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
            let file = fs::File::create(&path).unwrap();
            let mut encoder = GzEncoder::new(file, Compression::default());
            encoder.write_all(svg).unwrap();
            encoder.finish().unwrap();

            let result = load_image_raw_rgba_with_cache(&path, 48, false);
            let _ = fs::remove_file(&path);

            let (width, height, rgba) = result.expect("SVGZ icon should be decoded");
            assert_eq!((width, height), (48, 48));
            assert_eq!(rgba.len(), 48 * 48 * 4);
            assert!(rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] > 200 && pixel[3] > 0));
        }

        #[test]
        fn malformed_svgz_icons_are_rejected() {
            let path = temp_svgz_path();
            fs::write(&path, b"not a gzip stream").unwrap();

            let result = load_image_raw_rgba_with_cache(&path, 48, false);
            let _ = fs::remove_file(&path);

            assert!(result.is_none());
        }

        #[test]
        fn svg_text_is_rasterized_with_the_shared_system_font_resolver() {
            let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="32"><text x="1" y="25" font-family="DejaVu Sans" font-size="24">Dock Ω</text></svg>"#;
            let tree = crate::parse_svg(svg.as_bytes(), &resvg::usvg::Options::default())
                .expect("SVG text should parse with system fonts");
            let mut pixmap = resvg::tiny_skia::Pixmap::new(96, 32).unwrap();

            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pixmap.as_mut(),
            );

            assert!(pixmap
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0));
        }
    }
}
