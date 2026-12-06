<div align="center">

# Convertit

**Your everyday file toolkit. Entirely on your computer.**

Convert · Compress · Merge · Split · Rename

[![Windows build](https://github.com/TheAnalystAbdalrahman/Convertit/actions/workflows/windows.yml/badge.svg?branch=main)](https://github.com/TheAnalystAbdalrahman/Convertit/actions/workflows/windows.yml)
![Version](https://img.shields.io/badge/version-0.1.0-blue)
![Status](https://img.shields.io/badge/status-in%20development-orange)
![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D6)

</div>

## Why

Converting, shrinking and renaming files shouldn't need a subscription, an account or an upload to someone else's server. Convertit is a free desktop app being built to do this everyday file work on your own computer. Today you can turn the audio in an MP4 into an MP3 file (or copy AAC audio into M4A), and rename many files at once with undo. Images, PDFs, video and large batches are still being built. It is the first in a series of free apps, with their source public on GitHub, built to replace software people are used to paying for every month.

## Principles

- **Offline.** No account, no upload, no telemetry. Your files never leave your computer.
- **Safe.** Convert never changes the original: it saves a new file next to it and never replaces an existing file. Rename changes only the names of the files you chose, never takes the name of a file outside that batch, and can undo its last batch, leaving alone any file edited or moved since.
- **One workflow.** Five tools designed to share the same steps: choose files, preview, run, check the result.
- **Free, with public source.** No price and no subscription. The source is public on GitHub.

## Status

**Version 0.1.0 · in development.** The desktop app opens with its Convert, Compress, Merge, Split and Rename sections.

- **Convert.** Choose or drop MP4, M4A or WAV files and see each one's length and tracks. Then turn its audio into MP3, or copy AAC audio into M4A, with progress, Cancel and Show in folder.
- **Rename.** Preview every new name, then rename the files and undo the last rename if you change your mind. Undo leaves alone any file edited or moved since.

Compress, Merge and Split don't do anything yet.

| Feature | Status |
|---|---|
| Desktop app with navigation between Convert, Compress, Merge, Split and Rename sections | ✅ Available |
| Choose MP4, M4A and WAV files in Convert (up to 1,000 at once) | ✅ Available |
| Drag and drop files into Convert | ✅ Available |
| See details of each chosen MP4, M4A or WAV file (length, audio and video tracks) | ✅ Available |
| Turn the audio in an MP4 into MP3, or copy its AAC audio into M4A | ✅ Available |
| Progress, Cancel and Show in folder for a conversion | ✅ Available |
| Converted files never replace existing ones | ✅ Available |
| Preview a bulk rename and spot name clashes before anything changes | ✅ Available |
| Apply a bulk rename and undo it | ✅ Available |
| Large batches with per-file results, resumed after a crash | 🚧 In progress |
| Convert and compress JPEG, PNG and WebP images | 📋 Planned |
| Merge, split and slim down PDFs | 📋 Planned |
| Compress audio with simple quality presets | 📋 Planned |
| Convert and compress common video formats | 📋 Planned |
| Merge and split audio and video | 📋 Planned |
| Saved presets and watched folders | 📋 Planned |
| Windows installer | 📋 Planned |
| macOS and Linux | 📋 Planned |

## What's next

1. **Whole batches.** You will be able to queue many files, see a result for each one, and pick up where you left off after a crash.
2. **Images.** You will be able to convert and compress JPEG, PNG and WebP images.
3. **PDFs.** You will be able to merge PDFs in the order you choose and split them into page ranges.

## Changelog

### 0.1.0 (in development, not released)

- The desktop app opens with navigation between five sections: Convert, Compress, Merge, Split and Rename.
- Convert lets you choose MP4, M4A and WAV files with the Windows file dialog, or drop them onto the window.
- Rename previews bulk renames: find and replace, prefix, suffix, numbering and case rules, with every new name shown and clashes, invalid names and swaps flagged before anything changes.
- Convert shows the length and the audio and video tracks of each chosen MP4, M4A or WAV file.
- Convert turns the audio in an MP4 into MP3, or copies AAC audio into M4A without re-encoding. It shows progress, can cancel, checks the result, and offers Show in folder. The original is never changed, and the new file never replaces an existing one.
- Rename applies a previewed batch and can undo the last one. If any file changed since the preview, nothing is renamed. Undo skips files that were edited or moved since the rename and says why. If Convertit closes in the middle of a rename or undo, it puts back every file it can the next time it starts, and says if any could not be.
- Every change to `main` is built and checked on Windows automatically.

## Download

There is no installer yet. To try the current build, follow [Windows development](#windows-development) below.

## Windows development

Install Node.js from `.node-version`, Rust via `rustup`, the Microsoft C++ build tools with the Windows SDK, and the WebView2 Runtime. Use Rust's Windows MSVC host. See the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/#windows).

If you extracted the portable Node.js archive to `.tools/node-v24.23.0-win-x64`, put it and Rust on this PowerShell session's PATH from the repository root.

```powershell
$nodeDir = Join-Path $PWD '.tools/node-v24.23.0-win-x64'
$cargoBin = Join-Path $env:USERPROFILE '.cargo/bin'
$env:Path = "$nodeDir;$cargoBin;$env:Path"
```

```powershell
npm ci
npm run tauri -- dev
```

Select **Check connection** in the desktop window. The status should report the app name and version returned by Rust.

- **Convert** reads and converts files with FFmpeg. To get the development engine, follow [fixtures/FFMPEG.md](fixtures/FFMPEG.md), then set `CONVERTIT_ENGINE_DIR` to the prepared folder before starting the app. Without it, Convert cannot read or convert files.
- **Rename** renames real files. Try it on copies first.

To type-check and bundle the frontend, run `npm run build`. To run the frontend unit and component tests, run `npm test`. To compile the desktop executable with embedded frontend assets, run `npm run tauri -- build --no-bundle`. The executable is `src-tauri/target/release/convertit.exe`.

## Continuous integration

`.github/workflows/windows.yml` runs on pull requests targeting `main` and on pushes to `main`. It uses a `windows-2025` runner, Node.js from `.node-version`, and the Rust toolchain pinned in `rust-toolchain.toml`. It checks formatting and the Cargo lockfile, runs the frontend tests, compiles the release executable without bundling, runs Clippy and runs the Rust tests. It does not produce installers or upload artifacts.

To reproduce the checks locally, run these from the repository root in the same order:

```powershell
cargo fmt --manifest-path src-tauri/Cargo.toml --all --check
cargo fetch --manifest-path src-tauri/Cargo.toml --locked --target x86_64-pc-windows-msvc
npm ci
npm test
npm run tauri -- build --no-bundle -- --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked
```

The release build runs `npm run build` itself, so you don't need a separate frontend build. If the formatting check fails, run `cargo fmt --manifest-path src-tauri/Cargo.toml --all` and commit the result.