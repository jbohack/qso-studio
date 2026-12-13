"""Deterministic decoder comparison fixtures, independent of external binaries."""

import io
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import wave

from decoder_compare import (
    Decode, Slot, pair, pair_summary, parse_jtdx, prepare_wav, read_tsv, require_complete, run_jtdx, write_tsv,
)


class CompareTests(unittest.TestCase):
    def test_jtdx_depth_and_maxdec_are_independent(self):
        for mode, depth, preset, maxdec in [
            ("FT8", 2, "default", False), ("FT8", 3, "default", False),
            ("FT8", 3, "suite", True), ("FT4", 2, "suite", False),
        ]:
            with self.subTest(mode=mode, depth=depth, preset=preset), tempfile.TemporaryDirectory() as folder:
                root = Path(folder)
                args = SimpleNamespace(mode=mode, depth=depth, jtdx_preset=preset, jtdx_tsv=None,
                                       jtdx=Path(__file__), threads=8, mycall=None, timeout=5)
                with patch("decoder_compare.run", return_value=("<DecodeFinished> 0 0", 0.1)) as run:
                    _, metadata, _ = run_jtdx(args, root, {"slot": root / "000000.wav"})
                command = run.call_args.args[0]
                self.assertEqual(command[command.index("-d") + 1], str(depth))
                self.assertEqual("-M" in command, maxdec)
                self.assertEqual(metadata["depth"], depth)
                self.assertEqual(metadata["preset"], "maxdec" if maxdec else "default")

    def test_cutoff_preserves_input_samples_and_pads_with_silence(self):
        with tempfile.TemporaryDirectory() as temp:
            src, dst = Path(temp) / "src.wav", Path(temp) / "dst.wav"
            original = b"\xaa\xbb\xcc\xdd\xee\xff"
            with wave.open(str(src), "wb") as file:
                file.setparams((1, 2, 12000, 0, "NONE", "not compressed"))
                file.writeframes(original)
            prepare_wav(src, dst, 2, 5)
            with wave.open(str(dst), "rb") as file:
                self.assertEqual(file.getnframes(), 5)
                self.assertEqual(file.readframes(5), original[:4] + b"\0" * 6)
            prepare_wav(src, dst, 4, 5)
            with wave.open(str(dst), "rb") as file:
                self.assertEqual(file.readframes(5), original + b"\0" * 4)

    def test_jtdx_markers_keep_empty_slots_and_ap_annotation_out_of_text(self):
        output = (
            f"004501 -23 -0.4 1235 ~  {'<K1ABC/P> KD0TST R-13':26} a2\n"
            "<DecodeFinished> 1 1 <rxs> 0.125\n"
            "<DecodeFinished> 0 0 <rxs> 0.014\n"
        )
        first, second = "260827_004501", "260827_004516"
        slots = parse_jtdx(output, (first, second), "FT8")
        self.assertEqual(slots[first], Slot(125, [Decode(1235, -23, "<K1ABC/P> KD0TST R-13")]))
        self.assertEqual(slots[second], Slot(14, []))
        with self.assertRaisesRegex(ValueError, "unexpected jtdxjt9 UTC"):
            parse_jtdx(output, (second, first), "FT8")
        with self.assertRaisesRegex(ValueError, "finished 2 of 3"):
            parse_jtdx(output, (first, second, "260827_004531"), "FT8")
        with self.assertRaisesRegex(ValueError, "background phase"):
            parse_jtdx(output + "<BackgroundFinished>\n", (first, second), "FT8")
        with self.assertRaisesRegex(ValueError, "mode marker"):
            parse_jtdx(output, (first, second), "FT4")

    def test_tsv_round_trip_preserves_duplicates_and_absent_time(self):
        slots = {"a": Slot(None, [Decode(1300, -19, "CQ KD0TST DM79")] * 2), "b": Slot(15)}
        buffer = io.StringIO()
        write_tsv(buffer, slots)
        self.assertEqual(read_tsv(buffer.getvalue(), slots), slots)
        with self.assertRaisesRegex(ValueError, "incomplete replay"):
            read_tsv("T\ta\t12.0\t1\n", ("a",))
        with self.assertRaisesRegex(ValueError, "missed 1 slots"):
            read_tsv(buffer.getvalue(), ("c",))

    def test_pair_exact_first_and_one_to_one(self):
        refs = [Decode(1000, -25, "CQ <K1ABC/P> DM79"), Decode(1003, -20, "CQ <K1ABC> FN42")]
        rows = [Decode(1000, -17, "CQ <...> DM79"), Decode(1004, -23, "CQ <K1ABC/P> DM79"),
                Decode(1003, -14, "CQ <KD0TST> FN42")]
        self.assertEqual(pair(rows, refs, 5), {1: 0})

    def test_extra_signals_cannot_offset_missed_reference_messages(self):
        refs = {"a": Slot(1, [Decode(1200, -22, "A"), Decode(1300, -20, "B")])}
        rows = {"a": Slot(1, [Decode(1205, -21, "A"), Decode(1306, -18, "B"),
                              Decode(1400, -21, "C")])}
        missed = []
        result = pair_summary(rows, refs, ["a"], 5, missed)
        self.assertEqual(missed, [("a", 1300, -20, "B")])
        self.assertEqual(result["reference_coverage"], 0.5)
        with self.assertRaisesRegex(ValueError, "1 WSJT-X"):
            require_complete(result)
        require_complete(pair_summary(rows, refs, ["a"], 8))
        empty = pair_summary(rows, {"a": Slot(1)}, ["a"], 5)
        self.assertIsNone(empty["reference_coverage"])
        with self.assertRaisesRegex(ValueError, "no in-band"):
            require_complete(empty)

    def test_snr_counts_use_paired_reference_and_common_band(self):
        candidate = {"a": Slot(21, [Decode(100, 0, "A"), Decode(3101, -20, "B")])}
        reference = {"a": Slot(18, [Decode(105, -25, "A"), Decode(3101, 0, "B"),
                                    Decode(150, -20, "C")])}
        summary = pair_summary(candidate, reference, ("a",), 5)
        self.assertEqual(summary["candidate_only"], 0)
        self.assertEqual(summary["reference_only"], 1)
        self.assertEqual(summary["reference_snr_bins"]["<= -25"], {"matched": 1, "rows": 1})
        self.assertEqual(summary["reference_snr_bins"]["-24 to -20"], {"matched": 0, "rows": 1})


if __name__ == "__main__":
    unittest.main()
