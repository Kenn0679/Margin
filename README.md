# Margin

A native Windows desktop shell layer: bar, Island, desktop widgets, Zen Rail and Settings. Pure Rust and Win32 (Direct2D/DirectWrite); no WebView2, Node or Tauri.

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
