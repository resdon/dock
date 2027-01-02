# Measuring rendered screen positions

`scripts/measure_screen_text.py` measures OCR-visible text in a screenshot. Unlike
layout unit tests, it observes the composed screen image after Dock's rendering,
surface positioning, scaling, and compositor placement have all taken effect.
It reports Tesseract's text bounding boxes and their pixel distances from a
selected screen corner.

## Requirements

- A running Wayland session and `grim` for live capture.
- `tesseract` with its English language data for OCR.
- Python 3; the utility and its tests use only the standard library.

On Arch Linux, install `grim` and `tesseract` (the English trained data is
usually provided by `tesseract-data-eng`).

## Capture and measure

Capture a particular output by its compositor output name. This is important on
multi-monitor systems: measuring the combined desktop image uses the combined
image's outer edges, not the selected monitor's edges.

```bash
python3 scripts/measure_screen_text.py \
  --output-name DP-1 \
  --anchor bottom-left \
  --match username="$(id -un)" \
  --match time="02:52 AM" \
  --match date="2 January"
```

The displayed text changes with time and locale; use the exact text visible on
screen for each `--match`. To scan an existing PNG instead, pass `--image path`;
do not also pass `--output-name`:

```bash
python3 scripts/measure_screen_text.py --image /path/to/screenshot.png --anchor bottom-right
```

When `--match` is supplied, the report shows only OCR lines containing one of
the requested strings; use `--all-lines` to include every recognized line.
Without matches, all recognized lines are shown. Each box is
`(x, y, width, height)` in screenshot pixels, followed by horizontal and
vertical gaps from the selected corner. The screenshot's top-left is `(0, 0)`;
when capturing one output, coordinates and gaps are relative to that output.

## Interpretation and limitations

- These are observed text boxes, not configured draw coordinates, Wayland
  surface rectangles, or complete widget bounds. They reveal final visual
  placement and clipping of recognized text.
- The username match covers its text only, not the avatar icon or account button
  hit area. Tesseract confidence is printed for every line; OCR may miss small,
  low-contrast, or rotated text. “Not recognized” is not proof that the item is
  absent.
- Screenshot pixels are normally physical pixels. Dock offsets are logical
  pixels, so do not compare the values directly under non-unit output scaling
  without accounting for the compositor scale.
- Select the output containing the dock. For saved screenshots, positions are
  relative to the screenshot image; if it is a crop, they are not global output
  coordinates.

Run the deterministic parser/geometry tests without a Wayland session:

```bash
python3 -m unittest discover -s scripts -p 'test_measure_screen_text.py' -v
```

The tests validate TSV box aggregation and corner-gap arithmetic. Only a live
capture can confirm the current rendered positions.
