//! SPA format-offer serialization for supported packed raw-video streams.

use crate::{FrameSize, StreamError, StreamErrorKind};
use pipewire::spa;
use std::io::Cursor;

const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
const MAX_WIDTH: u32 = 7680;
const MAX_HEIGHT: u32 = 4320;
const MAX_FPS: u32 = 75;

/// Negotiated raw-video dimensions and the SPA format ID.
///
/// The numeric format ID is preserved verbatim so an application adapter can
/// reconstruct its PipeWire enum without this public type exposing SPA types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NegotiatedRawVideoFormat {
    /// Negotiated frame width in pixels.
    pub width: u32,
    /// Negotiated frame height in pixels.
    pub height: u32,
    /// Raw `spa_video_format` value represented as an unsigned integer.
    pub format_id: u32,
}

/// Parses a serialized SPA POD as a negotiated raw-video format.
///
/// Returns `None` for malformed POD bytes, non-video/non-raw formats, invalid
/// format payloads, or empty dimensions. The returned format ID is not
/// interpreted or normalized.
pub fn parse_raw_video_format(pod_bytes: &[u8]) -> Option<NegotiatedRawVideoFormat> {
    let pod = spa::pod::Pod::from_bytes(pod_bytes)?;
    let (media_type, media_subtype) = spa::param::format_utils::parse_format(pod).ok()?;
    if media_type != spa::param::format::MediaType::Video
        || media_subtype != spa::param::format::MediaSubtype::Raw
    {
        return None;
    }

    let mut format = spa::param::video::VideoInfoRaw::new();
    format.parse(pod).ok()?;
    let size = format.size();
    (size.width > 0 && size.height > 0).then_some(NegotiatedRawVideoFormat {
        width: size.width,
        height: size.height,
        format_id: format.format().as_raw(),
    })
}

/// Serializes a raw-video SPA format offer for the existing Dock capture path.
///
/// The offer preserves the current accepted packed formats (`BGRx`, `BGRA`,
/// `RGBA`, and `RGB`), frame-size range, and maximum frame rate. A missing or
/// out-of-range preferred size falls back to 1920×1080. The returned bytes are
/// an owned serialized SPA POD payload suitable for `Pod::from_bytes`; they do
/// not retain PipeWire resources.
pub fn raw_video_format_offer(preferred_size: Option<FrameSize>) -> Result<Vec<u8>, StreamError> {
    let (preferred_width, preferred_height) = preferred_size
        .filter(|size| {
            (1..=MAX_WIDTH).contains(&size.width()) && (1..=MAX_HEIGHT).contains(&size.height())
        })
        .map(|size| (size.width(), size.height()))
        .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));

    let format = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBA,
            spa::param::video::VideoFormat::RGB,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: preferred_width,
                height: preferred_height
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: MAX_WIDTH,
                height: MAX_HEIGHT
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction {
                num: MAX_FPS,
                denom: 1
            },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: MAX_FPS,
                denom: 1
            }
        ),
    );

    spa::pod::serialize::PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(format),
    )
    .map(|(cursor, _)| cursor.into_inner())
    .map_err(|error| {
        StreamError::new(
            StreamErrorKind::FormatNegotiation,
            format!("could not serialize raw-video SPA format offer: {error:?}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serialize_format(
        media_type: spa::param::format::MediaType,
        media_subtype: spa::param::format::MediaSubtype,
        video_format: spa::param::video::VideoFormat,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let format = spa::pod::object!(
            spa::utils::SpaTypes::ObjectParamFormat,
            spa::param::ParamType::Format,
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaType,
                Id,
                media_type
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaSubtype,
                Id,
                media_subtype
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoFormat,
                Id,
                video_format
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoSize,
                Rectangle,
                spa::utils::Rectangle { width, height }
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoFramerate,
                Fraction,
                spa::utils::Fraction { num: 30, denom: 1 }
            ),
        );
        spa::pod::serialize::PodSerializer::serialize(
            Cursor::new(Vec::new()),
            &spa::pod::Value::Object(format),
        )
        .unwrap()
        .0
        .into_inner()
    }

    #[test]
    fn offer_serializes_as_a_valid_spa_pod() {
        let offer = raw_video_format_offer(None).expect("format offer should serialize");
        assert!(spa::pod::Pod::from_bytes(&offer).is_some());
    }

    #[test]
    fn parser_preserves_raw_video_size_and_format_id() {
        let bytes = serialize_format(
            spa::param::format::MediaType::Video,
            spa::param::format::MediaSubtype::Raw,
            spa::param::video::VideoFormat::BGRA,
            640,
            480,
        );

        let parsed = parse_raw_video_format(&bytes).unwrap();
        assert_eq!(parsed.width, 640);
        assert_eq!(parsed.height, 480);
        assert_eq!(
            parsed.format_id,
            spa::param::video::VideoFormat::BGRA.as_raw()
        );
    }

    #[test]
    fn parser_rejects_malformed_and_non_video_pods() {
        assert!(parse_raw_video_format(&[]).is_none());

        let bytes = serialize_format(
            spa::param::format::MediaType::Audio,
            spa::param::format::MediaSubtype::Raw,
            spa::param::video::VideoFormat::BGRA,
            640,
            480,
        );
        assert!(parse_raw_video_format(&bytes).is_none());
    }

    #[test]
    fn preferred_size_changes_offer_and_out_of_range_size_uses_default() {
        let default_offer = raw_video_format_offer(None).unwrap();
        let preferred_offer = raw_video_format_offer(FrameSize::new(1280, 720)).unwrap();
        let invalid_offer = raw_video_format_offer(FrameSize::new(7681, 720)).unwrap();

        assert_ne!(preferred_offer, default_offer);
        assert_eq!(invalid_offer, default_offer);
    }
}
