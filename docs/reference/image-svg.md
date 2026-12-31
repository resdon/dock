# Image & SVG Processing Reference

Covers the direct `image`, `base64`, `resvg`, `rgb`, and `gif` dependencies plus the `usvg` and `tiny-skia` components provided transitively by `resvg`.

---

## 1. image

**Version:** `0.25.10`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/image |
| GitHub Repository | https://github.com/image-rs/image |

### Architecture in Dock

The `image` crate provides raster image loading and saving. Dock uses it for application icons, format detection, pixel conversion, and PNG SVG-cache output.

#### Key Concepts

- **DynamicImage**: Format-agnostic image type (RGBA8, RGB8, etc.)
- **ImageFormat**: Detected or specified image format
- **Codec**: Format-specific encoder/decoder

#### Enabled Formats

The root manifest enables BMP, DDS, EXR, farbfeld, GIF, HDR, ICO, JPEG, PNG,
PNM, QOI, TGA, TIFF, and WebP support, plus Rayon-backed image operations.
AVIF support is disabled; Dock does not use the AVIF encoder.
These decoders remain enabled because runtime icon loading uses `image::open`
on resolved raster paths; narrowing the format list could reject existing
theme, application, or user-provided icons.

---

## 2. resvg & usvg

**Version:** resvg `0.51.0`, usvg `0.51.0`

### Official Documentation

| Resource | URL |
|----------|-----|
| resvg API | https://docs.rs/resvg |
| usvg API | https://docs.rs/usvg |
| GitHub Repository | https://github.com/linebender/resvg |

### Architecture in Dock

resvg provides SVG-to-pixel conversion. usvg handles SVG parsing and layout. Dock uses them for:
- Rendering SVG application icons to raster images
- Converting SVG paths to pixel data for GPU textures

#### Pipeline

```
SVG file → usvg (parse + layout) → resvg (rasterize) → pixel buffer → GPU texture
```

#### Integration Notes

- `resvg` is a direct root dependency; its matching `usvg` parser is transitive.
- Dock routes SVG parsing through one shared, lazily initialized
  `FontdbResolver::system`. This preserves system-font discovery for SVG text
  without constructing a font database for every icon.
- `usvg` 0.51 uses HarfRust and Skrifa for SVG text shaping and font parsing.
- Its SVG text path uses `fontdb 0.24` and the newer HarfRust/Skrifa stack;
  this is intentionally separate from `fontdb 0.23` required by
  `cosmic-text 0.19` in `wgpu-api`.
- usvg produces a tree of SVG elements; resvg renders that tree to pixels.
- Compressed SVGZ icons are gzip-decoded before parsing, with expanded input
  limited to 16 MiB to avoid unbounded decompression.
- The output is typically RGBA8 pixel data ready for GPU upload.
- SVG rendering is CPU-bound; cache rendered results for frequently used icons.
- `resvg`/`usvg 0.51` require Rust 1.89; the MSRV job checks both Cargo graphs.

---

## 3. tiny-skia (transitive)

**Version:** `0.12.0`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/tiny-skia |
| GitHub Repository | https://github.com/linebender/tiny-skia |

### Architecture in Dock

tiny-skia provides a 2D Canvas API (subset of Skia). Dock uses it for:
- Raster operations on images
- Drawing primitives (lines, rectangles, paths)
- Image compositing and transformations

#### Integration Notes

- tiny-skia is CPU-based, not GPU-accelerated.
- Use for preprocessing images before GPU upload.
- Integrates with `image` crate for format conversion.

---

## 4. Direct dependency ownership

| Dependency | Owner / status | Purpose |
|------------|----------------|---------|
| `image 0.25.10` | Direct: root `dock` | Raster decoding, conversion, PNG cache output |
| `base64 0.23.1` | Direct: root `dock` | Terminal image payloads; unified with usvg's version |
| `resvg 0.51.0` | Direct: root `dock` | SVG rasterization |
| `usvg 0.51.0` | Transitive: through `resvg` | SVG parsing, layout, and text |
| `tiny-skia 0.12.0` | Transitive: through `resvg` | CPU-side SVG raster canvas |
| `rgb 0.8` | Direct: root `dock` | RGB pixel types |
| `gif 0.14` | Direct: `wgpu-api` | Animated image decoding |

`cairo-rs`, `fast_image_resize`, `linicon`, `sixel-rs`, and `icy_sixel` are not
current direct dependencies and are not part of Dock's image-rendering path.

---

## Dependency Compatibility

| Library | Version | Notes |
|---------|---------|-------|
| image | `0.25.10` | Direct root dependency; AVIF disabled |
| resvg | `0.51.0` | Direct root dependency |
| usvg | `0.51.0` | Transitive parser; upgrade with resvg |
| tiny-skia | `0.12.0` | Transitive SVG raster canvas |
| base64 | `0.23.1` | Direct root dependency; one version shared with usvg |

## Common Issues

| Issue | Cause | Solution |
|-------|-------|----------|
| SVG render fails | Invalid SVG syntax | Validate SVG before rendering |
| Icon not found | Desktop entry or icon path is invalid | Check the resolved icon path and installed icon theme |
| Resize artifacts | Resampling filter is unsuitable | Check the `image` Lanczos3 resize path |
| Memory usage high | Too many cached images | Implement LRU cache with size limit |
| GIF not animating | Frame timing wrong | Check GIF frame delay values |

## Testing

- **Image changes**: Visual inspection of rendered icons
- **SVG changes**: Run the SVG path and text rasterization tests, then visually inspect under Wayland
- **Resize changes**: Compare quality at different scales
