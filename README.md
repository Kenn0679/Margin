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

## Live wallpaper

Open **Settings → Wallpaper**. Choose **Ink Shader** for an animated Topographic, Ink Embers or Audio Waves background. To use an MP4 or WebM, choose **Local Video** and then **Choose local video…**. When the preview reports Ready, select **Apply**. Windows Media Foundation handles decoding. MP4 with H.264 is the most compatible choice. Margin reads the video from its original location.

Use **Apply to display** to choose one screen or **All displays**. Each screen keeps its own wallpaper assignment and video loop. To set a local still picture, choose **Static → Windows**, apply it, then open **Windows Background settings** and assign the picture there.

Live wallpaper is optional. Choose **Static → Windows**, then **Apply**, to return to the Windows desktop picture and stop the wallpaper renderer. Margin renders live backgrounds under desktop icons with Direct3D 11 and pauses them when the session is locked or the desktop is covered.

## Open Margin Settings

Press **Ctrl+Alt+F10**, or press **Alt+Space**, type **Margin Settings**, and press **Enter**. You can also click the Margin tray icon or choose **Settings…** from the Topbar or Dock launcher context menu. Change the key in **Settings → Shortcuts & Location → Open Settings**. Config and log folders are under **About → Diagnostics**.

## Live test

`NATIVE_UI_HANDOVER_REPORT.md`, Part 7: how to swap the new build in, roll back, measure RAM, processes and CPU, and the checklist.
