//! Bundled font support for popup text.

use std::path::PathBuf;
use std::sync::OnceLock;

const POPUP_FONT_FAMILY: &str = "Final Draft";
const POPUP_FONT_FILE: &str = "Final Draft.otf";
static POPUP_FONT_DATA: OnceLock<Option<Vec<u8>>> = OnceLock::new();

fn popup_font_data() -> Option<&'static [u8]> {
    POPUP_FONT_DATA
        .get_or_init(|| {
            let project_asset = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("assets/fonts")
                .join(POPUP_FONT_FILE);
            std::fs::read(project_asset)
                .or_else(|_| {
                    std::fs::read(PathBuf::from("/usr/share/dock/fonts").join(POPUP_FONT_FILE))
                })
                .ok()
        })
        .as_deref()
}

pub(super) fn register(renderer: &mut wgpu_api::Renderer) -> Option<&'static str> {
    renderer.register_font_data(POPUP_FONT_FAMILY, popup_font_data()?);
    Some(POPUP_FONT_FAMILY)
}

pub(super) fn text_command(
    position: wgpu_api::Point,
    content: String,
    font_size: f32,
    color: wgpu_api::Color,
    align: f32,
    font_family: Option<&str>,
) -> wgpu_api::DrawCommand {
    match font_family {
        Some(font_family) => wgpu_api::DrawCommand::TextWithFont {
            position,
            content,
            font_size,
            color,
            align,
            font_family: font_family.to_owned(),
        },
        None => wgpu_api::DrawCommand::Text {
            position,
            content,
            font_size,
            color,
            align,
        },
    }
}

pub(super) fn text_command_with_max_width(
    position: wgpu_api::Point,
    content: String,
    font_size: f32,
    color: wgpu_api::Color,
    align: f32,
    font_family: Option<&str>,
    max_width: f32,
) -> wgpu_api::DrawCommand {
    wgpu_api::DrawCommand::TextWithMaxWidth {
        position,
        content,
        font_size,
        color,
        align,
        font_family: font_family.map(str::to_owned),
        max_width,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_text_uses_final_draft_when_registered() {
        let command = text_command(
            wgpu_api::Point::new(0.0, 0.0),
            "Window title".to_owned(),
            12.0,
            wgpu_api::Color::WHITE,
            0.0,
            Some(POPUP_FONT_FAMILY),
        );

        assert!(matches!(
            command,
            wgpu_api::DrawCommand::TextWithFont { font_family, .. }
                if font_family == POPUP_FONT_FAMILY
        ));
    }

    #[test]
    fn bundled_final_draft_font_is_available() {
        let font_data = popup_font_data().expect("bundled Final Draft font should be available");

        assert!(font_data.starts_with(b"OTTO") || font_data.starts_with(b"\0\x01\0\0"));
        assert_eq!(POPUP_FONT_FAMILY, "Final Draft");
    }

    #[test]
    fn popup_text_falls_back_when_font_is_unavailable() {
        let command = text_command(
            wgpu_api::Point::new(0.0, 0.0),
            "Window title".to_owned(),
            12.0,
            wgpu_api::Color::WHITE,
            0.0,
            None,
        );

        assert!(matches!(command, wgpu_api::DrawCommand::Text { .. }));
    }

    #[test]
    fn bounded_popup_text_preserves_its_wrap_width() {
        let command = text_command_with_max_width(
            wgpu_api::Point::new(4.0, 12.0),
            "A window title".to_owned(),
            10.0,
            wgpu_api::Color::WHITE,
            0.0,
            Some(POPUP_FONT_FAMILY),
            120.0,
        );

        assert!(matches!(
            command,
            wgpu_api::DrawCommand::TextWithMaxWidth {
                max_width: 120.0,
                font_family: Some(font_family),
                ..
            } if font_family == POPUP_FONT_FAMILY
        ));
    }
}
