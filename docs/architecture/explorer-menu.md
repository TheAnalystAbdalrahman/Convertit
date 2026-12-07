# File Explorer menu

- Status: the classic menu entry ships in the per-user installer. The Windows 11 top-level entry is deferred until signing (#34); see the decision below.
- Tracking: #134

## What ships

| Part | Where | Notes |
|---|---|---|
| Single instance | `tauri-plugin-single-instance` in `src-tauri/src/main.rs` (#155) | A second start hands its arguments to the running Convertit, which comes to the front. |
| Files from the command line | `src-tauri/src/launch.rs` (#155) | Paths are made absolute against the launch's folder. Launches are gathered until none has come for 400 ms. The page is then told, takes them while an input tool shows, and checks them like a drop. |
| Menu entry | `src-tauri/windows/explorer-menu.nsh`, Tauri's `installerHooks` (#157) | **Convert with Convertit** under `HKCU\Software\Classes\SystemFileAssociations\.<type>\shell\Convertit` for MP4, M4A, WAV, JPG, JPEG, PNG, WebP and PDF. The command is `"<install folder>\convertit.exe" "%1"`, with `MultiSelectModel` `Player`. Uninstalling removes the entry. |
| Checks | `src-tauri/src/inputs.rs` test, `scripts/check_explorer_menu.py`, `.github/workflows/windows.yml` | The hook lists exactly the types Convertit opens. CI installs, checks every entry, uninstalls, and checks nothing is left. |

`SystemFileAssociations` adds to the menu of whichever app opens a type, without changing the default app. The installer is per user, so no administrator prompt appears.

## Windows 11 top-level menu: decision

Windows 11 shows registry verbs like ours only under **Show more options** (or Shift+right-click). A top-level entry needs:

1. **An `IExplorerCommand` handler.** This is a COM DLL that File Explorer loads, built for the same architecture as Explorer (x64, and Arm64 for Arm PCs). Handlers built on the older `IContextMenu` interface stay under Show more options.
2. **Package identity for Convertit.** Without converting to MSIX, Convertit would get it from a sparse package: an MSIX package that holds no binaries, points at the installed folder, and declares the command in its manifest.
3. **A signed and trusted sparse package.** Windows installs a package only if its signature is trusted, so it needs the same code-signing certificate as the 1.0 release.
4. **Installer and uninstaller changes.** The installer registers the package for the user, pointing at the install folder, and the uninstaller removes it.

**Decision: defer the top-level entry until the 1.0 release is signed (#34).** An unsigned test certificate would have to be trusted by hand on each PC, which a per-user installer must not ask of users. Until then, the classic entry above is the supported one.

**What the top-level handler would also fix.** An `IExplorerCommand` receives every selected item in one call. That would replace:
- one `convertit.exe` per selected file, which the 400 ms gathering in `launch.rs` handles;
- a per-type verb, which may not show at all when a selection mixes types (see below).

When #34 provides a certificate, a follow-up issue should cover:
- the handler, written in Rust with the `windows` crate (already in the dependency tree through Tauri);
- the sparse package manifest and its signing in CI;
- registration and removal in the NSIS hook, and CI checks of both.

## Not yet checked by hand

The CI job checks the registry, not Explorer itself. These need a person at a Windows 10 and a Windows 11 PC with the installed build:

- 1 file and 50 selected files open one window with every file, with Convertit closed and already running.
- A selection that mixes types, such as JPEG and PNG. Explorer may show a verb only when every selected type offers it.
- Unsupported types show no entry.
- Paths with spaces, non-Latin characters and over 260 characters.
- Files on network shares are skipped and counted, as in a drop, because Convertit takes local files only.
- Files inside a zip folder: Explorer may pass a temporary copy, or nothing.
- A moved install folder: the entry keeps the old path until Convertit is reinstalled.
