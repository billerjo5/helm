"""Run a staged Helm plugin, or process a JSON list of source paths into a new directory."""
import argparse
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile

# Decimal byte budgets. Every mode copies the non-video streams in their existing order.
RECIPES = {
    "medium-18": ("medium", 18, None, None),
    "medium-12": ("medium", 12, None, None),
    "fast-800mb": ("fast", None, 800_000_000, 20_000_000),
    "medium-600mb": ("medium", None, 600_000_000, 15_900_000),
    "medium-2330k": ("medium", None, None, None),
    "medium-15": ("medium", 15, None, None),
    "slow-15": ("slow", 15, None, None),
    "slow-16": ("slow", 16, None, None),
}


def probe(path):
    data = subprocess.check_output([
        "ffprobe", "-v", "error", "-show_streams", "-show_format", "-show_chapters",
        "-show_data_hash", "sha256", "-of", "json", str(path)])
    return json.loads(data)


def duration(info):
    seconds = float(info["format"]["duration"])
    if not math.isfinite(seconds) or seconds <= 0:
        raise ValueError("A positive finite duration is required")
    return seconds


def video_index(info):
    indices = [i for i, s in enumerate(info["streams"])
               if s["codec_type"] == "video" and not s["disposition"].get("attached_pic")]
    if len(indices) != 1:
        raise ValueError("Expected exactly one primary video track")
    return indices[0]


def packet_bytes(source, index, *, primary=False):
    # Packet sizes include VBR audio and subtitles without relying on bitrate tags.
    total = 0
    with subprocess.Popen(["ffprobe", "-v", "error", "-show_packets", "-show_entries",
                           "packet=stream_index,size", "-of", "csv=p=0", str(source)],
                          stdout=subprocess.PIPE, text=True) as child:
        for line in child.stdout:
            fields = line.rstrip().split(",")
            if len(fields) >= 2 and fields[0].isdigit() and (int(fields[0]) == index) == primary:
                total += int(fields[1])
    if child.returncode:
        raise ValueError("Could not measure copied streams")
    return total


def budget_kbps(cap, reserve, copied, seconds):
    kbps = math.floor((cap - reserve - copied) * 8 / seconds / 1000)
    if kbps < 100:
        raise ValueError("Budget cannot fit the copied streams and at least 100 kb/s of video")
    return min(kbps, 50_000)


def signature(info):
    primary = video_index(info)
    for i, stream in enumerate(info["streams"]):
        tags = stream.get("tags", {})
        attachment = None
        if stream["codec_type"] == "attachment":
            attachment = stream["extradata_hash"]
        yield (stream["codec_type"], None if i == primary else stream.get("codec_name"),
               tags.get("language", "und"), tags.get("title"), tags.get("filename"),
               tags.get("mimetype"), stream["disposition"], attachment)


def verify(before, after, size, cap):
    video = after["streams"][video_index(after)]
    if video["codec_name"] != "hevc" or video["pix_fmt"] != "yuv420p10le":
        raise ValueError("Expected 10-bit HEVC video")
    if abs(duration(before) - duration(after)) > 1:
        raise ValueError("Duration changed by more than one second")
    if list(signature(before)) != list(signature(after)) or len(before["chapters"]) != len(after["chapters"]):
        raise ValueError("Stream layout, flags, attachments or chapter count changed")
    if cap and size > cap:
        raise ValueError("Encoded output exceeds its byte cap")


def encode(source, folder, recipe):
    preset, crf, cap, reserve = RECIPES[recipe]
    before = probe(source)
    index = video_index(before)
    seconds = duration(before)
    quality = ["-crf", str(crf)]
    if crf is None:
        rate = budget_kbps(cap, reserve, packet_bytes(source, index), seconds) if cap else 2330
        quality = ["-b:" + str(index), str(rate) + "k"]
    # Reserve a private path without touching the source or a pre-existing destination.
    fd, name = tempfile.mkstemp(suffix=".mkv", prefix="helm-recipe-", dir=folder)
    os.close(fd)
    path = Path(name)
    try:
        args = ["ffmpeg", "-v", "error", "-nostdin", "-y", "-i", str(source),
                "-map", "0", "-map_metadata", "0", "-map_chapters", "0", "-c", "copy",
                "-c:" + str(index), "libx265", "-preset", preset, "-pix_fmt:" + str(index),
                "yuv420p10le", "-x265-params", "log-level=error:pools=2"] + quality
        for i, stream in enumerate(before["streams"]):
            flags = "+".join(k for k, v in stream["disposition"].items() if v)
            args += [f"-disposition:{i}", flags or "0"]
        subprocess.run(args + [name], check=True)
        verify(before, probe(path), path.stat().st_size, cap)
        return path
    except BaseException:
        path.unlink(missing_ok=True)
        raise


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as reader:
        for block in iter(lambda: reader.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


def batch(manifest, output, recipe):
    sources = json.loads(manifest.read_text())
    if not isinstance(sources, list) or not sources or not all(isinstance(s, str) and s for s in sources):
        raise ValueError("Provide a nonempty JSON array of paths")
    output.mkdir(parents=True, exist_ok=True)
    report = output / "episodes.csv"
    columns = ["source", "recipe", "inputHash", "output", "outputHash", "bytes", "videoKbps"]
    if report.is_symlink():
        raise ValueError("Refusing a linked report")
    rows = []
    if report.exists():
        with report.open(newline="") as stream:
            reader = csv.DictReader(stream)
            if reader.fieldnames != columns:
                raise ValueError("Unexpected report format")
            rows = list(reader)
    paths = [(manifest.parent / item).resolve() for item in sources]
    if report in paths or manifest == report:
        raise ValueError("The report must be separate from source media and the manifest")
    for source in paths:
        key = digest(source)
        target = output / (source.stem + "." + recipe + ".mkv")
        if target.exists() or target.is_symlink():
            if not target.is_symlink() and any(
                row["source"] == str(source) and row["inputHash"] == key and row["recipe"] == recipe
                and row["output"] == str(target) and row["outputHash"] == digest(target) for row in rows
            ):
                continue
            raise ValueError(f"Destination occupied or changed: {target}")
        tmp = encode(source, output, recipe)
        try:
            if digest(source) != key:
                raise ValueError("Input changed during encoding")
            after = probe(tmp)
            rate = packet_bytes(tmp, video_index(after), primary=True) * 8 / duration(after) / 1000
            # An interrupted publication may leave an earlier receipt for a missing file.
            rows = [row for row in rows if str(row["output"]) != str(target)]
            rows.append(dict(zip(columns, [source, recipe, key, target, digest(tmp),
                                           tmp.stat().st_size, round(rate, 2)])))
            # Commit the receipt before publication. A crash before link leaves a missing
            # destination, which the next run can safely regenerate.
            with tempfile.NamedTemporaryFile(mode="w", dir=output, newline="", delete=False) as file:
                writer = csv.DictWriter(file, fieldnames=columns)
                writer.writeheader()
                writer.writerows(rows)
                file.flush()
                os.fsync(file.fileno())
            os.replace(file.name, report)
            os.link(tmp, target)
        finally:
            tmp.unlink(missing_ok=True)


def main():
    if len(sys.argv) > 1:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("recipe", choices=RECIPES)
        parser.add_argument("manifest", type=Path)
        parser.add_argument("output", type=Path)
        args = parser.parse_args()
        batch(args.manifest.resolve(), args.output.resolve(), args.recipe)
    else:
        data = json.load(sys.stdin)
        config = data["config"]
        recipe = config.get("recipe", "medium-18")
        if config.get("preview") is True:
            print(json.dumps(dict(branch="pass", message=recipe, variables={"recipes": list(RECIPES)})))
            return
        result = encode(Path(data["workingPath"]), data["cacheDir"], recipe)
        print(json.dumps(dict(branch="pass", message=recipe, newWorkingPath=str(result))))


if __name__ == "__main__":
    main()
