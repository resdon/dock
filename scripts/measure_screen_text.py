#!/usr/bin/env python3
"""Measure OCR-visible text positions in a Wayland screenshot."""

from __future__ import annotations

import argparse
import csv
import io
import math
import struct
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence


@dataclass(frozen=True)
class TextLine:
    text: str
    x: int
    y: int
    width: int
    height: int
    confidence: float


def png_dimensions(png: bytes) -> tuple[int, int]:
    if len(png) < 24 or png[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("input is not a valid PNG screenshot")
    width, height = struct.unpack(">II", png[16:24])
    if width == 0 or height == 0:
        raise ValueError("screenshot has empty dimensions")
    return width, height


def parse_tesseract_tsv(tsv: str, min_confidence: float = 25.0) -> list[TextLine]:
    grouped: dict[tuple[str, str, str, str], list[dict[str, str]]] = {}
    for row in csv.DictReader(io.StringIO(tsv), delimiter="\t"):
        if row.get("level") != "5" or not row.get("text", "").strip():
            continue
        try:
            confidence = float(row["conf"])
            if confidence < min_confidence:
                continue
            key = (row["page_num"], row["block_num"], row["par_num"], row["line_num"])
            grouped.setdefault(key, []).append(row)
        except (KeyError, ValueError):
            continue

    lines: list[TextLine] = []
    for words in grouped.values():
        try:
            left = min(int(word["left"]) for word in words)
            top = min(int(word["top"]) for word in words)
            right = max(int(word["left"]) + int(word["width"]) for word in words)
            bottom = max(int(word["top"]) + int(word["height"]) for word in words)
            confidence = sum(float(word["conf"]) for word in words) / len(words)
        except (KeyError, ValueError):
            continue
        lines.append(
            TextLine(
                text=" ".join(word["text"].strip() for word in words),
                x=left,
                y=top,
                width=right - left,
                height=bottom - top,
                confidence=confidence,
            )
        )
    return sorted(lines, key=lambda line: (line.y, line.x))


def matching_lines(query: str, lines: Sequence[TextLine]) -> list[TextLine]:
    normalized_query = " ".join(query.casefold().split())
    if not normalized_query:
        return []
    return [
        line
        for line in lines
        if normalized_query in " ".join(line.text.casefold().split())
    ]


def requested_lines(queries: Sequence[str], lines: Sequence[TextLine]) -> list[TextLine]:
    if not queries:
        return list(lines)
    normalized_queries = [" ".join(query.casefold().split()) for query in queries]
    return [
        line
        for line in lines
        if any(
            query and query in " ".join(line.text.casefold().split())
            for query in normalized_queries
        )
    ]


def corner_gaps(
    line: TextLine, screen_width: int, screen_height: int, anchor: str
) -> tuple[int, int]:
    if anchor not in {"top-left", "top-right", "bottom-left", "bottom-right"}:
        raise ValueError(f"unsupported corner anchor: {anchor}")
    if screen_width <= 0 or screen_height <= 0:
        raise ValueError("screen dimensions must be positive")
    x_gap = line.x if anchor.endswith("left") else screen_width - line.x - line.width
    y_gap = line.y if anchor.startswith("top") else screen_height - line.y - line.height
    return x_gap, y_gap


def capture_screenshot(output_name: str | None) -> bytes:
    with tempfile.TemporaryDirectory(prefix="dock-screen-measure-") as temp_dir:
        screenshot = Path(temp_dir) / "screen.png"
        command = ["grim"]
        if output_name:
            command.extend(["-o", output_name])
        command.append(str(screenshot))
        subprocess.run(command, check=True, capture_output=True)
        return screenshot.read_bytes()


def recognize_text(png: bytes, min_confidence: float) -> list[TextLine]:
    result = subprocess.run(
        ["tesseract", "stdin", "stdout", "tsv"],
        input=png,
        capture_output=True,
        check=True,
    )
    return parse_tesseract_tsv(result.stdout.decode("utf-8", errors="replace"), min_confidence)


def parse_match(value: str) -> tuple[str, str]:
    label, separator, text = value.partition("=")
    if not separator or not label.strip() or not text.strip():
        raise argparse.ArgumentTypeError("matches must use LABEL=VISIBLE_TEXT")
    return label.strip(), text.strip()


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Capture a Wayland output and report Tesseract's observed text bounding boxes "
            "and distances from a screen corner."
        )
    )
    parser.add_argument("--image", type=Path, help="measure an existing PNG screenshot instead of capturing")
    parser.add_argument("--output-name", help="capture only this output (grim -o; e.g. DP-1)")
    parser.add_argument(
        "--anchor",
        required=True,
        choices=("top-left", "top-right", "bottom-left", "bottom-right"),
        help="corner from which the reported gaps are measured",
    )
    parser.add_argument(
        "--match",
        action="append",
        type=parse_match,
        default=[],
        metavar="LABEL=TEXT",
        help="filter OCR output to lines containing this visible text; repeat as needed",
    )
    parser.add_argument(
        "--all-lines",
        action="store_true",
        help="show all recognized text (by default --match limits output to matching lines)",
    )
    parser.add_argument(
        "--min-confidence",
        type=float,
        default=25.0,
        help="minimum Tesseract confidence for reported lines (default: 25)",
    )
    args = parser.parse_args(argv)

    if not math.isfinite(args.min_confidence) or not 0 <= args.min_confidence <= 100:
        parser.error("--min-confidence must be between 0 and 100")
    if args.image and args.output_name:
        parser.error("--output-name is only valid when capturing the live screen")

    try:
        png = args.image.read_bytes() if args.image else capture_screenshot(args.output_name)
        width, height = png_dimensions(png)
        lines = recognize_text(png, args.min_confidence)
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"screen measurement failed: {error}", file=sys.stderr)
        return 1

    source = str(args.image) if args.image else (args.output_name or "all outputs")
    print(f"Screenshot: {source} ({width}x{height} physical pixels)")
    print(f"Measured from: {args.anchor}; Tesseract confidence threshold: {args.min_confidence:g}")

    if not lines:
        print("No text was recognized. This does not prove that no text is visible.")
    else:
        displayed_lines = lines if args.all_lines else requested_lines(
            [query for _, query in args.match], lines
        )
        if displayed_lines:
            heading = "Recognized text bounding boxes:"
            if args.match and not args.all_lines:
                heading = "Recognized text bounding boxes matching requested text:"
            print(f"\n{heading}")
        elif args.match and not args.all_lines:
            print("\nNo recognized lines matched requested text; use --all-lines to inspect OCR output.")
        for line in displayed_lines:
            x_gap, y_gap = corner_gaps(line, width, height, args.anchor)
            print(
                f'  "{line.text}" confidence={line.confidence:.0f}% '
                f"box=({line.x},{line.y},{line.width},{line.height})px "
                f"corner-gaps=({x_gap},{y_gap})px"
            )

    for label, query in args.match:
        found = matching_lines(query, lines)
        print(f"\nMatch {label}={query!r}:")
        if not found:
            print("  not recognized; inspect the screenshot or lower --min-confidence")
            continue
        for line in found:
            x_gap, y_gap = corner_gaps(line, width, height, args.anchor)
            print(
                f'  "{line.text}" confidence={line.confidence:.0f}% '
                f"box=({line.x},{line.y},{line.width},{line.height})px "
                f"corner-gaps=({x_gap},{y_gap})px"
            )

    print(
        "\nCoordinates are screenshot pixels (usually physical pixels). OCR boxes bound recognized text, "
        "not the full surface or the username avatar; low-confidence or rotated text can be missed."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
