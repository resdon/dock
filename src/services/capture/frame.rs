//! Validated CPU frame packing and border handling for PipeWire capture.

use std::sync::Arc;

use pipewire as pw;
use pipewire_api::{copy_mapped_frame, BufferChunk, FrameCrop, FrameLayout, PackedPixelFormat};

/// Chunk metadata needed to safely copy a borrowed PipeWire buffer.
///
/// `offset` and row positions are interpreted within the mapped sample slice;
/// the copy helper handles a chunk that wraps at the end of that slice.
pub(crate) struct PipewireChunkInfo {
    /// Byte offset of the chunk within the mapped sample slice.
    pub(crate) offset: usize,
    /// Number of valid bytes in the chunk.
    pub(crate) size: usize,
    /// Byte distance between adjacent source rows; zero means tightly packed.
    pub(crate) stride: i32,
}

/// Negotiated video layout and optional crop metadata for one buffer.
pub(crate) struct PipewireVideoInfo {
    /// Negotiated source width in pixels.
    pub(crate) width: u32,
    /// Negotiated source height in pixels.
    pub(crate) height: u32,
    /// Negotiated packed pixel format.
    pub(crate) format: pw::spa::param::video::VideoFormat,
    /// Optional source-pixel crop rectangle `(x, y, width, height)`.
    pub(crate) crop: Option<(i32, i32, u32, u32)>,
}

/// Copies a borrowed PipeWire chunk into tightly packed owned rows.
///
/// The chunk size must cover the negotiated source layout. Padded rows and
/// valid crop metadata are handled before uniformly black border rows and
/// columns are removed; invalid crop metadata is ignored and the full frame is
/// copied. A packed frame without crop metadata keeps the single-copy fast
/// path. The returned bytes do not borrow the PipeWire buffer and remain valid
/// after its callback returns. Invalid dimensions, stride, chunk size, or byte
/// arithmetic return `None`.
pub(crate) fn copy_tightly_packed_frame(
    samples: &[u8],
    chunk: PipewireChunkInfo,
    video: PipewireVideoInfo,
) -> Option<(u32, u32, Arc<[u8]>)> {
    let _cpu_scope = crate::services::cpu_profiler::scope(
        crate::services::cpu_profiler::Phase::PipewireFrameCopy,
    );
    let PipewireVideoInfo {
        width,
        height,
        format,
        crop,
    } = video;
    let bytes_per_pixel = match format {
        pw::spa::param::video::VideoFormat::RGB => PackedPixelFormat::Rgb24,
        pw::spa::param::video::VideoFormat::BGRx => PackedPixelFormat::Bgrx32,
        pw::spa::param::video::VideoFormat::BGRA => PackedPixelFormat::Bgra32,
        pw::spa::param::video::VideoFormat::RGBA => PackedPixelFormat::Rgba32,
        _ => PackedPixelFormat::FourBytesPerPixel,
    };
    let copied = copy_mapped_frame(
        samples,
        BufferChunk {
            offset: chunk.offset,
            size: chunk.size,
            stride: chunk.stride,
        },
        FrameLayout {
            width,
            height,
            pixel_format: bytes_per_pixel,
            crop: crop.map(|(x, y, width, height)| FrameCrop {
                x,
                y,
                width,
                height,
            }),
        },
    )?;
    let width = copied.width;
    let height = copied.height;
    let packed = copied.pixels;

    let Some((left, top, right, bottom)) =
        uniform_black_border_bounds(width, height, bytes_per_pixel.bytes_per_pixel(), &packed)
    else {
        return Some((width, height, packed));
    };
    let visible_width = right - left;
    let visible_height = bottom - top;
    let visible_row_bytes =
        (visible_width as usize).checked_mul(bytes_per_pixel.bytes_per_pixel())?;
    let visible_len = visible_row_bytes.checked_mul(visible_height as usize)?;
    let mut visible = Vec::with_capacity(visible_len);
    for row in top..bottom {
        let row_start = (row as usize)
            .checked_mul(width as usize)?
            .checked_add(left as usize)?
            .checked_mul(bytes_per_pixel.bytes_per_pixel())?;
        let row_end = row_start.checked_add(visible_row_bytes)?;
        visible.extend_from_slice(packed.get(row_start..row_end)?);
    }

    Some((visible_width, visible_height, Arc::from(visible)))
}

fn uniform_black_border_bounds(
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    pixels: &[u8],
) -> Option<(u32, u32, u32, u32)> {
    if width == 0 || height == 0 || !matches!(bytes_per_pixel, 3 | 4) {
        return None;
    }
    let required_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(bytes_per_pixel)?;
    if pixels.len() < required_len {
        return None;
    }

    let pixel_is_black = |x: u32, y: u32| {
        let start = (y as usize * width as usize + x as usize) * bytes_per_pixel;
        pixels[start..start + 3].iter().all(|channel| *channel == 0)
    };
    let row_is_black = |y: u32, left: u32, right: u32| (left..right).all(|x| pixel_is_black(x, y));
    let column_is_black =
        |x: u32, top: u32, bottom: u32| (top..bottom).all(|y| pixel_is_black(x, y));

    let mut top = 0;
    let mut bottom = height;
    while top < bottom && row_is_black(top, 0, width) {
        top += 1;
    }
    while bottom > top && row_is_black(bottom - 1, 0, width) {
        bottom -= 1;
    }
    if top == bottom {
        return None;
    }

    let mut left = 0;
    let mut right = width;
    while left < right && column_is_black(left, top, bottom) {
        left += 1;
    }
    while right > left && column_is_black(right - 1, top, bottom) {
        right -= 1;
    }

    (left > 0 || top > 0 || right < width || bottom < height).then_some((left, top, right, bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_rows_respect_chunk_offset_and_copy_exact_bytes() {
        let mut samples = vec![0xee, 0xee];
        samples.extend_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
        samples.extend_from_slice(&[0xaa; 4]);
        samples.extend_from_slice(&[70, 80, 90, 255, 100, 110, 120, 255]);
        samples.extend_from_slice(&[0xbb; 4]);

        let (width, height, pixels) = copy_tightly_packed_frame(
            &samples,
            PipewireChunkInfo {
                offset: 2,
                size: 20,
                stride: 12,
            },
            PipewireVideoInfo {
                width: 2,
                height: 2,
                format: pw::spa::param::video::VideoFormat::BGRA,
                crop: None,
            },
        )
        .expect("valid padded frame should be copied");

        assert_eq!((width, height), (2, 2));
        assert_eq!(
            pixels.as_ref(),
            &[10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]
        );
    }

    #[test]
    fn valid_crop_copies_exact_pixels_into_owned_storage() {
        let mut samples = vec![
            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18,
            255,
        ];
        let expected = [4, 5, 6, 255, 7, 8, 9, 255, 13, 14, 15, 255, 16, 17, 18, 255];

        let (width, height, pixels) = copy_tightly_packed_frame(
            &samples,
            PipewireChunkInfo {
                offset: 0,
                size: samples.len(),
                stride: 12,
            },
            PipewireVideoInfo {
                width: 3,
                height: 2,
                format: pw::spa::param::video::VideoFormat::RGBA,
                crop: Some((1, 0, 2, 2)),
            },
        )
        .expect("valid cropped frame should be copied");

        samples.fill(0);

        assert_eq!((width, height), (2, 2));
        assert_eq!(pixels.as_ref(), &expected);
    }

    #[test]
    fn wrapped_chunk_reads_rows_across_the_end_of_the_mapped_slice() {
        let samples = [
            6, 255, 0xee, 0xee, 0xee, 0xee, // wrapped tail of first row, then padding
            7, 8, 9, 255, 10, 11, 12, 255, // second row
            0xdd, 0xdd, 0xdd, 0xdd, // padding before the first row
            1, 2, 3, 255, 4, 5, // first row begins here and wraps
        ];

        let (width, height, pixels) = copy_tightly_packed_frame(
            &samples,
            PipewireChunkInfo {
                offset: 18,
                size: 20,
                stride: 12,
            },
            PipewireVideoInfo {
                width: 2,
                height: 2,
                format: pw::spa::param::video::VideoFormat::RGBA,
                crop: None,
            },
        )
        .expect("valid wrapped chunk should be copied");

        assert_eq!((width, height), (2, 2));
        assert_eq!(
            pixels.as_ref(),
            &[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]
        );
    }
}
