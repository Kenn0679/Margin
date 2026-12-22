<div align="center">
  <br />
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="branding/logo/margin-lockup-horizontal-ink-on-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="branding/logo/margin-lockup-horizontal-ink.svg" />
    <img alt="Margin" src="branding/logo/margin-lockup-horizontal-ink.svg" width="320" />
  </picture>
  <br /><br />
  <p><strong>A lightweight, native Windows 10/11 desktop shell built with pure Rust, Win32, Direct2D, and Direct3D 11.</strong></p>
  <p>Topbar & Zen Rail · Media Island & 11-Tab Panel · Floating App Dock · Desktop Widgets · App Launcher · Live Wallpapers</p>

  <p>
    <img alt="Platform: Windows 10/11 x64" src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-121215?style=flat-square&logo=windows&logoColor=F4F4F6" />
    <img alt="Language: Rust" src="https://img.shields.io/badge/Stack-Rust%20%C2%B7%20Win32%20%C2%B7%20Direct2D%20%C2%B7%20D3D11-121215?style=flat-square&logo=rust&logoColor=EF4444" />
    <img alt="Zero WebView2" src="https://img.shields.io/badge/Runtime-Zero%20WebView2%20%C2%B7%20Zero%20Electron-EF4444?style=flat-square" />
    <img alt="Tests" src="https://img.shields.io/badge/Unit%20Tests-340%2B%20passing-121215?style=flat-square" />
    <img alt="License: PolyForm Noncommercial 1.0.0" src="https://img.shields.io/badge/License-PolyForm%20Noncommercial%201.0.0-121215?style=flat-square" />
  </p>

  <p>
    <a href="#features">Features</a> &nbsp;·&nbsp;
    <a href="#benchmarks--resource-usage">Benchmarks</a> &nbsp;·&nbsp;
    <a href="#architecture">Architecture</a> &nbsp;·&nbsp;
    <a href="#quick-start">Quick Start</a> &nbsp;·&nbsp;
    <a href="#configuration--shortcuts">Configuration</a> &nbsp;·&nbsp;
    <a href="#safety--recovery">Recovery</a> &nbsp;·&nbsp;
    <a href="#contributing">Contributing</a>
  </p>
</div>

---

> [!NOTE]
> **Built openly by vibe-coding & real-world optimization.**
> Margin is a personal, vibe-coded project built iteratively with AI coding agents and actively profiled for daily use on Windows 11. As long as your use is **non-commercial** (personal use, learning, research, open tinkering), you are completely free to **clone, fork, and customize** it for your own desktop. If you run into a bug, multi-monitor quirk, or have an optimization idea, please **open an Issue or a Pull Request** — every fix and improvement is appreciated.

---

## Why Margin?

| | |
|---|---|
| **Pure Native Stack** | Written in **100% Rust + Win32 + Direct2D / DirectWrite + D3D11**. No WebView2, no Electron, no Node.js runtime. Heavy GPU and Media Foundation DLLs (`d3d11`, `mfplat`, `mfreadwrite`) are **delay-loaded** so Static mode keeps RAM minimal. |
| **Cohesive Ink Design System** | Every surface follows one strict visual spec ([DESIGN.md](DESIGN.md)): neutral Dark (`#111114` / `#121215`) & Light (`#F8F8FA` / `#FFFFFF`) glass/solid surfaces, `1px` hairlines, Ink Red (`#EF4444` / `#E11D48`) signal accents, **Inter** & **JetBrains Mono**. |
| **Frosted or Liquid Glass** | Settings, Appearance, Glass effect. Liquid Glass refracts windows, static wallpaper, Local Video and Ink Shader behind the Dock, Island and panels when a backdrop frame is available. Frosted is the default and the fallback while a live wallpaper is paused or its frame is unavailable. |
| **Crash-Safe Taskbar Guard** | `margin-core.exe` spawns a tiny companion watchdog (`margin-guard.exe`). If Margin ever crashes or is killed while hiding the Windows taskbar or reserving AppBar space, `margin-guard` restores your desktop automatically. |
| **Multi-DPI & IME Friendly** | Per-Monitor DPI v2 across mixed-DPI multi-monitor setups, plus native Win32 `EDIT` popups for text fields so Vietnamese IMEs (**UniKey**, Windows Telex) work without composition glitches. |

---

## Features

### Topbar & Zen Rail
- Dockable on any screen edge (`top`, `bottom`, `left`, `right`) with automatic fullscreen hiding.
- Active-app pill, embedded **Windows System Tray** drawer (with legacy + Windows 11 XAML UIA fallback), native **Audio** output/input switcher & volume popover, and clickable **Clock** (`Win+A` Quick Settings).
- **Zen Rail** mode replaces floating desktop cards with compact inline telemetry chips (Weather, CPU/RAM, Batteries) right inside the bar.

### Media Island & 11-Tab Island Panel
- Collapsed pill at the top edge with smooth spring expansion, playback controls, and OSD toasts.
- Expands into a `540×470` Ink panel with a centered icon tab strip (hover tooltips + mouse-wheel switching):

| Tab | Capabilities |
|---|---|
| **Music** | Playback controls, album art, wave seek bar, synced lyrics (`lrclib.net` opt-in), per-app Core Audio volume |
| **Search** | Instant unified search across apps, files, and calculator |
| **Widgets** | Compact Weather forecast, system telemetry, and focus countdown tiles |
| **Notes & Todo** | Quick capture notes and checklist items with native IME input |
| **Calendar** | Monthly grid with local reminders and `.ics` feed support |
| **Clipboard** | History with kind filters, pin protection, and privacy marker respect |
| **File Shelf** | Drag-and-drop staging shelf for moving files between windows |
| **Quick Controls** | Click-to-set volume, brightness, and audio output switching |
| **Notifications** | Windows toast inbox, inline details, individual dismiss and confirmed Clear all |
| **Screen Time** | Daily foreground app usage breakdown |
| **Tools** | Built-in quick utilities (screen capture, image conversion, calculator) |

Notifications is enabled by default and can be toggled under **Settings → Desktop → Island tabs and popups**. Margin loads a legacy `task_manager` entry as Notifications in the same position, keeping any Notifications entry already present. The Dock still offers **End task** with confirmation. Notification Station uses the unpackaged Windows listener and keeps toasts in RAM. An Island toast opens the matching row. Selecting the row reveals its full detail and an **Open app** action. See [the milestone plan](NOTIFICATION_STATION_PLAN.md) for platform behavior and verification.

**Hide Windows banners** (off by default) turns off the Windows banner for each app Margin lists, so only the Island card shows; turning the switch off or quitting Margin puts the banners back.

**Known limits.** The first toast from a new app still shows a Windows banner, and if Margin crashes banners stay off until it runs again. **Show during Do Not Disturb** controls the Island card and defaults to on. First access from Unspecified or Denied, live permission revocation and regrant, and real Windows lock and unlock are still unverified.

See the [NS5 verification report](NATIVE_UI_HANDOVER_REPORT.md#notification-station-ns5--windows-qa) for the two-display fullscreen matrix, working-set measurements, and Windows permission checks.

### Floating App Dock
- **Flexible Layout:** Place on any of the 4 edges (`bottom`, `top`, `left`, `right`), tune height (`32–72px`), icon scale (`100–150%`), edge gap (`0–24px`), and `fit` or `full`-width mode.
- **Multi-Monitor Ready:** Supports `primary`, `secondary`, `bottom_most`, `active` (follows foreground/cursor with dwell), and `all` (one Dock per monitor).
- **Rich Interactions:** Live DWM window thumbnail previews on hover, drag-and-drop pinning & open-with, Squirrel (`Update.exe` / `app-<ver>`) & virtual-desktop cloak awareness, and **rounded Ink flyout menus** (App actions, Window picker, More overflow, two-click **Power** confirmation in place, and Dock menu).
- **Optional Taskbar Replacement:** Cleanly hides the Windows taskbar while active and restores it on exit or crash via `margin-guard`.

### Desktop Widgets & App Launcher
- **Canvas Widgets (`Alt+E` to edit/resize on an 8px grid):** Clock, Weather, System, Batteries, Now Playing, Focus Timer, and Notes.
- **App Launcher (`Alt+Space`):** Fast local index covering Start Menu, Desktop, Store/AppsFolder, and game shortcuts (`.lnk` / `.url`).

### Static & Live Wallpaper Engine
- **Static Mode:** Use your native Windows wallpaper or built-in online feeds (*Wallhaven*, *Bing Daily*, *Picsum*).
- **Live Mode (Opt-in):**
  - **Ink Shaders (D3D11):** *Topographic*, *Ink Embers*, and *Audio Waves*.
  - **Local Video:** Hardware-decoded `.mp4` (H.264 recommended) or `.webm` via Windows Media Foundation with per-display assignment.
  - Rendered behind desktop icons and **automatically paused** when the desktop is covered or locked.

---

## Benchmarks & Resource Usage

Measured on Windows 11 with [scripts/measure-wallpaper.ps1](scripts/measure-wallpaper.ps1) across `margin-core.exe` + `margin-guard.exe`, hot-switching `[wallpaper] mode` between `static` and `ink_shader:topographic` (30 FPS cap):

| Metric | Static Wallpaper | Live (`ink_shader:topographic`) | Delta |
|---|---:|---:|---:|
| **CPU %** | `0.06%` | `0.08%` | `+0.02%` |
| **RAM — Private Working Set (avg / peak)** | `80.03 MB` / `80.03 MB` | `73.79 MB` / `82.96 MB` | `-6.24 MB` / `+2.93 MB` |
| **RAM — Private Bytes / Commit (avg)** | `203.91 MB` | `166.30 MB` | `-37.61 MB` |
| **GPU Total / 3D / Video Decode** | `0.15%` / `0.15%` / `0.00%` | `0.45%` / `0.42%` / `0.00%` | `+0.30%` / `+0.27%` / `0.00%` |
| **Dedicated VRAM / Shared GPU Mem** | `120.56 MB` / `28.71 MB` | `87.91 MB` / `16.64 MB` | `-32.65 MB` / `-12.07 MB` |
| **Threads / Handles** | `61 / 1479` | `76 / 1514` | `+15 / +35` |

> *Results vary by resolution, DPI, GPU driver, and shader vs 1080p/4K video decoding. DXGI/Direct2D also releases buffers lazily after mode transitions.*

### Benchmark on Your Own Machine

```powershell
# Compare Static vs Ink Shader (hot-switches config.toml and restores it automatically)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1

# Compare Static vs a local MP4/WebM video wallpaper
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1 -LiveMode video -VideoPath "C:\Videos\loop.mp4" -Duration 20

# Measure your current session without modifying config.toml (+ optional JSON export)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure-wallpaper.ps1 -NoSwitch -Duration 10 -OutJson .\usage.json

# General process-tree RAM/CPU snapshot or long-running memory soak test
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure.ps1 -Cpu 10
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\measure.ps1 -Soak 60
```

---

## Architecture

```text
Margin/
├── src-tauri/                  # margin-core.exe — Native Win32/Direct2D/D3D11 shell
│   ├── src/
│   │   ├── bar.rs, rail.rs     # Topbar, Zen Rail chips & shared DismissHooks
│   │   ├── island.rs           # Media Island & 11-tab Island Panel
│   │   ├── dock.rs, dock_*.rs  # Floating Dock, rounded Ink flyouts, DWM previews, drag & drop
│   │   ├── wallpaper/          # D3D11 Ink Shaders, Media Foundation video & online feeds
│   │   ├── ui/                 # Direct2D Painter, DirectWrite fonts, Ink tokens, panels, gallery
│   │   └── settings.rs         # Native Win32/D2D Settings window
│   └── build.rs                # App icon, DPI v2 manifest & /DELAYLOAD for D3D11/MF
├── src-guard/                  # margin-guard.exe — Out-of-process taskbar & AppBar watchdog
├── scripts/                    # Benchmark (measure*.ps1) & emergency-reset.ps1
├── branding/                   # Ink vector marks, lockups & app icons
└── DESIGN.md                   # Canonical Ink design specification
```

---

## Quick Start

### Install from GitHub Releases

Download the `-win64-setup.exe` installer and its matching `.sha256` file from [GitHub Releases](https://github.com/Kenn0679/Margin/releases).

> [!IMPORTANT]
> Windows may show **Windows protected your PC** when you first run the installer. Margin does not currently have a code-signing certificate, so the installer is unsigned.

```powershell
Get-FileHash .\Margin-v0.2.0-win64-setup.exe -Algorithm SHA256
```

Compare the printed hash with the hash in the matching `.sha256` file. If they match and the installer came from the official release, select **More info → Run anyway** if SmartScreen shows the warning. If the hashes differ, discard the download and download it again from GitHub Releases.

### Build prerequisites

- **Windows 10 or Windows 11** (`x86_64`)
- **Rust MSVC toolchain** (`x86_64-pc-windows-msvc`)
- **Visual Studio C++ Build Tools** (for MSVC `link.exe`)
- **npm**, only to download the Inter and JetBrains Mono font files once before the first build. The fonts are compiled into the binary, so the built app and the installer need no Node.js and no installed fonts.
- *No WebView2 SDK or external resource compiler is needed.*

### Build, Test & Run

```powershell
git clone https://github.com/Kenn0679/Margin.git
cd Margin

# Fetch the fonts into node_modules/ (installing them in Windows is not enough)
npm install --prefix . --no-save @fontsource/inter@5.3.1 @fontsource/jetbrains-mono@5.3.1

# Build optimized release binaries
cargo build --release --workspace

# Run unit tests & lint checks
cargo test -p margin-core --bin margin-core
cargo clippy --workspace --all-targets -- -D warnings
```

Outputs are written to `target/release/`:
- `target/release/margin-core.exe`
- `target/release/margin-guard.exe`

> [!IMPORTANT]
> Always keep **`margin-core.exe`** and **`margin-guard.exe`** in the **same folder** when running or moving them so crash recovery remains active.

---

## Configuration & Shortcuts

- **Config & data:** `%USERPROFILE%\.margin\config.toml` and `notes.json` (hot-reloaded on save)
- **Logs:** `%LOCALAPPDATA%\margin\logs\core.log`

### Default Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+F10` | Open **Margin Settings** *(also available via Tray icon, Topbar/Dock menu, or Launcher)* |
| `Alt+Space` | Open **App Launcher** |
| `Alt+E` | Toggle **Edit Widgets** mode (Canvas layout) |
| `Alt+B` | Temporarily reveal Dock & Topbar over borderless fullscreen apps |
| `Alt+1..9` | Open **Island Panel** on the Nth enabled tab (switches tabs when already open) |
| `Ctrl+Alt+1..9` *(opt-in)* | Activate the Nth Dock app (`Ctrl+Alt+Shift+1..9` for a new window; enable via `[dock] number_hotkeys`, note AltGr on international layouts) |

<details>
<summary><strong>Sample <code>config.toml</code> snippet (Dock &amp; Wallpaper)</strong></summary>

```toml
[dock]
enabled = true
edge = "bottom"                 # bottom | top | left | right
width = "fit"                   # fit | full
height = 52                     # 32..=72
icons = 100                     # 100..=150 (%)
gap = 8                         # 0..=24 (0 when width = "full")
visibility = "smart_hide"       # always_show | smart_hide | auto_hide
monitor = "primary"             # primary | secondary | bottom_most | active | all
hide_windows_taskbar = true
show_launcher_button = true
show_power_button = true

[wallpaper]
mode = "static"                 # static | ink_shader | video
shader_preset = "topographic"   # topographic | ink_embers | audio_waves
video_path = ""                 # local MP4 (H.264) or WebM
fps_cap = 30
source = "local"                # local | wallhaven | bing_daily | picsum
section = "daily"               # Wallhaven: daily | calm | nature | space
```

</details>

---

## Safety & Recovery

Margin hides the Windows taskbar and reserves AppBar space only after recording its state for `margin-guard.exe`. If you ever force-kill both processes or want to manually reset your desktop work area and taskbar:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\emergency-reset.ps1
```

---

## Inspiration & Attribution

Margin draws major inspiration from **[PixelPerch](https://github.com/Rover1218/PixelPerch)** (MIT, by Rover1218) — particularly the Island Panel tab workflows, Dock parity (sizing, full-width stretch, taskbar pin sync, slot retention, rounded flyout menus), and per-app audio control — and personalizes them into Margin's Ink design system and native Win32/Direct2D stack.

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for full license text and adapted module details.

---

## License

Margin is licensed under the **[PolyForm Noncommercial License 1.0.0](LICENSE)** (`Copyright (c) 2026 Kenn0679`).

- **Non-commercial use:** You are free to **clone, fork, modify, build, and use** Margin for any non-commercial purpose (personal desktop use, learning, research, open tinkering) and submit Pull Requests.
- **Commercial use:** Selling, redistributing for profit, or using Margin for commercial purposes requires prior written permission.
- **Third-party code:** Adapted components from PixelPerch remain under their original MIT license (see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)).

---

## Contributing

Forks, experiments, bug reports, and Pull Requests are all welcome!

1. **Reporting a bug:** Open an [Issue](https://github.com/Kenn0679/Margin/issues) with your Windows version, monitor/DPI setup, and the tail of `%LOCALAPPDATA%\margin\logs\core.log`.
2. **Submitting a PR:** Fork the repo, make your changes, and verify before opening a PR:
   ```powershell
   cargo check --workspace --all-targets
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test -p margin-core --bin margin-core
   ```
