# File Explorer menu

- Status: the classic menu entry ships in the per-user installer. The Windows 11 top-level entry is deferred until signing (#34); see the decision below.
- Tracking: #134

## What ships

| Part | Where | Notes |
|---|---|---|
| Single instance | `tauri-plugin-single-instance` in `src-tauri/src/main.rs` (#155) | A second start hands its arguments to the running Convertit, which comes to the front. |
| Files from the command line | `src-tauri/src/launch.rs` (#155) | Paths are made absolute against the launch's folder. Launches are gathered until none has come for 400 ms. The page is then told, takes them while an input tool shows, and checks them like a drop. |
| Menu entry | `src-tauri/windows/explorer-menu.nsh`, Tauri's `installerHooks` (#157) | **Convert with Convertit** under `HKCU\Software\Classes\SystemFileAssociations\.<type>\shell\Convertit` for MP4, MOV, MKV, WebM, M4A, WAV, JPG, JPEG, PNG, WebP, HEIC, HEIF, AVIF and PDF. The command is `"<install folder>\convertit.exe" "%1"`, with `MultiSelectModel` `Player`, so the entry shows for up to 100 selected files; Windows hides a registry verb for more. Uninstalling removes the entry, and then the `shell` and `.<type>` keys only if they hold no subkeys and no values of any type. |
| Checks | `src-tauri/src/inputs.rs` test, `scripts/check_explorer_menu.py`, `.github/workflows/windows.yml` | The hook lists exactly the types Convertit opens. CI installs, checks every entry, uninstalls, and checks nothing is left. |

`SystemFileAssociations` adds to the menu of whichever app opens a type, without changing the default app. The installer is per user and the hook writes only under `HKCU`, so it is meant to need no administrator prompt. CI runs it silently on an administrator account, so that is not yet checked (see below).

## Windows 11 top-level menu: decision

Windows 11 shows registry verbs like ours only under **Show more options** (or Shift+right-click). A top-level entry needs:

1. **An `IExplorerCommand` handler.** This is a COM DLL that File Explorer loads, built for the same architecture as Explorer (x64, and Arm64 for Arm PCs). Handlers built on the older `IContextMenu` interface stay under Show more options.
2. **Package identity for Convertit.** Without converting to MSIX, Convertit would get it from a sparse package: an MSIX package that holds no binaries and declares the command in its manifest. The manifest allows external content, and the installed folder is given when the package is registered.
3. **A signed and trusted sparse package.** Windows installs a package only if its signature is trusted, so it needs the same code-signing certificate as the 1.0 release.
4. **Installer and uninstaller changes.** The installer registers the package for the user, pointing at the install folder, and the uninstaller removes it.

**Decision: defer the top-level entry until the 1.0 release is signed (#34).** A self-signed test certificate would have to be trusted by hand on each PC, which a per-user installer must not ask of users. Until then, the classic entry above is the supported one.

**What the top-level handler would also fix.** The registry entry is hidden when more than 100 files are selected, because Windows limits a registry verb with `MultiSelectModel` `Player` to 100 items; a COM verb such as an `IExplorerCommand` has no such limit. An `IExplorerCommand` also receives every selected item in one call. That would replace one `convertit.exe` per selected file. The 400 ms gathering in `launch.rs` joins those starts only while each follows the last within 400 ms, so a large selection may arrive as more than one batch, and the later batch replaces the earlier one (see below). Registered for all files and filtering the selection itself, the handler would also not depend on how Explorer treats per-type verbs in a mixed selection; registered per type, it would.

When #34 provides a certificate, a follow-up issue should cover:
- the handler, written in Rust with the `windows` crate (already in the dependency tree through Tauri);
- the sparse package manifest and its signing in CI;
- registration and removal in the NSIS hook, and CI checks of both.

## Not yet checked by hand

The CI job checks the registry, not Explorer itself. These need a person at a Windows 10 and a Windows 11 PC with the installed build:

- 1 file and 50 selected files open one window with every file, with Convertit closed and already running.
- 100 selected files: whether every file arrives in one batch, and how long it takes. With 101, the entry should not appear.
- A selection that mixes types Convertit opens, such as JPEG and PNG, and one that adds a type it does not, such as JPEG and TXT. Explorer may show a per-type verb only for the type that was right-clicked, or only when every selected type offers it.
- Unsupported types show no entry.
- Paths with spaces, non-Latin characters and over 260 characters.
- Files on network shares are skipped and counted, as in a drop, because Convertit takes local files only.
- Files inside a zip folder: Explorer may pass a temporary copy, or nothing.
- A moved install folder: the entry keeps the old path until Convertit is reinstalled. Uninstalling from the moved folder may leave the old entry, because the uninstaller removes only an entry that names its own folder.
- Installing and uninstalling as a standard user, interactively: no administrator prompt appears.
