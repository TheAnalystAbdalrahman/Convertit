#!/usr/bin/env python3
"""Prepare a verified DEVELOPMENT engine directory.

Reads an already downloaded, exactly pinned release archive and copies only the
allowlisted files listed in a lock file into a new directory. The default lock,
dev-media-engine-lock.json, pins FFmpeg/FFprobe (issue #10); --lock
dev-pdf-engine-lock.json pins qpdf (issue #9). Development use only.
This script never downloads anything and never runs the extracted binaries.
"""

import argparse
import hashlib
import json
import os
import re
import stat
import sys
import zipfile
from pathlib import Path

LOCK_PATH = Path(__file__).resolve().with_name("dev-media-engine-lock.json")
CHUNK = 1024 * 1024
# All patterns are applied with fullmatch, so the whole string must match.
NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\.(?:exe|dll)")
ASSET_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\.zip")
SHA_RE = re.compile(r"[0-9a-f]{64}")
INCOMPLETE_NOTE = (
    "note: output directory {} is incomplete; leave its contents for inspection "
    "and retry with a new --out path"
)


class PrepError(Exception):
    """A verification or preparation failure with a user-facing message."""


def _is_size(value):
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def _is_sha(value):
    return isinstance(value, str) and SHA_RE.fullmatch(value) is not None


def load_lock(path):
    try:
        with open(path, "r", encoding="utf-8") as fh:
            lock = json.load(fh)
        asset = lock["source"]["asset"]
        archive = lock["archive"]
        files = lock["files"]
        total = lock["total_file_bytes"]
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise PrepError(f"cannot load lock file {path}: {exc}") from exc
    if not isinstance(asset, str) or ASSET_RE.fullmatch(asset) is None:
        raise PrepError("lock: asset name is invalid")
    if not isinstance(archive, dict):
        raise PrepError("lock: archive must be an object")
    if not _is_size(archive.get("bytes")) or not _is_sha(archive.get("sha256")):
        raise PrepError("lock: archive bytes or sha256 is invalid")
    if not isinstance(files, list) or not files:
        raise PrepError("lock: files must be a non-empty list")
    seen = set()
    for entry in files:
        name = entry.get("name") if isinstance(entry, dict) else None
        if not isinstance(name, str) or NAME_RE.fullmatch(name) is None:
            raise PrepError(f"lock: file name not allowed: {name!r}")
        if name.lower() in seen:
            raise PrepError(f"lock: duplicate file name: {name}")
        seen.add(name.lower())
        if not _is_size(entry.get("bytes")) or not _is_sha(entry.get("sha256")):
            raise PrepError(f"lock: bytes or sha256 invalid for {name}")
    if not _is_size(total) or sum(e["bytes"] for e in files) != total:
        raise PrepError("lock: total_file_bytes does not match the file list")
    return asset, archive["bytes"], archive["sha256"], files


def verify_archive(fh, expected_bytes, expected_sha):
    """Stream-hash the already open archive handle, then rewind it."""
    info = os.fstat(fh.fileno())
    if not stat.S_ISREG(info.st_mode):
        raise PrepError("archive is not a regular file")
    if info.st_size != expected_bytes:
        raise PrepError(f"archive size is {info.st_size} bytes, expected {expected_bytes}")
    digest = hashlib.sha256()
    read = 0
    while True:
        chunk = fh.read(min(CHUNK, expected_bytes + 1 - read))
        if not chunk:
            break
        read += len(chunk)
        if read > expected_bytes:
            raise PrepError("archive grew while it was being hashed")
        digest.update(chunk)
    if read != expected_bytes:
        raise PrepError(f"archive read {read} bytes, expected {expected_bytes}")
    if digest.hexdigest() != expected_sha:
        raise PrepError(f"archive sha256 is {digest.hexdigest()}, expected {expected_sha}")
    fh.seek(0)


def select_members(zf, prefix, files):
    """Map each locked name to exactly one ZIP entry; ignore all other entries."""
    wanted = {prefix + entry["name"]: entry for entry in files}
    found = {}
    for info in zf.infolist():
        entry = wanted.get(info.filename)
        if entry is None:
            continue
        if info.filename in found:
            raise PrepError(f"archive has duplicate entry: {info.filename}")
        if info.flag_bits & 0x1:
            raise PrepError(f"archive entry is encrypted: {info.filename}")
        if info.file_size != entry["bytes"]:
            raise PrepError(
                f"archive entry {info.filename} declares {info.file_size} bytes, "
                f"expected {entry['bytes']}"
            )
        found[info.filename] = info
    missing = sorted(set(wanted) - set(found))
    if missing:
        raise PrepError("archive is missing expected entries: " + ", ".join(missing))
    return [(entry, found[prefix + entry["name"]]) for entry in files]


def copy_member(zf, info, entry, dest):
    """Stream one entry into a new exclusive file with a hard byte limit."""
    expected = entry["bytes"]
    digest = hashlib.sha256()
    written = 0
    with zf.open(info) as src, open(dest, "xb") as dst:
        while True:
            chunk = src.read(min(CHUNK, expected + 1 - written))
            if not chunk:
                break
            written += len(chunk)
            if written > expected:
                raise PrepError(f"{entry['name']} exceeds {expected} bytes")
            digest.update(chunk)
            dst.write(chunk)
    if written != expected:
        raise PrepError(f"{entry['name']} is {written} bytes, expected {expected}")
    if digest.hexdigest() != entry["sha256"]:
        raise PrepError(
            f"{entry['name']} sha256 is {digest.hexdigest()}, expected {entry['sha256']}"
        )


def prepare(archive, out, lock_path=LOCK_PATH):
    asset, archive_bytes, archive_sha, files = load_lock(lock_path)
    if os.path.lexists(out):
        raise PrepError(f"output path already exists: {out}")
    parent = Path(os.path.abspath(out)).parent
    if not parent.is_dir():
        raise PrepError(f"output parent directory does not exist: {parent}")
    prefix = asset[: -len(".zip")] + "/bin/"
    with open(archive, "rb") as fh:
        verify_archive(fh, archive_bytes, archive_sha)
        with zipfile.ZipFile(fh) as zf:
            members = select_members(zf, prefix, files)
            try:
                os.mkdir(out)
            except OSError as exc:
                raise PrepError(f"cannot create output directory {out}: {exc}") from exc
            try:
                for entry, info in members:
                    # Destination comes only from the validated lock name.
                    copy_member(zf, info, entry, out / entry["name"])
            except Exception as exc:
                raise PrepError(f"{exc}\n{INCOMPLETE_NOTE.format(out)}") from exc
    return len(members)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Prepare a verified DEVELOPMENT engine directory from a pinned "
        "archive (see fixtures/FFMPEG.md and fixtures/QPDF.md)."
    )
    parser.add_argument(
        "--lock",
        default=str(LOCK_PATH),
        help="lock file naming the archive and files (default: the FFmpeg lock)",
    )
    parser.add_argument("--archive", required=True, help="path to the downloaded pinned .zip")
    parser.add_argument("--out", required=True, help="new directory to create; must not exist")
    args = parser.parse_args(argv)
    out = Path(args.out)
    try:
        count = prepare(Path(args.archive), out, Path(args.lock))
    except (PrepError, OSError, zipfile.BadZipFile, NotImplementedError, RuntimeError, EOFError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(f"prepared {count} verified files in {out} (development use only)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
