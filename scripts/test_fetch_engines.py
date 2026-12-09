"""Tests for fetch_engines. Run from the repository root:
    python -m unittest discover -s scripts -p "test_fetch_engines.py"
"""

import hashlib
import http.client
import io
import json
import os
import shutil
import tempfile
import unittest
import urllib.error
import urllib.request
import zipfile
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

import fetch_engines
from fetch_engines import PrepError

FILES = {"tool.exe": b"MZ tool " * 300, "tool.dll": b"MZ library " * 500}
ASSET = "tool-1.0-win64.zip"
URL = "https://github.com/owner/tool/releases/download/v1.0/" + ASSET


def build_zip(files=FILES):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("tool-1.0-win64/README.txt", b"not pinned")
        for name, data in files.items():
            archive.writestr("tool-1.0-win64/bin/" + name, data)
    return buffer.getvalue()


def write_lock(folder, archive, release="https://github.com/owner/tool/releases/tag/v1.0", tag="v1.0"):
    lock = {
        "source": {"release": release, "tag": tag, "asset": ASSET},
        "archive": {"bytes": len(archive), "sha256": hashlib.sha256(archive).hexdigest()},
        "version": "1.0",
        "total_file_bytes": sum(len(data) for data in FILES.values()),
        "files": [
            {"name": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
            for name, data in FILES.items()
        ],
    }
    path = Path(folder) / "lock.json"
    path.write_text(json.dumps(lock), encoding="utf-8")
    return path


class Response(io.BytesIO):
    def __init__(self, data, url=URL, cut=None, quietly=False):
        super().__init__(data)
        self.url = url
        # Drops the connection after this many bytes, as a truncated transfer does: with an
        # error, or `quietly`, as an early end of the body.
        self.cut = cut
        self.quietly = quietly

    def read(self, size=-1):
        if self.cut is not None and self.tell() >= self.cut:
            if self.quietly:
                return b""
            raise http.client.IncompleteRead(b"", 1)
        if self.cut is not None and size is not None and size >= 0:
            size = min(size, self.cut - self.tell())
        return super().read(size)

    def geturl(self):
        return self.url


def serving(data, url=URL, failures=0, dropped=0, quietly=False):
    """An opener that fails to connect `failures` times, then drops `dropped` transfers
    halfway, then serves `data` as if from `url`."""
    calls = []

    def opener(requested):
        calls.append(requested)
        if len(calls) <= failures:
            raise urllib.error.URLError("network is down")
        if len(calls) <= failures + dropped:
            return Response(data, url, cut=len(data) // 2, quietly=quietly)
        return Response(data, url)

    opener.calls = calls
    return opener


class AssetUrlTests(unittest.TestCase):
    def test_real_locks_name_github_release_assets(self):
        url, asset = fetch_engines.asset_url(fetch_engines.ENGINES["pdf"][0])
        self.assertEqual(asset, "qpdf-12.4.3-msvc64.zip")
        self.assertEqual(url, "https://github.com/qpdf/qpdf/releases/download/v12.4.3/qpdf-12.4.3-msvc64.zip")
        url, asset = fetch_engines.asset_url(fetch_engines.ENGINES["media"][0])
        self.assertTrue(asset.startswith("convertit-ffmpeg-"))
        self.assertTrue(url.startswith("https://github.com/TheAnalystAbdalrahman/Convertit/releases/download/engine-ffmpeg-"))
        self.assertTrue(url.endswith("/" + asset))
        url, asset = fetch_engines.asset_url(fetch_engines.ENGINES["heif"][0])
        self.assertTrue(asset.startswith("convertit-heif-"))
        self.assertTrue(url.startswith("https://github.com/TheAnalystAbdalrahman/Convertit/releases/download/engine-heif-"))
        self.assertTrue(url.endswith("/" + asset))

    def test_only_a_github_release_page_for_the_pinned_tag(self):
        with tempfile.TemporaryDirectory() as folder:
            archive = build_zip()
            self.assertEqual(fetch_engines.asset_url(write_lock(folder, archive)), (URL, ASSET))
            for release, tag in [
                ("http://github.com/owner/tool/releases/tag/v1.0", "v1.0"),
                ("https://example.com/owner/tool/releases/tag/v1.0", "v1.0"),
                ("https://github.com/owner/tool/releases/tag/v1.0", "v2.0"),
                ("https://github.com/owner/tool/releases/tag/v1.0?x=1", "v1.0"),
                ("https://github.com/owner/tool/releases/v1.0", "v1.0"),
                ("https://github.com/owner/releases/tag/v1.0", "v1.0"),
            ]:
                with self.subTest(release=release, tag=tag), self.assertRaises(PrepError):
                    fetch_engines.asset_url(write_lock(folder, archive, release, tag))


class DownloadTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.dest = Path(self.folder.name) / "a.zip"

    def tearDown(self):
        self.folder.cleanup()

    def test_writes_exactly_what_was_served(self):
        self.assertEqual(fetch_engines.download(URL, self.dest, 10, serving(b"0123456789")), 10)
        self.assertEqual(self.dest.read_bytes(), b"0123456789")

    def test_a_short_body_is_a_network_error(self):
        with self.assertRaisesRegex(fetch_engines.ShortDownload, "after 9 of the pinned 10 bytes"):
            fetch_engines.download(URL, self.dest, 10, serving(b"012345678"))

    def test_stops_past_the_pinned_size(self):
        with self.assertRaisesRegex(PrepError, "larger than the pinned 9 bytes"):
            fetch_engines.download(URL, self.dest, 9, serving(b"0123456789"))

    def test_refuses_a_download_that_ends_off_github_or_without_https(self):
        for url in ["http://objects.githubusercontent.com/a", "https://example.com/a"]:
            with self.subTest(url=url):
                self.dest.unlink(missing_ok=True)
                with self.assertRaises(PrepError):
                    fetch_engines.download(URL, self.dest, 10, serving(b"0123456789", url))
        with self.assertRaises(PrepError):
            fetch_engines.download("https://example.com/a.zip", self.dest, 10, serving(b""))

    def test_redirects_only_to_https_github_hosts(self):
        handler = fetch_engines._HttpsOnly()
        request = urllib.request.Request(URL)
        allowed = "https://release-assets.githubusercontent.com/a.zip"
        self.assertEqual(handler.redirect_request(request, None, 302, "Found", {}, allowed).full_url, allowed)
        for url in ["http://release-assets.githubusercontent.com/a.zip", "https://evil.example/a.zip"]:
            with self.subTest(url=url), self.assertRaises(PrepError):
                handler.redirect_request(request, None, 302, "Found", {}, url)


class FetchTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.root = Path(self.folder.name)
        self.archive = build_zip()
        self.lock = write_lock(self.root, self.archive)
        self.out = self.root / "engines"
        self.out.mkdir()
        patch = mock.patch.dict(fetch_engines.ENGINES, {"pdf": (self.lock, "pdf-engine")})
        patch.start()
        self.addCleanup(patch.stop)
        self.addCleanup(self.folder.cleanup)

    def leftovers(self):
        return sorted(p.name for p in Path(tempfile.gettempdir()).glob("convertit-fetch-*"))

    def fetch(self, opener, **kwargs):
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            return fetch_engines.fetch("pdf", self.out, opener=opener, **kwargs)

    def test_downloads_into_the_folder_the_app_looks_in(self):
        before = self.leftovers()
        opener = serving(self.archive)
        made = self.fetch(opener)
        self.assertEqual(made, self.out / "pdf-engine")
        self.assertEqual(opener.calls, [URL])
        self.assertEqual({p.name: p.read_bytes() for p in made.iterdir()}, FILES)
        # The download folder is removed.
        self.assertEqual(self.leftovers(), before)

    def test_a_wrong_archive_makes_nothing(self):
        wrong = bytearray(self.archive)
        wrong[-1] ^= 1
        before = self.leftovers()
        with self.assertRaisesRegex(PrepError, "sha256"):
            self.fetch(serving(bytes(wrong)))
        self.assertFalse((self.out / "pdf-engine").exists())
        self.assertEqual(self.leftovers(), before)

    def test_retries_a_failed_download_then_gives_up(self):
        opener = serving(self.archive, failures=2)
        self.fetch(opener)
        self.assertEqual(len(opener.calls), 3)
        os.rename(self.out / "pdf-engine", self.root / "first")
        opener = serving(self.archive, failures=3)
        with self.assertRaisesRegex(PrepError, "could not download"):
            self.fetch(opener)
        self.assertEqual(len(opener.calls), 3)
        self.assertFalse((self.out / "pdf-engine").exists())

    def test_retries_a_transfer_that_drops_midway(self):
        for quietly in (False, True):
            with self.subTest(quietly=quietly):
                opener = serving(self.archive, dropped=2, quietly=quietly)
                made = self.fetch(opener)
                self.assertEqual(len(opener.calls), 3)
                self.assertEqual({p.name: p.read_bytes() for p in made.iterdir()}, FILES)
                shutil.rmtree(made)
                opener = serving(self.archive, dropped=3, quietly=quietly)
                with self.assertRaisesRegex(PrepError, "could not download"):
                    self.fetch(opener)
                self.assertEqual(len(opener.calls), 3)
                self.assertFalse((self.out / "pdf-engine").exists())

    def test_never_replaces_an_existing_folder(self):
        (self.out / "pdf-engine").mkdir()
        opener = serving(self.archive)
        with self.assertRaisesRegex(PrepError, "already exists"):
            self.fetch(opener)
        self.assertEqual(opener.calls, [])

    def test_reads_archives_from_a_folder_without_downloading(self):
        downloads = self.root / "downloads"
        downloads.mkdir()
        (downloads / ASSET).write_bytes(self.archive)
        with redirect_stdout(io.StringIO()):
            self.assertEqual(fetch_engines.main(["pdf", "--out", str(self.out), "--from", str(downloads)]), 0)
        self.assertEqual(sorted(p.name for p in (self.out / "pdf-engine").iterdir()), sorted(FILES))
        with redirect_stderr(io.StringIO()) as errors:
            self.assertEqual(fetch_engines.main(["pdf", "--out", str(self.out), "--from", str(downloads)]), 1)
        self.assertIn("already exists", errors.getvalue())


if __name__ == "__main__":
    unittest.main()
