//! Reusable typography and semantic color template for standalone widgets.

use std::path::PathBuf;

/// Shared typography and semantic color tokens for standalone widgets.
pub(super) const FONT_FAMILY: &str = "Final Draft";
const FONT_FILE: &str = "Final Draft.otf";

/// Loads the bundled widget font, falling back to the installed font directory.
pub(super) fn font_data() -> Option<Vec<u8>> {
    let project_font = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/fonts")
        .join(FONT_FILE);
    std::fs::read(project_font)
        .or_else(|_| std::fs::read(PathBuf::from("/usr/share/dock/fonts").join(FONT_FILE)))
        .ok()
}

/// Registers the shared widget font with the renderer when its asset is available.
pub(super) fn register_font(renderer: &mut wgpu_api::Renderer) -> Option<&'static str> {
    let font_data = font_data()?;
    renderer.register_font_data(FONT_FAMILY, &font_data);
    Some(FONT_FAMILY)
}

pub(super) fn light_blue() -> wgpu_api::Color {
    wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)
}

#[allow(dead_code)]
pub(super) fn green() -> wgpu_api::Color {
    wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)
}

pub(super) fn yellow() -> wgpu_api::Color {
    wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0)
}

pub(super) fn red() -> wgpu_api::Color {
    wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0)
}

/// Applies the shared named font and widget-specific semantic label colors.
pub(super) fn apply_text_style(
    commands: &mut [wgpu_api::DrawCommand],
    font_family: Option<&str>,
    mut color_for: impl FnMut(&str) -> Option<wgpu_api::Color>,
) {
    for command in commands {
        let current = std::mem::replace(command, wgpu_api::DrawCommand::PopClip);
        *command = match current {
            wgpu_api::DrawCommand::Text {
                position,
                content,
                font_size,
                color,
                align,
            } => {
                let color = color_for(&content).unwrap_or(color);
                if let Some(font_family) = font_family {
                    wgpu_api::DrawCommand::TextWithFont {
                        position,
                        content,
                        font_size,
                        color,
                        align,
                        font_family: font_family.to_owned(),
                    }
                } else {
                    wgpu_api::DrawCommand::Text {
                        position,
                        content,
                        font_size,
                        color,
                        align,
                    }
                }
            }
            wgpu_api::DrawCommand::TextWithFont {
                position,
                content,
                font_size,
                color,
                align,
                font_family: existing_font,
            } => wgpu_api::DrawCommand::TextWithFont {
                position,
                color: color_for(&content).unwrap_or(color),
                content,
                font_size,
                align,
                font_family: font_family.map(str::to_owned).unwrap_or(existing_font),
            },
            wgpu_api::DrawCommand::TextWithMaxWidth {
                position,
                content,
                font_size,
                color,
                align,
                font_family: existing_font,
                max_width,
            } => wgpu_api::DrawCommand::TextWithMaxWidth {
                position,
                color: color_for(&content).unwrap_or(color),
                content,
                font_size,
                align,
                font_family: font_family.map(str::to_owned).or(existing_font),
                max_width,
            },
            other => other,
        };
    }
}
