# Margin

A lightweight, native Windows 10/11 desktop shell layer built with **pure Rust, Win32, Direct2D, DirectWrite, and Direct3D 11** — no WebView2, no Electron, no Node.js runtime.

Margin brings together a minimal **Topbar**, **Media Island & 11-tab Island Panel**, **Floating App Dock**, **Desktop Widgets / Zen Rail**, **App Launcher**, and **Static / Live Wallpapers** under one cohesive **Ink** design system (neutral dark/light glass & solid surfaces, `1px` hairlines, Ink Red accent, Inter & JetBrains Mono).

> **A quick note on how this project is built:**
> Margin is **vibe-coded** (built iteratively with AI coding agents) and actively profiled/optimized for real daily use on Windows. Because it is a personal, fast-moving project, feel free to **clone, fork, and customize** it however you like. If you run into a bug, weird multi-monitor edge case, or have an optimization idea, please **open an Issue or a Pull Request** so we can fix and improve it together.

---

## Inspiration & Attribution

Margin takes major functional inspiration from **[PixelPerch](https://github.com/Rover1218/PixelPerch)** (MIT, by Rover1218) — especially the **Island Panel** tab workflows, **Dock** parity (sizing, full-width stretch, taskbar pin sync, slot retention, rounded flyout menus), and per-app audio control — and **personalizes** them into Margin's own Ink aesthetic, native Win32/Direct2D architecture, and safety guard (`margin-guard`). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full license attribution.

---

## What's Inside

- **Topbar & Zen Rail** — Dockable on any screen edge (`top`, `bottom`, `left`, `right`) with active-app pill, embedded Windows system tray drawer, native audio output/input & volume popover, clock (click for Quick Settings), and optional Zen Rail telemetry chips.
- **Media Island & Island Panel** — Compact top pill that expands into a 540×470 panel with an icon tab strip (with hover tooltips and scroll-wheel switching):
  - *Music* (controls, lyrics, per-app volume), *Search*, *Widgets*, *Notes & Todo*, *Calendar*, *Clipboard*, *File Shelf*, *Quick Controls*, *Task Manager*, *Screen Time*, and *Tools*.
- **Floating App Dock** — Configurable edge, height (`32–72px`), icon scale (`100–150%`), edge gap (`0–24px`), `fit` or `full`-width mode, multi-monitor support (`primary`, `secondary`, `bottom_most`, `active`, `all`), live DWM window previews, drag-and-drop pinning, rounded Ink flyout menus (app actions, window picker, overflow, two-click Power menu, Dock menu), and optional Windows taskbar hiding.
- **Desktop Widgets & Edit Mode (`Alt+E`)** — Clock, Weather, System, Batteries, Now Playing, Focus Timer, and Notes (uses native Win32 `EDIT` controls so Vietnamese IME / UniKey works reliably).
- **App Launcher (`Alt+Space`)** — Fast local index across Start Menu, Desktop, AppsFolder, and game shortcuts.
- **Wallpaper Engine** — Static wallpapers (Windows background or online feeds: Wallhaven, Bing Daily, Picsum) plus opt-in **Live Wallpaper** (D3D11 **Ink Shaders**: *Topographic*, *Ink Embers*, *Audio Waves*; or local **MP4/WebM** via Windows Media Foundation) rendered behind desktop icons and automatically paused when the desktop is covered or locked.
- **Crash-Safe Guard (`margin-guard.exe`)** — Runs alongside `margin-core.exe` to automatically restore the Windows taskbar and AppBar work area if Margin ever exits unexpectedly.

---

## Resource Usage & Benchmarks

Measured on Windows 11 with [scripts/measure-wallpaper.ps1](scripts/measure-wallpaper.ps1) (`margin-core.exe` + `margin-guard.exe`, hot-switching `[wallpaper] mode` between `static` and `ink_shader:topographic` at 30 FPS cap):

| Metric | Static Wallpaper | Live Wallpaper (`ink_shader:topographic`) | Delta |
|---|---:|---:|---:|
| **CPU %** | `0.06%` | `0.08%` | `+0.02%` |
| **RAM — Private Working Set (avg / peak)** | `80.03 MB` / `80.03 MB` | `73.79 MB` / `82.96 MB` | `-6.24 MB` / `+2.93 MB` |
| **RAM — Private Bytes / Commit (avg)** | `203.91 MB` | `166.30 MB` | `-37.61 MB` |
| **GPU Total / 3D / Video Decode** | `0.15%` / `0.15%` / `0.00%` | `0.45%` / `0.42%` / `0.00%` | `+0.30%` / `+0.27%` / `0.00%` |
| **Dedicated VRAM / Shared GPU Mem** | `120.56 MB` / `28.71 MB` | `87.91 MB` / `16.64 MB` | `-32.65 MB` / `-12.07 MB` |
| **Threads / Handles** | `61 / 1479` | `76 / 1514` | `+15 / +35` |

> *Notes:* Numbers vary by monitor resolution, DPI, GPU driver, and whether live wallpaper uses a lightweight Ink Shader vs a 1080p/4K MP4/WebM video. DXGI/Direct2D also releases buffers lazily after mode switches.

### Measure on Your Own Machine

Two read-only / auto-restoring PowerShell scripts are included in `scripts/`:

```powershell
# 1. Compare Static vs Live Wallpaper (automatically restores your config.toml afterwards)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1

# Compare Static vs a local MP4/WebM video wallpaper
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1 -LiveMode video -VideoPath "C:\Videos\loop.mp4" -Duration 20

# Measure your current state without touching config.toml (optional JSON export)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1 -NoSwitch -Duration 10 -OutJson .\usage.json

# 2. General process tree RAM/CPU snapshot or long-running memory soak test
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure.ps1 -Cpu 10
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure.ps1 -Soak 60
```

---

## Getting Started

### Prerequisites

- **Windows 10 or Windows 11** (x64)
- **Rust MSVC toolchain** (`x86_64-pc-windows-msvc`)
- **Visual Studio C++ Build Tools** (for MSVC `link.exe`)
- No Node.js, pnpm, WebView2 SDK, or external resource compiler is required.

### Build & Run

```powershell
git clone https://github.com/<your-username>/Margin.git
cd Margin

# Build release binaries (margin-core.exe + margin-guard.exe)
cargo build --release --workspace

# Run unit tests & lint checks
cargo test -p margin-core --bin margin-core
cargo clippy --workspace --all-targets -- -D warnings
```

The compiled binaries are placed in `target/release/`:
- `target/release/margin-core.exe`
- `target/release/margin-guard.exe`

**Important:** Keep `margin-core.exe` and `margin-guard.exe` in the **same directory** when running or copying them, so `margin-core` can spawn `margin-guard` for taskbar/work-area crash protection.

---

## Configuration & Shortcuts

- **Config & user data:** `%USERPROFILE%\.margin\config.toml` and `notes.json` (hot-reloaded automatically on save)
- **Logs:** `%LOCALAPPDATA%\margin\logs\core.log`
- **Design spec:** [DESIGN.md](DESIGN.md) (mirrored from `.claude/DESIGN_FROZEN.md`)

### Default Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+F10` | Open **Margin Settings** (also reachable via tray icon, Topbar/Dock menu, or Launcher) |
| `Alt+Space` | Open **App Launcher** |
| `Alt+E` | Toggle **Edit Widgets** mode (Canvas layout) |
| `Alt+B` | Temporarily reveal Dock & Topbar over borderless fullscreen apps |

### Wallpaper Setup

Open **Settings → Wallpaper**:
- **Static:** Choose Windows background or an online feed (*Wallhaven*, *Bing Daily*, *Picsum*).
- **Ink Shader:** Choose *Topographic*, *Ink Embers*, or *Audio Waves*, then click **Apply**.
- **Local Video:** Pick an `.mp4` (H.264 recommended) or `.webm` file, wait for the file check to report **Ready**, then click **Apply**.

### Emergency Recovery

If you ever terminate Margin forcefully while taskbar hiding is enabled and want to manually restore the Windows taskbar and desktop work area:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\emergency-reset.ps1
```

---

## Contributing

Margin is built in the open as an experimental, vibe-coded native Windows shell. Forking, tinkering, and adapting it to your own setup are strongly encouraged!

- **Found a bug or crash?** Open an **Issue** with your Windows version, monitor/DPI setup, and the tail of `%LOCALAPPDATA%\margin\logs\core.log`.
- **Want to fix something or optimize performance?** Feel free to open a **Pull Request** — please run `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test -p margin-core --bin margin-core` before submitting.
