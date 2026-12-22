#!/usr/bin/env python3
"""Compare decoder replay on the on-air FT8 and FT4 WAV suites."""

import argparse
import csv
import hashlib
import itertools
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import wave
from dataclasses import dataclass, field


SAMPLE_RATE = 12_000
TIMING = {"FT8": (166_800, 180_000, 5), "FT4": (79_200, 90_000, 8)}
LOW_HZ, HIGH_HZ = 100, 3100
SNR_BINS = ("<= -25", "-24 to -20", "-19 to -15", "-14 to -10", ">= -9")
REPO = Path(__file__).resolve().parents[1]
# Suite baseline file-mode flags and the non-pipeline maxdec/default recipes.
# Reference implementation: jtdxbench.py from the JTDX CE benchmark suite.
PRESET = {"FT8": ("maxdec", ["-C", "5", "-E", "2", "-M", "1"]),
          "FT4": ("default", [])}
JTDX_LINE = re.compile(
    r"^\s*(\d{6})\s+(-?\d+)\s+[+-]?\d+\.\d+\s+(\d+)\s+([~:])\s+(.*)$"
)
JTDX_TIMING = re.compile(r"<rxs>\s*([0-9]+(?:\.[0-9]+)?)")
TIMESTAMP = re.compile(r"\d{6}_\d{6}$")


@dataclass(frozen=True)
class Decode:
    hz: int
    snr: int
    message: str


@dataclass
class Slot:
    ms: float | None
    rows: list[Decode] = field(default_factory=list)


def read_tsv(output, names):
    """Accept T/R rows from the replay test and compatible archived runs."""
    slots = {}
    expected_counts = {}
    for line in output.splitlines():
        fields = line.split("\t")
        if fields[0] == "T":
            _, name, ms, count = fields
            if name in slots:
                raise ValueError(f"duplicate replay slot {name}")
            elapsed = float(ms) if ms else None
            if elapsed is not None and (elapsed < 0 or not math.isfinite(elapsed)):
                raise ValueError(f"invalid replay timing for {name}: {ms}")
            slots[name] = Slot(elapsed)
            expected_counts[name] = int(count)
        elif fields[0] == "R":
            _, name, hz, snr, message = fields
            slots[name].rows.append(Decode(int(hz), int(snr), " ".join(message.split())))
    for name, slot in slots.items():
        if len(slot.rows) != expected_counts[name]:
            raise ValueError(f"incomplete replay for {name}: expected {expected_counts[name]} rows")
    missing = set(names) - slots.keys()
    if missing:
        raise ValueError(f"replay missed {len(missing)} slots including {min(missing)}")
    return {name: slots[name] for name in names}


def write_tsv(file, slots):
    for name, slot in slots.items():
        ms = "" if slot.ms is None else f"{slot.ms:.3f}"
        print("T", name, ms, len(slot.rows), sep="\t", file=file)
        for row in slot.rows:
            print("R", name, row.hz, row.snr, row.message, sep="\t", file=file)


def prepare_wav(src, dst, cutoff, full):
    with wave.open(str(src), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (1, 2, SAMPLE_RATE):
            raise ValueError(f"{src}: expected mono 16-bit 12 kHz PCM")
        expected = min(audio.getnframes(), cutoff) * 2
        pcm = audio.readframes(cutoff)
    if len(pcm) != expected:
        raise ValueError(f"{src}: truncated PCM data")
    with wave.open(str(dst), "wb") as audio:
        audio.setparams((1, 2, SAMPLE_RATE, 0, "NONE", "not compressed"))
        audio.writeframes(pcm.ljust(full * 2, b"\0"))


def run(command, cwd, env, timeout):
    started = time.perf_counter()
    proc = subprocess.run(command, cwd=cwd, env=env, timeout=timeout, check=False,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          encoding="utf-8", errors="replace")
    if proc.returncode:
        raise ValueError(f"{command[0]} exited with {proc.returncode}\n{proc.stdout[-2000:]}")
    return proc.stdout, round(time.perf_counter() - started, 3)


def parse_jtdx(output, names, mode):
    expected_marker = "~" if mode == "FT8" else ":"
    slots, rows = [], []
    for raw in output.splitlines():
        line = raw.strip()
        if line.startswith("<DecodeFinished>"):
            timing = JTDX_TIMING.search(line)
            slots.append(Slot(float(timing[1]) * 1000 if timing else None, rows))
            rows = []
        elif line.startswith("<BackgroundFinished>"):
            raise ValueError("unexpected background phase in non-pipeline preset")
        elif match := JTDX_LINE.match(line):
            stamp, snr, hz, marker, text = match.groups()
            if len(slots) >= len(names):
                raise ValueError("jtdxjt9 decoded rows after the last slot")
            name = names[len(slots)]
            expected = name[-6:] if TIMESTAMP.fullmatch(name) else "000000"
            if stamp != expected:
                raise ValueError(f"unexpected jtdxjt9 UTC {stamp} for {name}, expected {expected}")
            if marker != expected_marker:
                raise ValueError(f"unexpected {marker} mode marker for {mode}")
            message = " ".join(text[:26].split())
            # Decoder annotations such as an AP label or a quality marker can
            # follow the fixed-width message field.
            message = re.sub(r"\s+(?:[aq]\d+|[?!*]+)$", "", message)
            if message:
                rows.append(Decode(int(hz), int(snr), message))
    if rows or len(slots) != len(names):
        raise ValueError(f"jtdxjt9 finished {len(slots)} of {len(names)} slots\n{output[-2000:]}")
    return dict(zip(names, slots))


def run_jtdx(args, scratch, prepared):
    if args.jtdx_tsv:
        path = args.jtdx_tsv
        slots = read_tsv(path.read_text(encoding="utf-8-sig"), prepared)
        return slots, {"archive": str(path), "sha256": file_hash(path),
                       "timing": "archived jtdxjt9 RX phase markers"}, None
    preset, preset_flags = PRESET[args.mode] if args.jtdx_preset == "suite" else ("default", [])
    base = [str(args.jtdx), "-" + args.mode[-1], "-d", str(args.depth), "-j", str(args.threads),
            "-L", str(LOW_HZ), "-H", str(HIGH_HZ), "-a", ".", "-t", ".", "-r", "."]
    if args.mycall:
        base.extend(["-c", args.mycall, "-G", args.mygrid])
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("JTDX_")}
    env["JTDX_STOPHINT"] = "1"
    on_air = [name for name in prepared if TIMESTAMP.fullmatch(name)]
    groups = [[name] for name in prepared if name not in on_air]
    if on_air:
        groups.append(on_air)
    slots, logs, wall = {}, [], 0
    for index, names in enumerate(groups):
        # Keep each crowded period cold. Preserve hint history through the
        # consecutive on-air slots in one process.
        work = scratch / f"jtdx{index}"
        work.mkdir()
        files = [os.path.relpath(prepared[name], work) for name in names]
        command = base + preset_flags + files
        if os.name == "nt" and len(subprocess.list2cmdline(command)) >= 32_767:
            raise ValueError("too many WAVs for one Windows command line; use --limit")
        output, seconds = run(command, work, env, args.timeout)
        slots.update(parse_jtdx(output, names, args.mode))
        logs.append(output)
        wall += seconds
    metadata = {"preset": preset, "depth": args.depth, "threads": args.threads, "arguments": base[1:] + preset_flags,
                "executable": str(args.jtdx), "executable_sha256": file_hash(args.jtdx),
                "environment": {"JTDX_STOPHINT": "1"}, "processes": len(groups),
                "process_wall_s": round(wall, 3), "timing": "jtdxjt9 RX phase markers"}
    return slots, metadata, "\n".join(logs)


def run_replay(args, decoder, prepared):
    archived = args.qso_tsv if decoder == "qso" else args.wsjtx_tsv
    if archived:
        slots = read_tsv(archived.read_text(encoding="utf-8-sig"), prepared)
        return slots, {"archive": str(archived), "sha256": file_hash(archived),
                       "timing": "archived per-slot wall time"}, None
    names = {path.stem: original for original, path in prepared.items()}
    env = dict(os.environ, QSO_STUDIO_DATA=str(next(iter(prepared.values())).parent.parent / decoder),
               QSOSTUDIO_COMPARE_MODE=args.mode, QSOSTUDIO_COMPARE_DECODER=decoder,
               QSOSTUDIO_COMPARE_WAVS=str(next(iter(prepared.values())).parent),
               QSOSTUDIO_COMPARE_DEPTH=str(args.depth))
    if decoder == "wsjtx":
        env["QSO_STUDIO_JT9"] = str(args.wsjtx)
    command = [args.cargo, "test", "--release", "-p", "qso-ftx", "--test", "decoder_compare",
               "--", "--ignored", "--nocapture"]
    output, _ = run(command, REPO, env, args.timeout)
    cutoff = TIMING[args.mode][0]
    if f"I\t{args.mode}\t{cutoff}" not in output.splitlines():
        raise ValueError(f"{decoder} replay did not confirm the {cutoff}-sample cutoff")
    slots = read_tsv(output, names)
    metadata = {"depth": args.depth, "timing": "per-slot wall time"}
    if decoder == "wsjtx":
        metadata.update(executable=str(args.wsjtx), executable_sha256=file_hash(args.wsjtx))
    else:
        metadata["native_cq_ap"] = "Q\t1" in output.splitlines()
    return {names[name]: slot for name, slot in slots.items()}, metadata, output


def same_message(left, right):
    a, b = left.split(), right.split()
    return len(a) == len(b) and all(
        x == y or (x == "<...>" and y.startswith("<") and y.endswith(">"))
        or (y == "<...>" and x.startswith("<") and x.endswith(">"))
        for x, y in zip(a, b)
    )


def pair(rows, refs, tolerance):
    """Match as in ft8_replay: exact first, then unresolved callsign hashes."""
    matched = {}
    available = list(range(len(refs)))
    for exact in (True, False):
        for i, row in enumerate(rows):
            if i in matched:
                continue
            options = [
                index for index, j in enumerate(available)
                if abs(row.hz - refs[j].hz) <= tolerance
                and (row.message == refs[j].message if exact
                     else same_message(row.message, refs[j].message))
            ]
            if options:
                index = min(options, key=lambda k: abs(row.hz - refs[available[k]].hz))
                matched[i] = available[index]
                available[index] = available[-1]
                available.pop()
    return matched


def eligible(rows):
    return [row for row in rows if LOW_HZ <= row.hz <= HIGH_HZ]


def snr_bin(snr):
    return SNR_BINS[sum(snr > upper for upper in (-25, -20, -15, -10))]


def pair_summary(candidate, reference, names, tolerance, missing=None):
    summary = {"matched": 0, "candidate_rows": 0, "reference_rows": 0,
               "reference_snr_bins": {label: {"matched": 0, "rows": 0} for label in SNR_BINS}}
    for name in names:
        rows, refs = eligible(candidate[name].rows), eligible(reference[name].rows)
        matches = pair(rows, refs, tolerance)
        hits = set(matches.values())
        summary["candidate_rows"] += len(rows)
        summary["reference_rows"] += len(refs)
        summary["matched"] += len(matches)
        for i, row in enumerate(refs):
            counts = summary["reference_snr_bins"][snr_bin(row.snr)]
            counts["rows"] += 1
            counts["matched"] += i in hits
            if missing is not None and i not in hits:
                missing.append((name, row.hz, row.snr, row.message))
    summary["candidate_only"] = summary["candidate_rows"] - summary["matched"]
    summary["reference_only"] = summary["reference_rows"] - summary["matched"]
    summary["reference_coverage"] = (summary["matched"] / summary["reference_rows"]
                                     if summary["reference_rows"] else None)
    return summary


def require_complete(summary):
    if not summary["reference_rows"]:
        raise ValueError("no in-band WSJT-X results to compare")
    if summary["reference_only"]:
        raise ValueError(f"{summary['reference_only']} WSJT-X messages missed. See missing_wsjtx.tsv")


def engine_summary(slots, names):
    times = sorted(slots[name].ms for name in names if slots[name].ms is not None)
    return {"rows": sum(len(eligible(slots[name].rows)) for name in names),
            "timed_slots": len(times),
            "mean_ms": statistics.mean(times) if times else None,
            "median_ms": statistics.median(times) if times else None,
            "p95_ms": times[math.ceil(0.95 * len(times)) - 1] if times else None,
            "max_ms": times[-1] if times else None}


def score_manifest(wav, runs, mode, tolerance):
    manifest = wav.with_name(wav.stem.removesuffix("_16") + "_truth.tsv")
    with manifest.open(encoding="utf-8-sig", newline="") as file:
        records = csv.DictReader((line for line in file if not line.startswith("#")), delimiter="\t")
        refs = [Decode(round(float(row["freq" if mode == "FT8" else "ft4_hz"])),
                       0, " ".join(row[records.fieldnames[0]].split()))
                for row in records if row.get("status", "kept") == "kept"]
    refs = eligible(refs)
    scores = {}
    for key, slots in runs.items():
        rows = eligible(slots[wav.stem].rows)
        scores[key] = {"matched": len(pair(rows, refs, tolerance)), "rows": len(rows)}
    return {"reference_rows": len(refs),
            "reference_type": "synthetic truth" if mode == "FT4" else "corroborated reference",
            "decoders": scores}


def file_hash(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def locate_files(args):
    air = sorted((args.suite / (args.mode.lower() + "_onair_1h")).glob("*.wav"))
    air = [path for path in air if TIMESTAMP.fullmatch(path.stem)]
    if not air:
        raise ValueError(f"no dated {args.mode} WAVs in suite at {args.suite}")
    if args.limit:
        air = air[:args.limit]
    crowded = sorted((args.suite / "crowded_band").glob(args.mode.lower() + "*_16.wav"))
    return air, crowded


def benchmark(args):
    air, crowded = locate_files(args)
    cutoff, full, tolerance = TIMING[args.mode]
    with tempfile.TemporaryDirectory(prefix="qso-decoder-compare-") as dirname:
        scratch = Path(dirname)
        wavdir = scratch / "wav"
        wavdir.mkdir()
        prepared = {}
        for path in crowded + air:
            filename = path.name if path in air else path.stem + "_000000.wav"
            prepared[path.stem] = wavdir / filename
            prepare_wav(path, prepared[path.stem], cutoff, full)
        runs, metadata, logs = {}, {}, {}
        for decoder in ("qso", "wsjtx", "jtdx"):
            print(f"Running {decoder} for {args.mode}, {len(prepared)} WAVs", file=sys.stderr)
            result = (run_jtdx(args, scratch, prepared) if decoder == "jtdx"
                      else run_replay(args, decoder, prepared))
            runs[decoder], metadata[decoder], logs[decoder] = result
        wav_hashes = {p.stem: file_hash(p) for p in air + crowded}

    names = [p.stem for p in air]
    missing = []
    coverage = pair_summary(runs["qso"], runs["wsjtx"], names + [p.stem for p in crowded],
                            tolerance, missing)
    result = {
        "qso_vs_wsjtx_all_slots": coverage,
        "mode": args.mode, "sample_rate_hz": SAMPLE_RATE, "cutoff_samples": cutoff,
        "band_hz": [LOW_HZ, HIGH_HZ], "pair_tolerance_hz": tolerance,
        "on_air_slots": len(names), "wav_sha256": wav_hashes, "decoder_config": metadata,
        "on_air": {name: engine_summary(slots, names) for name, slots in runs.items()},
        "pairwise_on_air": {f"{a}_vs_{b}": pair_summary(runs[a], runs[b], names, tolerance)
                           for a, b in itertools.combinations(runs, 2)},
        "crowded": {p.stem: score_manifest(p, runs, args.mode, tolerance) for p in crowded},
    }
    args.output.mkdir(parents=True, exist_ok=False)
    for name, slots in runs.items():
        with (args.output / f"{name}.tsv").open("w", encoding="utf-8") as file:
            write_tsv(file, slots)
        if logs[name] is not None:
            (args.output / f"{name}.log").write_text(logs[name], encoding="utf-8")
    with (args.output / "missing_wsjtx.tsv").open("w", encoding="utf-8", newline="") as file:
        writer = csv.writer(file, delimiter="\t", lineterminator="\n")
        writer.writerow(("recording", "hz", "wsjtx_snr", "message"))
        writer.writerows(sorted(missing, key=lambda row: row[2]))
    report = json.dumps(result, indent=2)
    (args.output / "summary.json").write_text(report + "\n", encoding="utf-8")
    print(report)
    if args.require_wsjtx_coverage:
        require_complete(coverage)


def executable(value):
    path = shutil.which(value)
    if not path:
        raise argparse.ArgumentTypeError(f"executable not found: {value}")
    return Path(path).resolve()


def positive(value):
    number = int(value)
    if number <= 0:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", required=True, choices=TIMING)
    parser.add_argument("--suite", required=True, type=Path,
                        help="directory containing ft8_onair_1h, ft4_onair_1h and optional crowded_band")
    jtdx = parser.add_mutually_exclusive_group(required=True)
    jtdx.add_argument("--jtdx", type=executable, help="JTDX Contest Edition jtdxjt9")
    jtdx.add_argument("--jtdx-tsv", type=Path, help="reuse JTDX T/R results for the same WAVs and cutoff")
    parser.add_argument("--qso-tsv", type=Path, help="reuse native T/R results for the same WAVs and cutoff")
    wsjt = parser.add_mutually_exclusive_group(required=True)
    wsjt.add_argument("--wsjtx", type=executable, help="WSJT-X jt9 executable")
    wsjt.add_argument("--wsjtx-tsv", type=Path, help="reuse WSJT-X T/R results for the same WAVs and cutoff")
    parser.add_argument("--output", required=True, type=Path, help="new directory for summary and raw results")
    parser.add_argument("--cargo", default=shutil.which("cargo") or str(Path.home() / ".cargo/bin/cargo"))
    parser.add_argument("--depth", type=int, choices=(1, 2, 3), default=3, help="depth for all fresh runs (2 Normal, 3 Deep)")
    parser.add_argument("--jtdx-preset", choices=("default", "suite"), default="suite",
                        help="default for a depth-only comparison, suite for the original FT8 MaxDec reference")
    parser.add_argument("--threads", type=positive, default=12, help="JTDX threads")
    parser.add_argument("--require-wsjtx-coverage", action="store_true",
                        help="fail after writing the report if any in-band WSJT-X result is missing")
    parser.add_argument("--limit", type=positive, help="use only the first N on-air periods")
    parser.add_argument("--timeout", type=positive, default=3600, help="process timeout in seconds")
    parser.add_argument("--mycall", help="optional JTDX AP reference callsign")
    parser.add_argument("--mygrid", help="optional JTDX AP reference grid")
    args = parser.parse_args()
    if bool(args.mycall) != bool(args.mygrid):
        parser.error("--mycall and --mygrid must be supplied together")
    if args.output.exists():
        parser.error(f"output directory already exists: {args.output}")
    try:
        benchmark(args)
    except (KeyError, OSError, ValueError, wave.Error, subprocess.TimeoutExpired) as exc:
        parser.exit(1, f"{parser.prog}: {exc}\n")


if __name__ == "__main__":
    main()
