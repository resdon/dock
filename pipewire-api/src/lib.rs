//! PipeWire capture contracts, raw-video negotiation, and mapped-buffer copying.
//!
//! This crate is the first extraction step toward a PipeWire transport boundary.
//! It serializes a raw-video SPA format offer and owns renderer-neutral frame
//! contracts, but it contains no PipeWire worker or portal integration; Dock
//! still owns those resources and adapts buffer metadata to these types.

mod negotiation;
mod stream;

pub use negotiation::{parse_raw_video_format, raw_video_format_offer, NegotiatedRawVideoFormat};
pub use stream::{
    FrameSize, FrameSnapshot, LatestFrameError, LatestFrameStore, StreamConfig, StreamError,
    StreamErrorKind, StreamState,
};

use std::sync::Arc;

/// Pixel packing needed to calculate source row sizes for supported packed frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackedPixelFormat {
    /// Three bytes per pixel, in the negotiated source channel order.
    Rgb24,
    /// Four bytes per pixel with B, G, R, and padding bytes.
    Bgrx32,
    /// Four bytes per pixel in B, G, R, A order.
    Bgra32,
    /// Four bytes per pixel in R, G, B, A order.
    Rgba32,
    /// Four bytes per pixel whose channel order is not represented by this API.
    FourBytesPerPixel,
}

impl PackedPixelFormat {
    /// Returns the number of source bytes occupied by one pixel.
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb24 => 3,
            Self::Bgrx32 | Self::Bgra32 | Self::Rgba32 | Self::FourBytesPerPixel => 4,
        }
    }
}

/// Byte range and source-row stride for one mapped capture buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BufferChunk {
    /// Byte offset of the chunk within the mapped byte slice.
    pub offset: usize,
    /// Number of valid bytes in the chunk.
    pub size: usize,
    /// Byte distance between adjacent source rows; zero means tightly packed.
    pub stride: i32,
}

/// Optional crop rectangle in source-frame pixel coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameCrop {
    /// Left edge in source pixels; negative values are invalid.
    pub x: i32,
    /// Top edge in source pixels; negative values are invalid.
    pub y: i32,
    /// Crop width in pixels.
    pub width: u32,
    /// Crop height in pixels.
    pub height: u32,
}

/// Negotiated source-frame geometry and packed pixel layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    /// Full negotiated source width in pixels.
    pub width: u32,
    /// Full negotiated source height in pixels.
    pub height: u32,
    /// Packed source-pixel layout.
    pub pixel_format: PackedPixelFormat,
    /// Optional source-coordinate crop; invalid crop metadata is ignored.
    pub crop: Option<FrameCrop>,
}

/// A validated, tightly packed frame copied out of a mapped capture buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedFrame {
    /// Published frame width in pixels, after applying valid crop metadata.
    pub width: u32,
    /// Published frame height in pixels, after applying valid crop metadata.
    pub height: u32,
    /// Packed source-pixel format retained from negotiation.
    pub pixel_format: PackedPixelFormat,
    /// Owned packed pixel bytes; this storage does not borrow the mapped buffer.
    pub pixels: Arc<[u8]>,
}

/// Copies a mapped buffer chunk into tightly packed owned rows.
///
/// # Coordinate Space
/// `width`, `height`, and crop coordinates are source-frame pixels.
///
/// # Units
/// Chunk offsets, sizes, and strides are bytes. A zero stride denotes tightly
/// packed rows.
///
/// # Invariants
/// A valid chunk must cover the negotiated source layout. Invalid dimensions,
/// chunk sizes, strides, or byte arithmetic return `None`; invalid crop metadata
/// is ignored and the full source frame is copied. The chunk offset wraps at the
/// end of the mapped slice, matching the existing Dock capture behavior.
///
/// # Ownership
/// Returned pixels are copied into an `Arc<[u8]>` and remain valid after the
/// mapped buffer is returned to its producer. A tightly packed full-frame chunk
/// at offset zero uses one allocation/copy into owned storage.
pub fn copy_mapped_frame(
    mapped_bytes: &[u8],
    chunk: BufferChunk,
    layout: FrameLayout,
) -> Option<CapturedFrame> {
    if mapped_bytes.is_empty()
        || chunk.size == 0
        || chunk.size > mapped_bytes.len()
        || layout.width == 0
        || layout.height == 0
    {
        return None;
    }

    let bytes_per_pixel = layout.pixel_format.bytes_per_pixel();
    let row_bytes = (layout.width as usize).checked_mul(bytes_per_pixel)?;
    let row_stride = if chunk.stride == 0 {
        row_bytes
    } else {
        usize::try_from(chunk.stride).ok()?
    };
    if row_stride < row_bytes {
        return None;
    }

    let (crop_x, crop_y, crop_width, crop_height) = layout
        .crop
        .and_then(|crop| {
            let x = u32::try_from(crop.x).ok()?;
            let y = u32::try_from(crop.y).ok()?;
            let right = x.checked_add(crop.width)?;
            let bottom = y.checked_add(crop.height)?;
            (crop.width > 0 && crop.height > 0 && right <= layout.width && bottom <= layout.height)
                .then_some((x, y, crop.width, crop.height))
        })
        .unwrap_or((0, 0, layout.width, layout.height));

    let crop_x_bytes = (crop_x as usize).checked_mul(bytes_per_pixel)?;
    let crop_row_bytes = (crop_width as usize).checked_mul(bytes_per_pixel)?;
    let packed_len = crop_row_bytes.checked_mul(crop_height as usize)?;
    let required_size = row_stride
        .checked_mul((layout.height as usize).saturating_sub(1))?
        .checked_add(row_bytes)?;
    if required_size > chunk.size {
        return None;
    }

    let offset = chunk.offset % mapped_bytes.len();
    let pixels: Arc<[u8]> = if crop_x == 0
        && crop_y == 0
        && crop_width == layout.width
        && crop_height == layout.height
        && offset == 0
        && row_stride == row_bytes
    {
        Arc::from(&mapped_bytes[..packed_len])
    } else {
        let mut packed = Vec::with_capacity(packed_len);
        for row in 0..crop_height as usize {
            let source_row = (crop_y as usize).checked_add(row)?;
            let row_offset = source_row.checked_mul(row_stride)?;
            let row_start =
                offset.checked_add(row_offset)?.checked_add(crop_x_bytes)? % mapped_bytes.len();
            let first_part_len = crop_row_bytes.min(mapped_bytes.len() - row_start);
            packed.extend_from_slice(&mapped_bytes[row_start..row_start + first_part_len]);
            if first_part_len < crop_row_bytes {
                packed.extend_from_slice(&mapped_bytes[..crop_row_bytes - first_part_len]);
            }
        }
        Arc::from(packed)
    };

    Some(CapturedFrame {
        width: crop_width,
        height: crop_height,
        pixel_format: layout.pixel_format,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_layout(width: u32, height: u32, crop: Option<FrameCrop>) -> FrameLayout {
        FrameLayout {
            width,
            height,
            pixel_format: PackedPixelFormat::Rgba32,
            crop,
        }
    }

    #[test]
    fn copies_padded_rows_from_nonzero_offset() {
        let mut mapped = vec![0xee, 0xee];
        mapped.extend_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
        mapped.extend_from_slice(&[0xaa; 4]);
        mapped.extend_from_slice(&[70, 80, 90, 255, 100, 110, 120, 255]);
        mapped.extend_from_slice(&[0xbb; 4]);

        let frame = copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 2,
                size: 20,
                stride: 12,
            },
            rgba_layout(2, 2, None),
        )
        .expect("valid padded frame should be copied");

        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.pixel_format, PackedPixelFormat::Rgba32);
        assert_eq!(
            frame.pixels.as_ref(),
            &[10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]
        );
    }

    #[test]
    fn crop_is_copied_into_owned_storage() {
        let mut mapped = vec![
            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18,
            255,
        ];
        let frame = copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 12,
            },
            rgba_layout(
                3,
                2,
                Some(FrameCrop {
                    x: 1,
                    y: 0,
                    width: 2,
                    height: 2,
                }),
            ),
        )
        .expect("valid crop should be copied");
        mapped.fill(0);

        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(
            frame.pixels.as_ref(),
            &[4, 5, 6, 255, 7, 8, 9, 255, 13, 14, 15, 255, 16, 17, 18, 255]
        );
    }

    #[test]
    fn wrapped_chunk_reads_rows_across_mapped_slice_end() {
        let mapped = [
            6, 255, 0xee, 0xee, 0xee, 0xee, 7, 8, 9, 255, 10, 11, 12, 255, 0xdd, 0xdd, 0xdd, 0xdd,
            1, 2, 3, 255, 4, 5,
        ];
        let frame = copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 18,
                size: 20,
                stride: 12,
            },
            rgba_layout(2, 2, None),
        )
        .expect("valid wrapped chunk should be copied");

        assert_eq!(
            frame.pixels.as_ref(),
            &[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]
        );
    }

    #[test]
    fn invalid_crop_is_ignored_and_invalid_geometry_is_rejected() {
        let mapped = [1, 2, 3, 255, 4, 5, 6, 255];
        let frame = copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 0,
            },
            rgba_layout(
                2,
                1,
                Some(FrameCrop {
                    x: -1,
                    y: 0,
                    width: 1,
                    height: 1,
                }),
            ),
        )
        .expect("invalid crop metadata should fall back to the full frame");
        assert_eq!((frame.width, frame.height), (2, 1));

        assert!(copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: 7,
                stride: 8,
            },
            rgba_layout(2, 1, None),
        )
        .is_none());
        assert!(copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 4,
            },
            rgba_layout(2, 1, None),
        )
        .is_none());
        assert!(copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: -1,
            },
            rgba_layout(2, 1, None),
        )
        .is_none());
        assert!(copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 0,
            },
            rgba_layout(0, 1, None),
        )
        .is_none());
        assert!(copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 0,
            },
            rgba_layout(u32::MAX, u32::MAX, None),
        )
        .is_none());
    }

    #[test]
    fn rgb_rows_use_three_bytes_per_pixel() {
        let mapped = [1, 2, 3, 4, 5, 6];
        let frame = copy_mapped_frame(
            &mapped,
            BufferChunk {
                offset: 0,
                size: mapped.len(),
                stride: 0,
            },
            FrameLayout {
                width: 2,
                height: 1,
                pixel_format: PackedPixelFormat::Rgb24,
                crop: None,
            },
        )
        .expect("valid RGB frame should be copied");

        assert_eq!(frame.pixels.as_ref(), &mapped);
    }
}
