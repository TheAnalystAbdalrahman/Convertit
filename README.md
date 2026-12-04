# Convertit

Convertit is an offline desktop file toolkit under development. This scaffold opens a single desktop window and lets you verify the connection between React and Rust.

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

To type-check and bundle the frontend, run `npm run build`. To compile the desktop executable with embedded frontend assets, run `npm run tauri -- build --no-bundle`. The executable is `src-tauri/target/release/convertit.exe`.
