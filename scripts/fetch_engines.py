#!/usr/bin/env python3
"""Download and verify Convertit's pinned engines for packaging (#9, #10).

Each engine is pinned by the same lock file the app embeds and checks before first use,
so a folder made here is one the installed app accepts:

- pdf:   scripts/dev-pdf-engine-lock.json   -> <out>/pdf-engine  (qpdf)
- media: scripts/dev-media-engine-lock.json -> <out>/engine      (FFmpeg and FFprobe)

For each engine, the release asset named in its lock is downloaded over HTTPS from
GitHub into a new temporary folder, or read from --from for an offline build. Then
prepare_dev_media_engine checks the archive's exact size and SHA-256 and copies only the
pinned files, each checked again. Any mismatch stops the run with an error. Nothing here
runs what it downloads, and an existing output folder is never replaced.

This prepares files to bundle. Whether an engine may ship, and with which notices, is
decided in docs/licensing.md, not here.
"""

import argparse
import http.client
import importlib.util
import json
import shutil
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
# Loaded by path, so the script also works under `python -I`, which leaves its own folder
# off the import path.
_spec = importlib.util.spec_from_file_location(
    "prepare_dev_media_engine", SCRIPTS / "prepare_dev_media_engine.py"
)
prepare_engine = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(prepare_engine)
PrepError = prepare_engine.PrepError

# Engine name -> (lock file, folder the app looks in next to convertit.exe).
ENGINES = {
    "pdf": (SCRIPTS / "dev-pdf-engine-lock.json", "pdf-engine"),
    "media": (SCRIPTS / "dev-media-engine-lock.json", "engine"),
    "heif": (SCRIPTS / "dev-heif-engine-lock.json", "heif-engine"),
}
DEFAULT_OUT = SCRIPTS.parent / "src-tauri" / "engines"
CHUNK = 1024 * 1024
TIMEOUT = 60
ATTEMPTS = 3


def allowed_host(host):
    """GitHub serves release assets from github.com, then redirects to its asset hosts."""
    host = (host or "").lower()
    return host == "github.com" or host.endswith(".githubusercontent.com")


def asset_url(lock_path):
    """The download URL for the release asset a lock pins, checked against the lock."""
    try:
        with open(lock_path, "r", encoding="utf-8") as fh:
            source = json.load(fh)["source"]
        release, tag, asset = source["release"], source["tag"], source["asset"]
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise PrepError(f"cannot read the source of {lock_path}: {exc}") from exc
    if not all(isinstance(value, str) for value in (release, tag, asset)):
        raise PrepError(f"{lock_path}: source fields must be text")
    parts = urllib.parse.urlsplit(release)
    path = parts.path.split("/")
    # https://github.com/<owner>/<repo>/releases/tag/<tag>
    if (
        parts.scheme != "https"
        or parts.netloc != "github.com"
        or parts.query
        or parts.fragment
        or len(path) != 6
        or path[0] != ""
        or not path[1]
        or not path[2]
        or path[3:5] != ["releases", "tag"]
        or urllib.parse.unquote(path[5]) != tag
    ):
        raise PrepError(f"{lock_path}: release must be https://github.com/<owner>/<repo>/releases/tag/{tag}")
    if prepare_engine.ASSET_RE.fullmatch(asset) is None:
        raise PrepError(f"{lock_path}: asset name is invalid")
    return f"https://github.com/{path[1]}/{path[2]}/releases/download/{path[5]}/{asset}", asset


class ShortDownload(OSError):
    """The transfer ended before the pinned size: retried like any other network error."""


class _HttpsOnly(urllib.request.HTTPRedirectHandler):
    """Follows a redirect only to HTTPS on a GitHub host."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        parts = urllib.parse.urlsplit(newurl)
        if parts.scheme != "https" or not allowed_host(parts.hostname):
            raise PrepError(f"refusing redirect to {parts.scheme}://{parts.hostname}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _open(url):
    opener = urllib.request.build_opener(_HttpsOnly())
    request = urllib.request.Request(url, headers={"User-Agent": "convertit-fetch-engines"})
    return opener.open(request, timeout=TIMEOUT)


def download(url, dest, limit, opener=_open):
    """Stream `url` into the new file `dest`, refusing more than `limit` bytes. The archive
    is checked against its lock afterwards; this only keeps a wrong download bounded."""
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != "https" or not allowed_host(parts.hostname):
        raise PrepError(f"refusing to download from {url}")
    written = 0
    with opener(url) as response, open(dest, "xb") as out:
        final = urllib.parse.urlsplit(response.geturl())
        if final.scheme != "https" or not allowed_host(final.hostname):
            raise PrepError(f"download ended at {final.scheme}://{final.hostname}")
        while True:
            chunk = response.read(min(CHUNK, limit + 1 - written))
            if not chunk:
                break
            written += len(chunk)
            if written > limit:
                raise PrepError(f"download is larger than the pinned {limit} bytes")
            out.write(chunk)
    # A connection that closes early can end the body without an error.
    if written < limit:
        raise ShortDownload(f"download ended after {written} of the pinned {limit} bytes")
    return written


def fetch(engine, out_root, from_dir=None, opener=_open, attempts=ATTEMPTS):
    """Prepares one engine in `out_root/<folder>` and returns that folder."""
    lock_path, folder = ENGINES[engine]
    url, asset = asset_url(lock_path)
    _, archive_bytes, _, _ = prepare_engine.load_lock(lock_path)
    out = Path(out_root) / folder
    if out.exists() or out.is_symlink():
        raise PrepError(f"{out} already exists; remove it or choose another --out")
    if from_dir is not None:
        count = prepare_engine.prepare(Path(from_dir) / asset, out, lock_path)
        print(f"{engine}: {count} verified files in {out}")
        return out
    work = Path(tempfile.mkdtemp(prefix="convertit-fetch-"))
    try:
        archive = work / asset
        for attempt in range(1, attempts + 1):
            try:
                download(url, archive, archive_bytes, opener)
                break
            # A connection that drops mid-transfer raises http.client.IncompleteRead.
            except (urllib.error.URLError, http.client.HTTPException, OSError) as exc:
                archive.unlink(missing_ok=True)
                if attempt == attempts:
                    raise PrepError(f"could not download {url}: {exc}") from exc
                print(f"{engine}: download failed ({exc}); retrying", file=sys.stderr)
        count = prepare_engine.prepare(archive, out, lock_path)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(f"{engine}: {count} verified files in {out}")
    return out


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Download and verify Convertit's pinned engines into folders to bundle."
    )
    parser.add_argument("engines", nargs="+", choices=sorted(ENGINES), help="engines to prepare")
    parser.add_argument(
        "--out",
        default=str(DEFAULT_OUT),
        help="folder to hold one subfolder per engine (default: src-tauri/engines)",
    )
    parser.add_argument(
        "--from",
        dest="from_dir",
        help="read the pinned archives from this folder instead of downloading them",
    )
    args = parser.parse_args(argv)
    out_root = Path(args.out)
    try:
        out_root.mkdir(parents=True, exist_ok=True)
        for engine in dict.fromkeys(args.engines):
            fetch(engine, out_root, args.from_dir)
    except (
        PrepError,
        OSError,
        http.client.HTTPException,
        prepare_engine.zipfile.BadZipFile,
        RuntimeError,
        EOFError,
    ) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
