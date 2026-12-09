# Windows installer

- Status: in progress. This document covers PR 2 of the installer plan: the installer builds locally with qpdf and FFmpeg. Shipping it needs the steps under "Before an installer is shared".
- Tracking: #9 (qpdf in the installer), #28 (the offline beta installer), #10 (FFmpeg in the installer)

## Choices

| Choice | Value | Why |
|---|---|---|
| Installer | NSIS, `installMode: currentUser` | Installs without administrator rights, into `%LOCALAPPDATA%\Convertit`, the per-user install folder the engine checks were written for. #28 asks for a non-admin user. |
| WebView2 | Two installers, as docs/planning/01 plans: the standard one embeds Microsoft's bootstrapper (`embedBootstrapper`, 1.8 MB), and the offline one embeds Microsoft's offline installer (`offlineInstaller`) | Windows 11 ships with WebView2, and most Windows 10 PCs have it, so the standard installer installs nothing extra there. The bootstrapper downloads WebView2 only on a PC without it. #28 asks for an offline install with and without WebView2, which needs the offline installer. That installer is 281 MiB today, far more than the 127 MB Tauri's documentation gives, so it would make every download about 297 MiB instead of 13. |
| Engines | Plain resources, mapped into the folders the app looks in | qpdf goes to `pdf-engine\` next to `convertit.exe` (src-tauri/src/pdf_engine.rs), FFmpeg to `engine\` (src-tauri/src/engine_locator.rs), and the HEIC and AVIF helper to `heif-engine\` (#130). Sidecars (`externalBin`) would rename the executables and part them from their DLLs, which the app's checks refuse. |
| Visual C++ runtime | Not bundled for the app | `convertit.exe` links the runtime statically (Tauri's default) and needs only the Universal CRT that ships with Windows 10 and 11. qpdf brings its own three runtime DLLs in `pdf-engine\`. FFmpeg and the HEIC and AVIF helper are linked statically and need no DLLs. |
| Licences | Convertit's `LICENSE` as `LICENSE.txt`, and `THIRD-PARTY-NOTICES.txt` | docs/licensing.md section 5. `scripts/third_party_notices.py` writes the notices file. |
| Signing | None yet | Signing is part of the 1.0 release (#34). Windows SmartScreen warns about an unsigned installer. |
| Updates | None | Convertit makes no network requests. |
| Portable zip | `Convertit-<version>-portable.zip`, built in CI beside the installer (#138) | `scripts/make_portable.py` takes its files from this file's `bundle.resources`, so the zip is laid out as an installation is, and adds `portable.txt`, which keeps Convertit's data in `data\` beside the exe (`src-tauri/src/portable.rs`). It needs the WebView2 Runtime already installed; without it Convertit says how to get it. Before Tauri starts, it checks that it can write `data` and the `webview`, `jobs` and `rename-journal` folders it keeps there, and if one fails it names that folder and says why. Any other failure to start, such as WebView2 refusing its folder, is shown in a message too, not lost in a release build's panic. CI unpacks it to a folder with a space and non-Latin characters, checks it with `check_install.py --portable`, and runs it with `smoke_portable.py`, which fails if anything new appears at the top of `%APPDATA%` or `%LOCALAPPDATA%`, or a registry entry under `HKCU\Software` names Convertit. |
| File Explorer menu | "Convert with Convertit" on every file type Convertit opens, for the current user (#134) | `src-tauri/windows/explorer-menu.nsh`, Tauri's `installerHooks`, adds a verb under `HKCU\Software\Classes\SystemFileAssociations\.<type>\shell\Convertit` after install. Uninstalling removes it if it names this installation's `convertit.exe`, so uninstalling an old copy in another folder leaves the menu of the one in use, and then removes the `shell` and `.<type>` keys only if they hold no subkeys and no values of any type. `SystemFileAssociations` adds to the menu of whatever app opens the type instead of taking the type over. The command is `"<install folder>\convertit.exe" "%1"`; Explorer starts one copy per selected file, and the running Convertit gathers them into one window. `MultiSelectModel` `Player` shows the entry for up to 100 selected files, Windows' limit for a registry verb, not only up to 15. On Windows 11 it is under "Show more options"; a top-level entry waits for signing (#34), as docs/architecture/explorer-menu.md explains, with the checks still to be made by hand. A test checks that the hook lists exactly the types in `src-tauri/src/inputs.rs`. |

The installer settings live in `src-tauri/tauri.installer.conf.json`, and the offline installer's one change in `src-tauri/tauri.installer-offline.conf.json`. They are merged into `tauri.conf.json` only when an installer is built. Everyday builds, tests and CI's release build do not need the engines to be present.

## Building it

From the repository root, in PowerShell:

```powershell
py -3 -I scripts/fetch_engines.py pdf media heif
py -3 -I scripts/third_party_notices.py
npm run installer            # standard: 13.3 MiB with qpdf and FFmpeg, before the HEIC and AVIF helper (2.8 MB zipped)
npm run installer:offline    # offline WebView2: about 297 MiB (290 MiB before FFmpeg)
```

`fetch_engines.py` puts the verified qpdf in `src-tauri\engines\pdf-engine`, FFmpeg in `src-tauri\engines\engine` and the HEIC and AVIF helper in `src-tauri\engines\heif-engine` (Git ignores all three), and refuses to replace an existing folder. Delete that folder first to fetch it again. The notices script writes `src-tauri\generated\THIRD-PARTY-NOTICES.txt` (also ignored by Git); run it again after a dependency changes. The build stops if an engine folder or the notices file is missing. Both are written to `src-tauri\target\release\bundle\nsis\Convertit_<version>_x64-setup.exe`, so move the first one away before building the other. The first build downloads NSIS, Tauri's NSIS plugin and the WebView2 installer it embeds; Tauri checks the hashes of the first two.

The app checks every engine file's size and SHA-256 against its lock before first use. A wrong or damaged file in the build is reported by the installed app as a damaged engine, not used.

## Installed layout

As installed on 2026-12-07 by the standard installer, run with `/S` for a silent install:

```
%LOCALAPPDATA%\Convertit\
  convertit.exe
  LICENSE.txt
  THIRD-PARTY-NOTICES.txt
  pdf-engine\
    qpdf.exe  qpdf30.dll  msvcp140.dll  vcruntime140.dll  vcruntime140_1.dll
  engine\
    ffmpeg.exe  ffprobe.exe
  heif-engine\
    convertit-heif.exe
  uninstall.exe
```

The installed app opened its window, and each qpdf file's SHA-256 matched the lock. `engine\` was added later with FFmpeg, and `heif-engine\` with the HEIC and AVIF helper; CI's install check below confirms both. `uninstall.exe /S` removed the folder and the uninstall entry under `HKCU`. The uninstaller's "Delete the application data" box, or `/DELETEAPPDATA` in a silent uninstall, also removes `%APPDATA%\app.convertit.desktop` and `%LOCALAPPDATA%\app.convertit.desktop`: Convertit's own data, such as Recent conversions and the rename journal. Without it, that data is kept for a later install.

## Checked in CI

Every pull request and push to main builds the standard installer in `.github/workflows/windows.yml`, from fresh, verified qpdf, FFmpeg and HEIC and AVIF helper fetches and freshly written notices. The workflow then:

1. plants values another app could keep in the menu's registry keys, with `scripts/check_explorer_menu.py --plant`: a default value that is a number, a default string longer than NSIS reads, and a named binary value. It refuses if any is there already, and runs only on a GitHub-hosted runner (`GITHUB_ACTIONS` and `RUNNER_ENVIRONMENT=github-hosted`): a fresh machine for one job, where nothing else writes those keys, so removing the values later cannot race another app. It records each value and each key it creates under `HKCU\Software\ConvertitMenuCheck` before writing it, so the record covers what was written even if a write fails or the run stops. It then installs silently with `/S /D=<folder>`;
2. runs `scripts/check_install.py` on that folder. It checks that `convertit.exe` and `uninstall.exe` are there, `LICENSE.txt` and `THIRD-PARTY-NOTICES.txt` match the repository's, and `pdf-engine`, `engine` and `heif-engine` hold exactly the pinned qpdf, FFmpeg and helper files with their sizes and SHA-256s. It then runs the installed engines: qpdf must report the pinned version and count the pages of a small PDF the script writes, FFmpeg must report its version and make two seconds of tone into a stereo MP3 that the installed FFprobe reads back, and the helper must report the pinned libheif version and decode a mirrored, rotated HEIC fixture into a file with a non-ASCII name;
3. runs `scripts/check_explorer_menu.py --present` on that folder: every file type has the menu entry, and its command starts the installed `convertit.exe`;
4. uninstalls silently, from a copy of the uninstaller run with `_?=` so the step waits for the whole uninstall, checks that the folder is gone, then runs `scripts/check_explorer_menu.py --absent --planted`: no menu entry is left, and every planted value, with the key that holds it, is kept as it was. The planted values are then removed. If any step fails, a last step runs `scripts/check_explorer_menu.py --unplant`. Both remove only what was recorded, and only a value still as it was written; a value changed since is left and reported;
5. uploads the installer and its `SHA256SUMS.txt` as the run's `convertit-installer-<commit>` artifact, kept for 14 days. These are unsigned test builds, not releases.

To run the same check on an installation of your own:

```powershell
py -3 -I scripts/check_install.py "$env:LOCALAPPDATA\Convertit"
py -3 -I scripts/check_explorer_menu.py --present "$env:LOCALAPPDATA\Convertit"
```

## Before an installer is shared

- Confirm the Microsoft Visual C++ runtime terms that come with qpdf (docs/licensing.md section 4).
- The offline clean-VM checklist in #28.
- The rest of FFmpeg's release gate (docs/architecture/ffmpeg-packaging.md section 8): the network-off test in a clean VM and the codec patent review.
