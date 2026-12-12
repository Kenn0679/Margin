# Margin

A native Windows desktop shell layer: bar, Island, desktop widgets, Zen Rail, Settings, the App Launcher (Alt+Space) and a floating App Dock. Pure Rust and Win32 (Direct2D/DirectWrite); no WebView2, Node or Tauri.

## Build

Requirements: Windows 10 or 11, the Rust MSVC toolchain (`x86_64-pc-windows-msvc`) and the Visual Studio C++ build tools (for the linker). No resource compiler, Node or pnpm is needed.

```powershell
cargo build --release   # builds margin-core.exe and margin-guard.exe
cargo test --release    # unit tests; also writes off-screen renders to target/ui-gallery/
cargo clippy --release --workspace --all-targets
```

Output: `target/release/margin-core.exe` and `target/release/margin-guard.exe`. Keep both in the same folder: `margin-core` starts `margin-guard`, which puts the taskbar space back if Margin crashes.

`src-tauri/build.rs` embeds the app icon (resource 32512), the application manifest (Common Controls v6, per-monitor DPI v2) and version info.

## Data

Unchanged from earlier builds: `config.toml` and `notes.json` in `%USERPROFILE%\.margin\`, logs in `%LOCALAPPDATA%\margin\logs\`. The tray menu opens the config file and the logs folder.

## Dock

`[dock]` in `config.toml`: `enabled` (default true), `visibility` = `always_show` | `smart_hide` (default) | `auto_hide`, `monitor` = `primary` (default) | `bottom_most`, and an optional `pinned` list of launcher app names (without it the 6 most-launched apps are pinned). Visibility and monitor are also in Settings. Right-click an icon to pin or unpin it.

## Live test

`NATIVE_UI_HANDOVER_REPORT.md`, Part 7: how to swap the new build in, roll back, measure RAM, processes and CPU, and the checklist.
