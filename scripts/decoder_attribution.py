#!/usr/bin/env python3
"""Attribute each reference decode that Native missed to the first stage that lost it.

The ignored Rust test crates/ftx/tests/decoder_attribution.rs replays the recordings with
a candidate trace and probes every reference message (see Sources/FTX/qs_diag.h). This
script pairs Native with each reference as decoder_compare.py does, then classifies
every miss:

  unencodable              the reference text cannot be encoded (e.g. <...>)
  decoded off frequency    Native reported the message outside the pairing tolerance
  not confirmed in audio   the known-message probe found little energy on its tones
  rejected by checks       a candidate decoded it, but the message checks rejected it
  no candidate             no candidate within the demodulator's capture range
  another message there    a nearby candidate decoded a different message
  sync check failed        candidates were nearby, but none passed the Costas check
  decode failed            synchronized, every attempted decode failed

and adds what the demodulator does when started from the probe's alignment on the
original audio ("oracle"). Where it synchronizes there, the soft bits are compared with
the message's true codeword: wrong-sign bits, the information they carry at the
decoder's scale and at the best scale, and whether LDPC then decodes. Misses that
synchronize but do not decode are compared with decoded references. The raw replay and
--details name real stations: keep them private. The printed summary contains counts only.
"""

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import decoder_compare as dc  # noqa: E402

REPO = dc.REPO
METHODS = {0: "none", 1: "ldpc", 2: "waterfall", 3: "retry", 4: "osd", 5: "ap",
           6: "recover", 7: "coherent", 8: "drift", 9: "sync"}
STAGE_SYNC, STAGE_DECODE, STAGE_DECODED = 1, 2, 3
# How far the demodulator searches from a candidate: probe start minus candidate start
# (seconds) and frequency (Hz). qs_ft8demod_prepare: ±60 ms then ±20 ms, ±2.5 Hz.
# qs_ft4demod_prepare: -0.25 to +0.15 s, ±6 Hz.
CAPTURE = {"FT8": (-0.08, 0.08, 2.75), "FT4": (-0.25, 0.15, 6.0)}
# qs_track.c searches 28 samples either side at 32 samples per FT4 symbol.
FT4_SYNC_PASS = 3
FT4_SYNC_CAPTURE = (-0.042, 0.042, 9 / (32 * 0.048))
# Near-duplicate candidates: within this of a decoded candidate in the same pass.
DUPLICATE = {"FT8": (0.16, 6.25), "FT4": (0.096, 20.8)}
CATEGORIES = ("unencodable", "decoded off frequency", "not confirmed in audio", "rejected by checks",
              "no candidate", "another message there", "sync check failed", "decode failed")


@dataclass
class Candidate:
    pass_: int
    kind: int
    rank: int
    score: int
    freq: float
    start: float
    stage: int
    method: int
    gated: int
    output: int
    rejected: int
    text: str


@dataclass
class Probe:
    encoded: bool
    freq: float
    start: float
    sync_contrast: float
    data_contrast: float
    sync_ok: bool
    level: int
    same: bool


@dataclass
class SoftMetric:
    hard_errors: int
    block_errors: tuple
    info: float
    best_scale: float
    best_info: float
    rescaled_decodes: bool


@dataclass
class SoftBits:
    freq: float
    start: float
    metrics: list  # SoftMetric or None, in SOFT_METRICS order
    forced: object = None  # FT4: Forced at the probe's exact alignment


@dataclass
class Forced:
    level: int  # the method that decodes there, 0 none
    info: list
    best_info: list


SOFT_METRICS = ("single", "two", "three/four", "normalized", "mean")


def parse_forced(field):
    if field == "-":
        return None
    level, *pairs = field.split(",")
    info = [tuple(float(x) for x in pair.split("/")) for pair in pairs]
    return Forced(int(level), [a for a, _ in info], [b for _, b in info])


@dataclass
class Replay:
    ms: float
    native: list
    candidates: list
    probes: dict
    soft: dict = None


def parse_soft_metric(field):
    if field == "-":
        return None
    v = field.split(",")
    return SoftMetric(int(v[0]), tuple(int(x) for x in v[1:4]), float(v[4]), float(v[5]), float(v[6]),
                      v[7] == "1")


def parse_raw(text):
    info, slots = None, {}
    for line in text.splitlines():
        f = line.split("\t")
        if f[0] == "I":
            info = {"mode": f[1], "cutoff": int(f[2]), "depth": int(f[3])}
            if len(f) > 4:
                info["native_cq_ap"] = f[4] == "1"
        elif f[0] == "T":
            slots[f[1]] = Replay(float(f[2]), [], [], {}, {})
        elif f[0] == "N":
            slots[f[1]].native.append((dc.Decode(int(f[2]), int(f[3]), " ".join(f[5].split())), int(f[4])))
        elif f[0] == "C":
            n = [int(x) for x in f[2:6]]
            slots[f[1]].candidates.append(Candidate(
                *n, float(f[6]), float(f[7]), *[int(x) for x in f[8:13]], " ".join(f[13].split())))
        elif f[0] == "P":
            slots[f[1]].probes[(int(f[2]), " ".join(f[11].split()))] = Probe(
                f[3] == "1", float(f[4]), float(f[5]), float(f[6]), float(f[7]), f[8] == "1", int(f[9]),
                f[10] == "1")
        elif f[0] == "S":
            forced = parse_forced(f[10]) if len(f) > 11 else None
            slots[f[1]].soft[(int(f[2]), " ".join(f[-1].split()))] = SoftBits(
                float(f[3]), float(f[4]), [parse_soft_metric(x) for x in f[5:10]], forced)
    if not info or not slots:
        raise ValueError("no attribution replay in the raw output")
    return info, slots


def tsv_names(text):
    return [line.split("\t")[1] for line in text.splitlines() if line.startswith("T\t")]


def jtdx_annotations(log_text, tsv_text):
    """JTDX's trailing annotation per archived row ('' for none), aligned with the TSV rows."""
    names = tsv_names(tsv_text)
    rows = dc.read_tsv(tsv_text, names)
    found, current = [], []
    for raw in log_text.splitlines():
        line = raw.strip()
        if line.startswith("<DecodeFinished>"):
            found.append(current)
            current = []
        elif match := dc.JTDX_LINE.match(line):
            body = match[5]
            flags = body[26:].split()
            current.append((int(match[3]), int(match[2]), flags[-1] if flags else ""))
    tags = {}
    for name, slot_rows in zip(names, found):
        expected = [(r.hz, r.snr) for r in rows[name].rows]
        if [(hz, snr) for hz, snr, _ in slot_rows] == expected:
            tags[name] = [tag for _, _, tag in slot_rows]
    return tags


def snr_band(snr):
    return "weak" if snr <= -20 else "other"


def oracle(probe):
    if not probe or not probe.encoded:
        return "n/a"
    if probe.level and probe.same:
        return "decodes:" + METHODS.get(probe.level, str(probe.level))
    if probe.level:
        return "other message"
    return "syncs only" if probe.sync_ok else "fails"


def in_capture_range(mode, candidate, probe):
    early, late, df = FT4_SYNC_CAPTURE if candidate.kind == FT4_SYNC_PASS else CAPTURE[mode]
    return (abs(candidate.freq - probe.freq) <= df
            and candidate.start + early <= probe.start <= candidate.start + late)


def classify(mode, target, replay, min_contrast):
    """(category, oracle, detail) for one missed reference row."""
    probe = replay.probes[(target.hz, target.message)]
    if not probe.encoded:
        return "unencodable", "n/a", {}
    if any(dc.same_message(row.message, target.message) for row, _ in replay.native):
        return "decoded off frequency", oracle(probe), {}
    if probe.data_contrast < min_contrast:
        return "not confirmed in audio", oracle(probe), {}
    window = [c for c in replay.candidates if in_capture_range(mode, c, probe)]
    detail = {"candidates": len(window),
              "gated": any(c.gated for c in window if c.stage >= STAGE_DECODE),
              "best_rank": min((c.rank for c in window), default=None)}
    if any(c.rejected and dc.same_message(c.text, target.message) for c in window):
        return "rejected by checks", oracle(probe), detail
    if not window:
        return "no candidate", oracle(probe), detail
    if any(c.stage == STAGE_DECODED and not dc.same_message(c.text, target.message) for c in window):
        return "another message there", oracle(probe), detail
    if max(c.stage for c in window) <= STAGE_SYNC:
        return "sync check failed", oracle(probe), detail
    return "decode failed", oracle(probe), detail


def percentiles(values, points=(5, 25, 50)):
    if len(values) < 2:
        return {}
    cuts = statistics.quantiles(values, n=100, method="inclusive")
    return {f"p{p}": round(cuts[p - 1], 2) for p in points}


def median(values):
    return round(statistics.median(values), 3) if values else None


def soft_summary(mode, rows):
    """Soft-bit quality for (probe, soft bits) pairs, per metric and for the best metric."""
    if not rows:
        return {"count": 0}
    out = {"count": len(rows)}
    for m, name in enumerate(SOFT_METRICS):
        metrics = [soft.metrics[m] for _, soft in rows if soft.metrics[m]]
        if not metrics:
            continue
        out[name] = {
            "hard_errors": median([x.hard_errors for x in metrics]),
            "info": median([x.info for x in metrics]),
            "best_info": median([x.best_info for x in metrics]),
            "best_scale": median([x.best_scale for x in metrics]),
            "rescaled_decodes": round(sum(x.rescaled_decodes for x in metrics) / len(metrics), 3),
        }
    best = [max((x for x in soft.metrics if x), key=lambda x: x.best_info) for _, soft in rows]
    out["best_metric"] = {
        "best_info": percentiles([x.best_info for x in best], (5, 25, 50, 75)),
        "hard_errors": percentiles([x.hard_errors for x in best], (25, 50, 75)),
        # The code rate is 91/174 = 0.52 bits per bit; OSD and retries reach a little below.
        "at_least": {t: round(sum(x.best_info >= t for x in best) / len(rows), 3) for t in (0.4, 0.45, 0.5)},
    }
    out["any_rescaled_decodes"] = round(
        sum(any(x and x.rescaled_decodes for x in soft.metrics) for _, soft in rows) / len(rows), 3)
    # Uneven blocks point to fading or a partial signal, a large offset to a sync error.
    uneven = 0
    for _, soft in rows:
        single = soft.metrics[0]
        blocks = [b for b in single.block_errors[:3 if mode == "FT4" else 2]]
        if single.hard_errors >= 10 and max(blocks) >= 2 * min(blocks) + 5:
            uneven += 1
    out["uneven_blocks"] = round(uneven / len(rows), 3)
    forced = [soft.forced for _, soft in rows if soft.forced]
    if forced:
        # What the demodulator does from the probe's alignment instead of its own sync.
        methods = Counter(METHODS.get(x.level, str(x.level)) for x in forced if x.level)
        own = [max(x.best_info for x in soft.metrics if x) for _, soft in rows if soft.forced]
        at_probe = [max(x.best_info) for x in forced]
        out["forced"] = {
            "decodes": round(sum(x.level > 0 for x in forced) / len(forced), 3),
            "methods": dict(methods.most_common()),
            "best_info_own_sync": median(own),
            "best_info_at_probe": median(at_probe),
            "gains_over_0.05": round(sum(b - a > 0.05 for a, b in zip(own, at_probe)) / len(forced), 3),
        }
    shift_hz = [abs(soft.freq - probe.freq) for probe, soft in rows]
    shift_s = [abs(soft.start - probe.start) for probe, soft in rows]
    symbol = 0.16 if mode == "FT8" else 0.048
    out["sync_offset"] = {"median_hz": median(shift_hz), "median_s": median(shift_s),
                          "over_1hz": round(sum(x > 1 for x in shift_hz) / len(rows), 3),
                          "over_eighth_symbol": round(sum(x > symbol / 8 for x in shift_s) / len(rows), 3)}
    return out


def candidate_summary(mode, slots):
    per_kind, duplicates, decoded_repeats = Counter(), 0, 0
    first_pass = 0
    t_near, f_near = DUPLICATE[mode]
    for replay in slots.values():
        by_pass = defaultdict(list)
        for c in replay.candidates:
            per_kind[c.kind] += 1
            by_pass[c.pass_].append(c)
        zero = by_pass.get(0, [])
        first_pass += len(zero)
        decoded = [c for c in zero if c.output == 1]
        for c in zero:
            if c.output == 2:
                decoded_repeats += 1
            if c.output != 1 and any(abs(c.freq - d.freq) <= f_near and abs(c.start - d.start) <= t_near
                                     for d in decoded):
                duplicates += 1
    n = len(slots)
    return {
        "slots": n,
        "candidates_per_slot": round(sum(per_kind.values()) / n, 1),
        "by_pass_kind": {k: v for k, v in sorted(per_kind.items())},
        "first_pass_per_slot": round(first_pass / n, 1),
        "first_pass_near_a_decode": duplicates,
        "first_pass_near_a_decode_share": round(duplicates / first_pass, 3) if first_pass else None,
        "first_pass_repeat_decodes": decoded_repeats,
    }


def attribute(mode, slots, label, ref_text, tags, min_contrast, details):
    tolerance = dc.TIMING[mode][2]
    names = [n for n in tsv_names(ref_text) if n in slots]
    if not names:
        raise ValueError(f"{label} has no recordings in common with this replay")
    refs = dc.read_tsv(ref_text, names)
    totals, categories, by_tag = Counter(), Counter(), Counter()
    oracles = Counter()
    gated = Counter()
    contrast = {"hit": [], "miss": []}
    soft_rows = {"decoded": [], "undecodable": []}
    for name in names:
        replay = slots[name]
        indexed = [(i, r) for i, r in enumerate(refs[name].rows) if dc.LOW_HZ <= r.hz <= dc.HIGH_HZ]
        target = [r for _, r in indexed]
        native = dc.eligible([row for row, _ in replay.native])
        hits = dc.pair(target, native, tolerance)
        slot_tags = tags.get(name)
        for k, (index, row) in enumerate(indexed):
            band = snr_band(row.snr)
            tag = (slot_tags[index] or "none") if slot_tags else None
            totals[("eligible", band)] += 1
            probe = replay.probes.get((row.hz, row.message))
            if probe is None:
                raise ValueError(f"{label} missing probe for {name} row {index + 1}. "
                                 "Rerun without --reuse with all reference files.")
            if k in hits:
                totals[("hit", band)] += 1
                if probe.encoded:
                    contrast["hit"].append(probe.data_contrast)
                    soft = replay.soft.get((row.hz, row.message))
                    if soft and probe.level and probe.same:
                        soft_rows["decoded"].append((probe, soft))
                if tag:
                    by_tag[(tag, band, "hit")] += 1
                continue
            category, verdict, detail = classify(mode, row, replay, min_contrast)
            categories[(category, band)] += 1
            oracles[(category, verdict)] += 1
            if detail.get("gated"):
                gated[category] += 1
            if probe.encoded:
                contrast["miss"].append(probe.data_contrast)
                soft = replay.soft.get((row.hz, row.message))
                if soft and verdict == "syncs only" and category != "not confirmed in audio":
                    soft_rows["undecodable"].append((probe, soft))
            if tag:
                by_tag[(tag, band, category)] += 1
            if details is not None:
                details.append([label, name, row.hz, row.snr, tag or "", category, verdict,
                                detail.get("candidates", ""), detail.get("best_rank", ""),
                                int(bool(detail.get("gated"))),
                                f"{probe.data_contrast:.2f}" if probe.encoded else "",
                                row.message])
    bands = ("weak", "other")
    result = {
        "eligible": {b: totals[("eligible", b)] for b in bands},
        "hits": {b: totals[("hit", b)] for b in bands},
        "misses": {c: {b: categories[(c, b)] for b in bands} for c in CATEGORIES},
        "oracle": {c: {v: n for (cc, v), n in sorted(oracles.items()) if cc == c} for c in CATEGORIES},
        "gated_misses": dict(gated),
        "data_contrast": {k: percentiles(v) for k, v in contrast.items()},
        "soft_bits": {k: soft_summary(mode, v) for k, v in soft_rows.items()},
    }
    if by_tag:
        result["by_jtdx_annotation"] = {
            tag: {band: {outcome: n for (t, b, outcome), n in sorted(by_tag.items()) if t == tag and b == band}
                  for band in bands}
            for tag in sorted({t for t, _, _ in by_tag})}
    return result


def print_summary(mode, info, candidates, results):
    share = candidates["first_pass_near_a_decode_share"]
    near = "n/a" if share is None else f"{share:.1%}"
    print(f"\n{mode} Native depth {info['depth']}, {candidates['slots']} recordings")
    print(f"  candidates per slot {candidates['candidates_per_slot']}, first pass "
          f"{candidates['first_pass_per_slot']}; first-pass candidates near a decoded signal "
          f"{near}, repeat decodes {candidates['first_pass_repeat_decodes']}")
    for label, r in results.items():
        eligible = sum(r["eligible"].values())
        hits = sum(r["hits"].values())
        print(f"\n  vs {label}: {hits} / {eligible} matched "
              f"(weak {r['hits']['weak']} / {r['eligible']['weak']})")
        print(f"    {'miss category':<24}{'all':>6}{'weak':>6}  oracle from the probe's alignment")
        for category in CATEGORIES:
            counts = r["misses"][category]
            total = counts["weak"] + counts["other"]
            if not total:
                continue
            verdicts = ", ".join(f"{v} {n}" for v, n in sorted(r["oracle"][category].items(), key=lambda x: -x[1]))
            print(f"    {category:<24}{total:>6}{counts['weak']:>6}  {verdicts}")
        if r["gated_misses"]:
            print(f"    misses with a budget- or score-gated candidate: {r['gated_misses']}")
        print(f"    probe data contrast: hits {r['data_contrast'].get('hit')}, misses {r['data_contrast'].get('miss')}")
        print_soft(r["soft_bits"])
        if "by_jtdx_annotation" in r:
            for tag, bands in r["by_jtdx_annotation"].items():
                weak = bands["weak"]
                matched = weak.get("hit", 0)
                total = sum(weak.values())
                if total:
                    print(f"    JTDX '{tag}' weak rows: {matched} / {total} matched")


def print_soft(soft):
    decoded, missed = soft["decoded"], soft["undecodable"]
    if not missed.get("count"):
        return
    print(f"    soft bits vs the true codeword: {decoded['count']} decoded references, "
          f"{missed['count']} misses that synchronize but do not decode")
    print(f"      {'metric':<12}{'errors':>14}{'info':>14}{'best info':>14}{'best scale':>14}{'LDPC rescaled':>16}")
    for name in SOFT_METRICS:
        if name not in missed:
            continue
        a, b = decoded.get(name, {}), missed[name]
        pair = lambda k: f"{a.get(k)}/{b.get(k)}"
        print(f"      {name:<12}{pair('hard_errors'):>14}{pair('info'):>14}{pair('best_info'):>14}"
              f"{pair('best_scale'):>14}{pair('rescaled_decodes'):>16}")
    print(f"      best metric information, decoded {decoded.get('best_metric', {}).get('best_info')}")
    print(f"      best metric information, misses  {missed['best_metric']['best_info']}")
    print(f"      share with best information at least 0.40/0.45/0.50: decoded "
          f"{decoded.get('best_metric', {}).get('at_least')}, misses {missed['best_metric']['at_least']}")
    print(f"      misses LDPC decodes at the best scale with any metric: {missed['any_rescaled_decodes']:.1%}; "
          f"uneven blocks {missed['uneven_blocks']:.1%} (decoded {decoded.get('uneven_blocks')}); "
          f"sync offset {missed['sync_offset']} (decoded {decoded.get('sync_offset')})")
    if "forced" in missed:
        print(f"      from the probe's exact alignment, no sync search: misses {missed['forced']}")
        print(f"                                                     decoded {decoded.get('forced')}")


def run_replay(args, raw):
    refs = [str(p.resolve()) for p in (args.wsjtx_tsv, args.jtdx_tsv) if p]
    env = dict(os.environ, QSOSTUDIO_ATTRIB_MODE=args.mode, QSOSTUDIO_ATTRIB_DEPTH=str(args.depth),
               QSOSTUDIO_ATTRIB_WAVS=str(args.wavs.resolve()), QSOSTUDIO_ATTRIB_OUT=str(raw.resolve()),
               QSOSTUDIO_ATTRIB_REFS=os.pathsep.join(refs))
    if args.limit:
        env["QSOSTUDIO_ATTRIB_LIMIT"] = str(args.limit)
    command = [args.cargo, "test", "--release", "-p", "qso-ftx", "--test", "decoder_attribution",
               "--", "--ignored", "--nocapture"]
    proc = subprocess.run(command, cwd=REPO, env=env, text=True, capture_output=True, timeout=args.timeout)
    if proc.returncode:
        raise SystemExit(f"attribution replay failed\n{proc.stdout[-2000:]}\n{proc.stderr[-2000:]}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mode", choices=("FT8", "FT4"), required=True)
    parser.add_argument("--wavs", type=Path, help="recordings; required unless --reuse")
    parser.add_argument("--wsjtx-tsv", type=Path)
    parser.add_argument("--jtdx-tsv", type=Path)
    parser.add_argument("--jtdx-log", type=Path, help="raw jtdxjt9 output, for its annotations")
    parser.add_argument("--depth", type=int, default=3, choices=(1, 2, 3))
    parser.add_argument("--raw", type=Path, required=True, help="replay output (private)")
    parser.add_argument("--reuse", action="store_true", help="analyze an existing --raw file")
    parser.add_argument("--summary", type=Path, help="write the counts as JSON")
    parser.add_argument("--details", type=Path, help="per-miss TSV (private: names stations)")
    parser.add_argument("--min-contrast", type=float, default=2.0,
                        help="probe data contrast below which a reference is unconfirmed (noise is about 1)")
    parser.add_argument("--limit", type=int)
    parser.add_argument("--cargo", default="cargo")
    parser.add_argument("--timeout", type=float, default=3600)
    args = parser.parse_args(argv)
    if not (args.wsjtx_tsv or args.jtdx_tsv):
        parser.error("give --wsjtx-tsv, --jtdx-tsv or both")
    if not args.reuse:
        if not args.wavs:
            parser.error("--wavs is required without --reuse")
        args.raw.parent.mkdir(parents=True, exist_ok=True)
        run_replay(args, args.raw)
    info, slots = parse_raw(args.raw.read_text(encoding="utf-8"))
    if info["mode"] != args.mode:
        raise SystemExit(f"{args.raw} is a {info['mode']} replay")

    details = [] if args.details else None
    results = {}
    for label, path in (("WSJT-X", args.wsjtx_tsv), ("JTDX", args.jtdx_tsv)):
        if not path:
            continue
        text = path.read_text(encoding="utf-8-sig")
        tags = {}
        if label == "JTDX" and args.jtdx_log:
            tags = jtdx_annotations(args.jtdx_log.read_text(encoding="utf-8", errors="replace"), text)
        results[label] = attribute(args.mode, slots, label, text, tags, args.min_contrast, details)
    candidates = candidate_summary(args.mode, slots)
    print_summary(args.mode, info, candidates, results)
    if args.summary:
        args.summary.write_text(json.dumps({"replay": info, "min_contrast": args.min_contrast,
                                            "candidates": candidates, "references": results}, indent=2),
                                encoding="utf-8")
    if details is not None:
        with args.details.open("w", encoding="utf-8", newline="") as out:
            out.write("reference\trecording\thz\tsnr\tannotation\tcategory\toracle\tcandidates\tbest_rank"
                      "\tgated\tdata_contrast\tmessage\n")
            for row in details:
                out.write("\t".join(str(x) for x in row) + "\n")


if __name__ == "__main__":
    main()
