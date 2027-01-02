import unittest

from measure_screen_text import (
    TextLine,
    corner_gaps,
    matching_lines,
    parse_tesseract_tsv,
    png_dimensions,
    requested_lines,
)


class ScreenTextMeasurementTests(unittest.TestCase):
    def test_tsv_words_are_combined_into_observed_line_bounds(self):
        tsv = (
            "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n"
            "5\t1\t1\t1\t1\t1\t10\t20\t30\t12\t90\t02:52\n"
            "5\t1\t1\t1\t1\t2\t45\t19\t18\t13\t80\tAM\n"
            "5\t1\t1\t1\t2\t1\t11\t40\t52\t15\t-1\t\n"
        )

        lines = parse_tesseract_tsv(tsv)

        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0], TextLine("02:52 AM", 10, 19, 53, 13, 85.0))

    def test_matching_ignores_case_and_repeated_whitespace(self):
        line = TextLine("Res Don", 3, 4, 20, 8, 92.0)
        self.assertEqual(matching_lines("res   don", [line]), [line])

    def test_requested_lines_limits_output_to_matching_targets(self):
        username = TextLine("resdon", 3, 4, 20, 8, 92.0)
        unrelated = TextLine("browser tab", 30, 40, 50, 8, 88.0)

        self.assertEqual(requested_lines(["resdon"], [username, unrelated]), [username])
        self.assertEqual(requested_lines([], [username, unrelated]), [username, unrelated])

    def test_corner_gaps_measure_from_actual_text_bounds(self):
        line = TextLine("clock", 12, 24, 80, 16, 95.0)

        self.assertEqual(corner_gaps(line, 1920, 1080, "bottom-left"), (12, 1040))
        self.assertEqual(corner_gaps(line, 1920, 1080, "bottom-right"), (1828, 1040))
        self.assertEqual(corner_gaps(line, 1920, 1080, "top-left"), (12, 24))
        self.assertEqual(corner_gaps(line, 1920, 1080, "top-right"), (1828, 24))

    def test_invalid_corner_or_dimensions_are_rejected(self):
        line = TextLine("clock", 12, 24, 80, 16, 95.0)
        with self.assertRaises(ValueError):
            corner_gaps(line, 0, 1080, "bottom-left")
        with self.assertRaises(ValueError):
            corner_gaps(line, 1920, 1080, "left")

    def test_png_dimensions_require_a_valid_nonempty_png(self):
        header = b"\x89PNG\r\n\x1a\n" + b"\x00" * 8 + (1920).to_bytes(4, "big") + (1080).to_bytes(4, "big")
        self.assertEqual(png_dimensions(header), (1920, 1080))
        with self.assertRaises(ValueError):
            png_dimensions(b"not png")


if __name__ == "__main__":
    unittest.main()
