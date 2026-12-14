"""Deterministic miss-attribution fixtures, independent of recordings and decoders."""

import unittest
from contextlib import redirect_stdout
from io import StringIO

from decoder_attribution import (
    attribute, candidate_summary, classify, jtdx_annotations, parse_raw, print_summary, soft_summary,
)

CQ, REPORT = "CQ KD0TST DM79", "KD0TST K1ABC -15"


def raw(candidates, probes, native=()):
    lines = ["I\tFT8\t166800\t3", "T\t260101_000000\t12.5\t0\t0"]
    lines += [f"N\t260101_000000\t{hz}\t-10\t0\t{text}" for hz, text in native]
    lines += ["C\t260101_000000\t" + "\t".join(str(x) for x in c) for c in candidates]
    lines += ["P\t260101_000000\t" + "\t".join(str(x) for x in p) for p in probes]
    return "\n".join(lines)


def candidate(freq, start, stage, rejected=0, text=""):
    # pass kind rank score freq start stage method gated output rejected text
    return (0, 0, 5, 9, freq, start, stage, 0, 0, 0, rejected, text)


def probe(hz, text, contrast=6.0, level=0, same=0, encoded=1):
    # hz encoded freq start sync data sync_ok level same message
    return (hz, encoded, hz + 0.5, 0.62, 5.0, contrast, 1, level, same, text)


class AttributionTests(unittest.TestCase):
    def test_ft4_sync_retry_has_a_narrower_time_search(self):
        retry = (2, 3, *candidate(1000, 0.72, 2)[2:])
        _, slots = parse_raw(raw([candidate(1000, 0.72, 1), retry], [probe(1000, CQ)]))
        refs = f"T\t260101_000000\t0\t1\nR\t260101_000000\t1000\t-21\t{CQ}\n"
        result = attribute("FT4", slots, "ref", refs, {}, 2.0, None)
        self.assertEqual(result["misses"]["sync check failed"]["weak"], 1)

    def test_no_candidates_still_prints_the_miss_summary(self):
        info, slots = parse_raw(raw([], [probe(1000, CQ)]))
        refs = f"T\t260101_000000\t0\t1\nR\t260101_000000\t1000\t-21\t{CQ}\n"
        result = attribute("FT8", slots, "ref", refs, {}, 2.0, None)
        with redirect_stdout(StringIO()) as output:
            print_summary("FT8", info, candidate_summary("FT8", slots), {"ref": result})
        self.assertIn("no candidate", output.getvalue())

    def test_missing_probe_is_not_an_unencodable_message(self):
        _, slots = parse_raw(raw([], [probe(1000, CQ)]))
        refs = f"T\t260101_000000\t0\t1\nR\t260101_000000\t1500\t-21\t{REPORT}\n"
        with self.assertRaisesRegex(ValueError, "missing probe"):
            attribute("FT8", slots, "ref", refs, {}, 2.0, None)

    def classify_one(self, candidates, probes, native=(), target_hz=1000, text=CQ):
        _, slots = parse_raw(raw(candidates, probes, native))
        target = type("Row", (), {"hz": target_hz, "snr": -21, "message": text})
        return classify("FT8", target, slots["260101_000000"], 2.0)

    def test_categories_follow_the_first_stage_that_lost_the_message(self):
        here = probe(1000, CQ)
        cases = [
            ([], [probe(1000, CQ, encoded=0)], (), "unencodable"),
            ([], [here], [(1300, CQ)], "decoded off frequency"),
            ([], [probe(1000, CQ, contrast=1.3)], (), "not confirmed in audio"),
            ([candidate(1001, 0.6, 2, rejected=1, text=CQ)], [here], (), "rejected by checks"),
            ([candidate(1010, 0.6, 2)], [here], (), "no candidate"),
            ([candidate(1000, 0.9, 2)], [here], (), "no candidate"),
            ([candidate(1001, 0.6, 3, text=REPORT)], [here], (), "another message there"),
            ([candidate(1001, 0.6, 1)], [here], (), "sync check failed"),
            ([candidate(1001, 0.6, 1), candidate(1000, 0.65, 2)], [here], (), "decode failed"),
        ]
        for candidates, probes, native, expected in cases:
            with self.subTest(expected=expected, candidates=candidates):
                self.assertEqual(self.classify_one(candidates, probes, native)[0], expected)

    def test_oracle_reports_what_the_ideal_alignment_decodes(self):
        decode = self.classify_one([candidate(1001, 0.6, 2)], [probe(1000, CQ, level=6, same=1)])
        self.assertEqual(decode[:2], ("decode failed", "decodes:recover"))
        other = self.classify_one([candidate(1001, 0.6, 2)], [probe(1000, CQ, level=1, same=0)])
        self.assertEqual(other[1], "other message")

    def test_hits_pair_within_tolerance_and_misses_are_counted_by_band(self):
        text = raw([candidate(1001, 0.6, 1)], [probe(1000, CQ), probe(1500, REPORT)], native=[(1502, REPORT)])
        _, slots = parse_raw(text)
        refs = "T\t260101_000000\t0\t3\nR\t260101_000000\t1000\t-21\tCQ KD0TST  DM79\n" \
               "R\t260101_000000\t1500\t-8\tKD0TST K1ABC -15\nR\t260101_000000\t50\t-3\tCQ K1ABC FN42\n"
        result = attribute("FT8", slots, "ref", refs, {}, 2.0, None)
        self.assertEqual(result["eligible"], {"weak": 1, "other": 1})
        self.assertEqual(result["hits"], {"weak": 0, "other": 1})
        self.assertEqual(result["misses"]["sync check failed"], {"weak": 1, "other": 0})

    def test_soft_bits_parse_and_summarize_against_the_true_codeword(self):
        good = "10,4,6,0,0.6000,1.50,0.6500,1"
        bad = "40,10,30,0,0.1000,0.80,0.1500,0"
        text = raw([], [probe(1000, CQ)]) + f"\nS\t260101_000000\t1000\t1000.6\t0.6300\t{good}\t{bad}\t{bad}\t-\t{bad}\t{CQ}"
        _, slots = parse_raw(text)
        replay = slots["260101_000000"]
        soft = replay.soft[(1000, CQ)]
        self.assertIsNone(soft.metrics[3])
        self.assertEqual((soft.metrics[0].hard_errors, soft.metrics[0].block_errors), (10, (4, 6, 0)))
        summary = soft_summary("FT8", [(replay.probes[(1000, CQ)], soft)])
        self.assertEqual(summary["count"], 1)
        self.assertEqual(summary["single"]["rescaled_decodes"], 1.0)
        self.assertEqual(summary["any_rescaled_decodes"], 1.0)
        self.assertEqual(summary["uneven_blocks"], 0.0)
        self.assertNotIn("normalized", summary)

    def test_jtdx_annotations_align_with_archived_rows_or_are_dropped(self):
        tsv = "T\t260101_000000\t0\t2\nR\t260101_000000\t1000\t-21\tCQ KD0TST DM79\n" \
              "R\t260101_000000\t1500\t-8\tKD0TST K1ABC -15\n"
        log = ("000000 -21  0.3 1000 ~ CQ KD0TST DM79              ^\n"
               "000000  -8  0.2 1500 ~ KD0TST K1ABC -15\n<DecodeFinished>\n")
        self.assertEqual(jtdx_annotations(log, tsv), {"260101_000000": ["^", ""]})
        shifted = log.replace(" 1500 ", " 1501 ")
        self.assertEqual(jtdx_annotations(shifted, tsv), {})


if __name__ == "__main__":
    unittest.main()
