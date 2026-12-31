# Text & Fonts Reference

Covers the `cosmic-text`, `fontdb`, and `glyphon` GPU text stack and the separate `resvg`/`usvg` SVG text stack.

---

## 1. cosmic-text

**Version:** `0.19`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/cosmic-text |
| GitHub Repository | https://github.com/pop-os/cosmic-text |
| Smithay Ecosystem | https://github.com/Smithay |

### Architecture in Dock

cosmic-text provides text shaping and layout. Dock uses it for:
- Text rendering in dock labels and tooltips
- Multi-line text layout
- Font feature handling (ligatures, kerning)
- International text support (Unicode, bidirectional text)

#### Key Concepts

- **FontContext**: Shaping context for a single font.
- **SwapBuffer**: Double-buffered text buffer for efficient updates.
- **Shaping**: Converting text strings to glyph positions and advances.
- **Layout**: Determining line breaks and text flow.
- **Rasterizer**: Converting glyph outlines to pixel data (cosmic-text uses swash).

#### Pipeline

```
Text string → cosmic-text (shape + layout) → swash (rasterize glyphs) → pixel buffer → GPU texture
```

#### Integration Notes

- cosmic-text is CPU-based. Cache shaped text for frequently displayed strings.
- Font discovery uses `fontdb` internally.
- Application fonts can be registered from owned byte data and selected by family name; the date/time clock, weekday/date, and context-menu/window-list text use bundled Noto Serif (`assets/fonts/font.ttf`). Popup text falls back to the renderer's default family if the asset is unavailable. Clock and date families are configurable through `date_time_block_time_font_family` and `date_time_block_date_font_family`; saved configs naming the removed `Final Draft` font migrate to Noto Serif.
- Supports OpenType features (kerning, ligatures, small caps).
- Integrates with the Smithay ecosystem for Wayland applications.

---

## 2. fontdb

**Version:** `0.23`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/fontdb |
| GitHub Repository | https://github.com/RazrFalcon/fontdb |

### Architecture in Dock

fontdb provides font discovery and database management. Dock uses it for:
- Discovering system fonts
- Loading fonts by family name
- Font face selection and matching

#### Key Concepts

- **Database**: Collection of available fonts.
- **Query**: Font selection criteria (family, weight, style).
- **FaceInfo**: Information about a matched font (file path, index).

#### Integration Notes

- fontdb scans standard font directories (`/usr/share/fonts`, `~/.local/share/fonts`).
- Use `query()` to find fonts by family name and style.
- Font data can be loaded from files or memory buffers.

---

## 3. swash

**Version:** `0.2`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/swash |
| GitHub Repository | https://github.com/linebender/swash |

### Architecture in Dock

swash provides font outline extraction and glyph rasterization. Dock uses it for:
- Extracting glyph outlines from OpenType/TrueType fonts
- Rasterizing glyphs to pixel data
- Subpixel antialiasing for crisp text rendering

#### Key Concepts

- **Scale**: Glyph scaler that produces outlines or rasterized images.
- **Outline**: Vector representation of a glyph.
- **Raster**: Pixel representation of a glyph.
- **Transform**: Glyph transformation (scale, rotation, position).

#### Integration Notes

- swash is part of the Linebender ecosystem.
- Supports subpixel antialiasing for better text quality on LCD displays.
- Can produce both outlines (for vector rendering) and rasters (for bitmap rendering).

---

## Font-stack boundaries

GPU-rendered UI text uses `glyphon 0.12` with `cosmic-text 0.19` and the
`fontdb 0.23` database exposed by `wgpu-api`. `fontdb` discovers and loads
system fonts and depends on `ttf-parser 0.25`; HarfRust `0.5.2` shapes text,
Skrifa `0.40` supplies font data, and Swash `0.2.10` rasterizes glyphs.

SVG text uses the separately coupled `resvg/usvg 0.51` stack. `usvg` brings
`fontdb 0.24`, HarfRust `0.16.2`, and Skrifa `0.50`/`read-fonts 0.47` for
font discovery, shaping, and parsing. `fontdb 0.24` no longer uses
`ttf-parser`, but the released `cosmic-text 0.19` stack still requires
`fontdb 0.23`, so the active GPU text path retains the parser advisory. Dock
shares one lazy system-font resolver across SVG parses. These upstream version
splits are intentional and must not be forced together with Cargo overrides.

The glyphon Git revision `030adffcda5a4c2683fa9ee3383399171d4ad0db` retains
PR #182's `lru 0.18.2` update; the crates.io `0.12.0` release still requests
`lru ^0.16.2`.

## 4. Unicode and Text Standards

These are essential references for correct international text, glyph shaping, font fallback, emoji, and right-to-left text rendering.

### Unicode Standard

| Resource | URL |
|----------|-----|
| Unicode Home Page | https://home.unicode.org |
| Unicode Standard Documentation | https://home.unicode.org/standard/overview |
| Unicode Character Database | https://home.unicode.org/unicode-character-database |
| Unicode Technical Reports | https://www.unicode.org/reports |
| Unicode Emoji | https://unicode.org/emoji |

**Relevance to Dock:** cosmic-text and swash rely on the Unicode standard for character encoding, script detection, and glyph indexing. Understanding Unicode is essential for:
- Correct character-to-glyph mapping across scripts
- Emoji rendering and variation selectors
- Font fallback chains for missing glyphs
- Normalization (NFC, NFD) for text comparison

### Unicode Bidirectional Algorithm (UAX #9)

| Resource | URL |
|----------|-----|
| UAX #9: Bidirectional Algorithm | https://www.unicode.org/reports/tr9 |
| Unicode Bidi Algorithm Overview | https://www.unicode.org/reports/tr9/#BD |
| Bidi Character Embedding | https://www.unicode.org/reports/tr9/#Character.Types |

**Relevance to Dock:** Required for correct rendering of mixed-direction text (e.g., English with Arabic or Hebrew). cosmic-text implements the bidirectional algorithm for layout. Key concepts:
- Base direction detection (left-to-right vs right-to-left)
- Character-level directionality (strong, weak, neutral)
- Embedding and overriding levels
- Visual vs logical ordering

### OpenType Specification

| Resource | URL |
|----------|-----|
| OpenType Specification | https://learn.microsoft.com/en-us/typography/opentype/spec/ |
| OpenType Font Files | https://learn.microsoft.com/en-us/typography/opentype/spec/otff |
| OpenType Layout | https://learn.microsoft.com/en-us/typography/opentype/spec/chapter2 |
| OpenType Feature Tags | https://learn.microsoft.com/en-us/typography/opentype/spec/featuretags |
| W3C CSS Fonts Module (OpenType features) | https://www.w3.org/TR/css-fonts-4 |

**Relevance to Dock:** OpenType features control glyph substitution and positioning. cosmic-text and swash support OpenType features for:
- **Kerning** (`kern`): Adjust spacing between specific glyph pairs
- **Ligatures** (`liga`, `dlig`): Combine characters into single glyphs
- **Small Caps** (`smcp`): Uppercase-like forms at lowercase size
- **Numerics** (`lnum`, `onum`): Lining vs oldstyle figures
- **Alternates** (`salt`, `ss01`–`ss20`): Stylistic alternates
- **Glyph positioning** (`mark`, `mkmk`): Mark-to-base and mark-to-mark

---

## Dependency Compatibility

| Library | Version | Ownership / Notes |
|---------|---------|-------------------|
| cosmic-text | `0.19` | Transitive through pinned `glyphon` in `wgpu-api` |
| fontdb | `0.23` / `0.24` | Direct in `wgpu-api` / transitive via `usvg` |
| glyphon | `0.12` at pinned Git revision | Direct in `wgpu-api`; pin preserves its lru update |
| harfrust | `0.5.2` / `0.16.2` | Transitive via cosmic-text / usvg |
| swash | `0.2.10` | Transitive via cosmic-text |
| skrifa | `0.40` / `0.44` / `0.50` | Transitive, upstream-constrained font stack |
| ttf-parser | `0.25.1` | Transitive via fontdb 0.23; RustSec unmaintained advisory, no fixed release |

## Common Issues

| Issue | Cause | Solution |
|-------|-------|----------|
| Text not rendering | Font not found | Check fontdb database and font paths |
| Text blurry | DPI mismatch | Set correct device pixel ratio |
| Shaping slow | Long text strings | Cache shaped text results |
| Missing glyphs | Font doesn't cover script | Add fallback fonts for the script |
| Kerning wrong | Font feature not enabled | Enable kerning in cosmic-text |

The active `ttf-parser 0.25.1` dependency is reported by RustSec as unmaintained
(`RUSTSEC-2026-0192`); no patched release is available. It is pulled through
`fontdb 0.23` in the GPU text graph.

## Testing

- **Text changes**: Visual inspection of rendered text
- **Font changes**: Verify font discovery and loading
- **Shaping changes**: Test with various Unicode scripts
- **Date/time fonts**: Verify Noto Serif for the clock and weekday/date.
- Clock and date font families are configurable through `date_time_block_time_font_family` and `date_time_block_date_font_family`.
