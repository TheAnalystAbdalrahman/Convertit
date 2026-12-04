#!/usr/bin/env python3
'''Generate Convertit synthetic MP4 fixtures (issue #12) with the locked dev media engine.'''
import argparse
import hashlib
import json
import os
import stat
import subprocess
import sys
from pathlib import Path

LOCK = Path(__file__).resolve().parent / 'dev-media-engine-lock.json'
TIMEOUT = 60
CHUNK = 1 << 20
COLOR = 'color=c=0x3366cc:s=64x64:r=25:d=1'
BAD_NAME = 'invalid_not_mp4.mp4'
# name, sine frequencies (one AAC track each), extra ffmpeg args, expected audio channels
FIXTURES = [
    ('one_aac.mp4', [440], [], [1]),
    ('two aac tracks ü 音.mp4', [440, 880], ['-ac:a:1', '2'], [1, 2]),
    ('video_only.mp4', [], [], []),
]


def fail(msg):
    sys.exit(f'error: {msg}')


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(CHUNK), b''):
            h.update(chunk)
    return h.hexdigest()


def verify_engine(engine):
    with open(LOCK, encoding='utf-8') as f:
        lock = json.load(f)
    entries = lock['files']
    names = {e['name'] for e in entries}
    if len(names) != len(entries) or not {'ffmpeg.exe', 'ffprobe.exe'} <= names:
        fail('lock must list unique names including ffmpeg.exe and ffprobe.exe')
    for n in names:
        if n in ('', '.', '..') or any(c in n for c in '/:' + chr(92)):
            fail(f'unsafe lock name: {n!r}')
    actual = set(os.listdir(engine))
    if actual != names:
        fail(f'engine dir must hold exactly the locked files; '
             f'extra={sorted(actual - names)} missing={sorted(names - actual)}')
    for e in entries:
        p = engine / e['name']
        st = os.lstat(p)
        if not stat.S_ISREG(st.st_mode) or getattr(st, 'st_file_attributes', 0) & 0x400:
            fail(f'not a regular file: {p}')
        if st.st_size != e['bytes'] or sha256(p) != e['sha256'].lower():
            fail(f'size/SHA256 mismatch: {p}')
    return engine / 'ffmpeg.exe', engine / 'ffprobe.exe', lock.get('version')


def run(cmd):
    try:
        return subprocess.run([str(c) for c in cmd], stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=TIMEOUT, check=False)
    except subprocess.TimeoutExpired:
        fail(f'timeout after {TIMEOUT}s: {Path(str(cmd[0])).name}')


def probe(ffprobe, path):
    r = run([ffprobe, '-v', 'error', '-protocol_whitelist', 'file,pipe',
             '-print_format', 'json', '-show_streams', '-show_format', 'file:' + str(path)])
    return r.returncode, r.stdout


def check(ffprobe, path, expected, channels):
    rc, out = probe(ffprobe, path)
    if rc != 0:
        fail(f'ffprobe failed on {path.name}')
    data = json.loads(out)
    streams = data.get('streams', [])
    got = [[s.get('codec_type'), s.get('codec_name')] for s in streams]
    if got != expected:
        fail(f'{path.name}: streams {got} != {expected}')
    if (streams[0].get('width'), streams[0].get('height')) != (64, 64):
        fail(f'{path.name}: video is not 64x64')
    if [s.get('channels') for s in streams[1:]] != channels:
        fail(f'{path.name}: audio channels differ from {channels}')
    dur = float(data['format']['duration'])
    if not 0.75 <= dur <= 1.25:
        fail(f'{path.name}: duration {dur}s not ~1s')
    return dur


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--engine-dir', required=True, type=Path,
                    help='directory produced by prepare_dev_media_engine.py')
    ap.add_argument('--out', required=True, type=Path, help='new directory (must not exist)')
    a = ap.parse_args()
    ffmpeg, ffprobe, engine_version = verify_engine(a.engine_dir.resolve())
    # Do not resolve: a symlink (even dangling) at --out must make mkdir fail.
    out = Path(os.path.abspath(a.out))
    try:
        out.mkdir()
    except FileExistsError:
        fail(f'refusing to reuse existing output: {out}')
    manifest = {'manifest_version': 1, 'issue': 12, 'generator': 'scripts/make_video_fixtures.py',
                'engine_version': engine_version, 'files': []}
    for name, freqs, extra, channels in FIXTURES:
        dst = out / name
        cmd = [ffmpeg, '-hide_banner', '-nostdin', '-n', '-v', 'error', '-f', 'lavfi', '-i', COLOR]
        for fr in freqs:
            cmd += ['-f', 'lavfi', '-i', f'sine=frequency={fr}:sample_rate=48000:duration=1']
        cmd += ['-map', '0:v'] + [x for i in range(len(freqs)) for x in ('-map', f'{i + 1}:a')]
        cmd += ['-c:v', 'mpeg4', '-pix_fmt', 'yuv420p'] + (['-c:a', 'aac'] if freqs else []) + extra
        cmd += ['-t', '1', '-f', 'mp4', dst]
        r = run(cmd)
        if r.returncode != 0:
            fail(f'ffmpeg failed for {name}: ' + r.stderr.decode(errors='replace')[-500:])
        expected = [['video', 'mpeg4']] + [['audio', 'aac']] * len(freqs)
        dur = check(ffprobe, dst, expected, channels)
        manifest['files'].append({
            'name': name, 'bytes': dst.stat().st_size, 'sha256': sha256(dst),
            'duration': round(dur, 3), 'streams': expected,
            'audio_channels': channels, 'probe_ok': True})
    bad = out / BAD_NAME
    with open(bad, 'xb') as f:
        f.write(b'NOT AN MP4: Convertit invalid fixture\n')
    if probe(ffprobe, bad)[0] == 0:
        fail('ffprobe unexpectedly accepted the invalid fixture')
    manifest['files'].append({
        'name': BAD_NAME, 'bytes': bad.stat().st_size, 'sha256': sha256(bad),
        'streams': [], 'probe_ok': False})
    with open(out / 'manifest.json', 'x', encoding='utf-8') as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)
        f.write('\n')
    count = len(manifest['files'])
    print(f'wrote {count} fixtures and manifest.json to {out}')


if __name__ == '__main__':
    main()
