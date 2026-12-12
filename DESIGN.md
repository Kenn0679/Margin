Mirror of .claude/DESIGN_FROZEN.md. Do not edit; on conflict the frozen file wins.

STATUS: FROZEN (2026-12-12, native UI: layout modes, edit widgets, settings window, dock)

# Margin design: "Ink"

Approved preview: `.claude/design/margin-ink.html`. Visual reference: familiardesktop.com (feel only; nothing copied).

## Principles
- Near-black, warm off-white, one red signal. No violet, no gradients on surfaces.
- Floating modules with space between them; no solid edge-to-edge bar.
- One theme, "Ink". It replaces Cozy, the old Glass theme and the five backdrop presets.

## User options (settings window, tray menu and config.toml)
| Option | Values | Default |
|---|---|---|
| Material | glass, solid | glass |
| Mode | dark, light | dark |
| Clock digits | inter, dot matrix | inter |
| Desktop widgets | on, off | on |
| Layout mode | canvas, zen_rail | canvas |
| Dock visibility | always_show, smart_hide, auto_hide | smart_hide |
| Dock monitor | primary, bottom_most | primary |

## Color tokens
| Token | Dark | Light | Role |
|---|---|---|---|
| solid | #121212 | #F4F4EF | module and island fill (solid) |
| glass | rgb(18 18 18 / .72) | rgb(244 244 239 / .78) | module and island fill (glass) |
| ink | #F1F1EC | #161615 | text, icons, dot digits |
| muted | #A6A6A0 | #55554F | secondary text on solid; on glass use ink |
| line | rgb(255 255 255 / .13) | rgb(0 0 0 / .12) | 1px module border, separators |
| accent | #E0402F | #E0402F | live dot, active workspace; never body text |

Glass note: glass is a translucent fill without blur, at the opacities above. Real per-module blur is not part of this design.

## Typography
- Inter 400/500/600: module text 12.5px/500, island 12px/600, widget clock in Inter tabular numbers.
- JetBrains Mono 400: status data 11.5px, island detail 11px. The bar clock pill is JetBrains Mono 13px (config value `inter` for clock digits means these plain digits; `dot matrix` is unchanged).
- Fonts are embedded in the app and rendered with DirectWrite, including Vietnamese; fallbacks Segoe UI and Consolas for other scripts.
- Dot matrix clock: own 3x5 grid, dot radius .44 of a cell, about 13px tall.

## Layout
- Bar thickness: `bar.height`, default 38. Window is transparent; only modules are painted.
- Module 28px thick, radius 10px, side padding 11px, 1px line border; 5px from the screen edge, 6px between modules.
- Zones: start, center, end (the existing modules_left / center / right).
- Left/right edges: zones stack top to bottom; modules are 28px wide; status text rotates (reading bottom-to-top on the left, top-to-bottom on the right) and truncates with an ellipsis; clock stacks HH over MM.
- Bar monitors: primary monitor only (default). A Primary / Secondary / Both choice comes later with the display options.
- Active app module: an icon-only pill, 46x28, radius 10, 1px line border; no window title text in the bar. A 16px app icon (sharp at the monitor's DPI) with a soft, low-opacity radial glow behind it tinted to the icon's dominant colour, and a 4px accent dot beside the icon. Hidden when no app window is active. Pointing at it for 250ms shows a floating tooltip "App Name · Window Title" (12px, one line, ellipsis, same fill and border, radius 8) next to the pill on the screen side: below on a top bar, above on a bottom bar, beside on a left or right bar. The tooltip is its own window, never clipped by the bar, and closes as soon as the pointer leaves or the pill hides. On left/right edges the pill is 28 wide x 46 tall with the dot below the icon.
- Island: a pill in line with the bar modules, centred on the primary monitor, above the bar and all windows: top 5px from the screen edge, height bar.height - 10 (28px by default), radius 10px on all corners, 1px line border on all sides, fill follows Material and Mode; hidden while a fullscreen app is on that monitor. Names: **Island** is any collapsed view, **Hover** is the open controls. The pointer hit-box of the collapsed Island reaches the screen edge, so the 5px gap above it counts.
  - Idle (no media session, no timer): when the primary bar is on the top edge, a pill about 128px wide with the red dot and the date "Fri 11 Dec"; pointing at it does nothing. When the bar is on another edge, hidden.
  - Playing: 190px wide with 18px cover art, title truncated with an ellipsis, and four bouncing accent equaliser bars (3px wide, 3px apart, up to 10px tall). It does not shrink.
  - Paused: the same, with the bars still and muted.
  - Later setting (not built): "show title and cover in the Island", default on; off gives a 64x18 equaliser-only pill (radius 9).
  - Hover (pointer on the Island while media is playing or paused): 360x132, radius 22px, opening downward from the same 5px line. 46px art (radius 10), title 13px/600, "artist · app" 12px muted, 3px progress line in accent with elapsed and total in JetBrains Mono 11px (display only, no seeking), then previous, play/pause, next (32x28 targets; disabled when the player does not allow it). Stays open at this size for as long as the pointer is inside it, updating in place through track changes; closes shortly after the pointer leaves. If the player really goes away, it shows "nothing playing" with the buttons disabled.
  - Missing cover art: a plain neutral square.
- App launcher: a floating panel 540px wide, centred horizontally on the monitor that has the active window, top at 22% of its height; radius 14px, 1px line border, fill follows Material and Mode (glass without blur). Opens with the global hotkey or the bar's search button; takes keyboard focus; Esc or clicking outside closes it.
  - Search field on top: 48px tall, search icon, 15px/500 text, placeholder "Search apps…", a 1px line separator below. It is a styled Windows EDIT control.
  - Results: rows 40px, up to 8 visible then scroll; 24px app icon, name 13px/600 truncated, source tag "App" or "Store" 11px muted at the right.
  - Selected row: soft line-colour fill, radius 8px, with a 3px accent bar at its left edge. Pointer hover selects.
  - States: "No apps match" 13px muted; "Indexing apps…" before the first index is ready; a failed launch shows one muted line and keeps the panel open.
  - No web search, suggestions or other content. No motion.
  - Bar search button: a 28px square module with a search icon, first in the start zone.
- Desktop widgets: Ink cards on the desktop (Clock, Weather, Now playing, System, Batteries, Focus timer, Notes), 320px wide at 100%, placed where the user last put them. They sit above the wallpaper and desktop icons and below every app window, and stay visible on Win+D. Radius 20px, padding 18px 20px, 1px line border, fill follows Material and Mode. Transparent areas never block desktop clicks.
  - Clock & date: time HH:mm in Inter 72px/600 tabular, line height 1; 8px below, an 8px accent dot and "Friday, 11 December" 15px/500 muted.
  - Now playing: 64px cover art (radius 10) beside title 16px/600 and "artist · app" 13px muted, both truncated; 3px accent progress line with elapsed and total in JetBrains Mono 11px (display only); previous, play/pause, next centred (44x36 targets, disabled when the player does not allow it). Hidden when nothing is playing or paused; same track-skip grace as the Island.
  - System monitor: label "System" 13px muted; two rows, CPU and RAM: name 13px/600, value in JetBrains Mono 11.5px (CPU percent; RAM used / total GB and percent), under each a 3px accent bar on a line-colour track. Usage only, no temperatures.
  - Batteries: label "Batteries" 13px muted; up to four columns of 56px rings (5px stroke, line-colour track), device icon in the centre, name 11px truncated and percent in JetBrains Mono under each. Arc accent when normal or charging (charging adds a small bolt), warn at 20% or less (warn #E8962B dark, #B96A0B light; widgets only). This PC first; without a battery its ring is the track only with the caption "Plugged in". Only connected Bluetooth devices that report a level; more than four wrap to a second row.
  - Focus timer: label "Focus", "Break" or "Long break" 13px muted with the round ("2 of 4") at the right; time MM:SS in Inter 48px/600 tabular; start/pause (accent play icon), reset and skip buttons centred (44x36). 25 / 5 minutes, 15 after every fourth focus round. A finished phase waits for Start and plays the Windows notification sound.
  - Focus timer in the Island: only while no media is playing or paused and the timer is running or just finished, the 190px Island shows the accent dot, the phase and the remaining time. Priority: media, then timer, then date.
  - Notes: label "Notes" 13px muted with the open count at the right; a checklist, rows 28px: 16px checkbox (accent when done), text 13px (done: muted, struck through), a remove button shown on hover or keyboard focus; up to 6 rows visible, then scroll. Below, a text field "Add a task" (13px, radius 10, 1px line, 2px accent focus ring); Enter adds. The text field is a styled Windows EDIT control so selection, clipboard and Vietnamese input are native.
  - Weather: city name 13px muted; temperature in Inter 48px/600 with a 40px line icon beside it; condition 15px/500; below, high and low in JetBrains Mono 11.5px. Without a city: "Set a city in config.toml" 13px muted. Offline: the last reading with its time in muted mono; none yet: "Weather unavailable".
  - Each widget can be switched on or off by itself; "Desktop widgets" stays the master switch.
  - No motion on widgets.
- Layout mode (`layout_mode`, default `canvas`): one of
  - Canvas: desktop widget cards are shown; the bar stays minimal (active app pill, Island, corner clock), so weather and system data are never shown twice.
  - Zen Rail: no desktop cards; compact chips for Weather, CPU/RAM and Battery sit in the end zone of the bar, before the clock. A chip is a bar module: icon plus value in JetBrains Mono 11.5px (weather icon and temperature; "CPU 12% · RAM 41%"; battery icon and percent, or a plug icon without a battery). On left/right edges the chip stacks icon over value. Chips are locked to the bar (no dragging or resizing) and each can be switched on or off in Settings.
  - Saved widget positions and sizes are kept while in Zen Rail and come back unchanged in Canvas.
- Edit Widgets (Canvas only): widgets are locked by default (View mode). Read-only cards (Clock, Weather, System, Batteries) let clicks through and never take focus; Notes, Now Playing and the Focus timer keep their controls. Edit mode starts from Settings, the bar's context menu or the hotkey (default Alt+E, configurable) and ends with the Done button or Esc.
  - Each card shows a 1px dashed accent border and a bottom-right resize handle (16px); a Done button (a 28px bar-style module) sits at the top centre of the work area.
  - Position and size snap to an 8px grid (Alt held: no snapping); cards keep a 12px margin from screen edges, the bar and the Dock. Positions saved before this rule stay until the card is moved.
  - Notes resizes freely from 240x160 to 520x440. Other cards resize in three steps, 100%, 125% and 150% of their size, scaling their content, so text never clips.
- Settings window: pure native (Rust and Win32, no web view), an ordinary focusable window 480px wide in Ink, opened from the tray and the bar's context menu. Rows: Layout mode (Canvas / Zen Rail), Edit widgets (button), Zen Rail chips (three checkboxes), Material (glass / solid), Mode (dark / light), Dock visibility (always show / smart hide / auto hide), Dock monitor (primary / bottom-most). Controls are real Win32 controls, owner-drawn in Ink, so keyboard and screen readers work; 2px accent focus ring. Changes apply at once and are written to config.toml.
- Dock: a floating pill centred at the bottom of the dock monitor's work area, 8px above it (so above the Windows taskbar or a bottom bar), 52px tall, radius 14, 1px line border, fill follows Material and Mode. Pinned apps, a 1px divider, then running apps; 32px icons, 6px apart; a 4px accent dot under the active app. Hover: the icon rises 2px and shows its name in a tooltip. Click launches or activates; right-click pins or unpins. Alongside the Windows taskbar, never replacing it. Slides in and out over 160ms. No window thumbnails, previews or magnification.
  - Dock visibility (`dock_visibility`, default `smart_hide`):
    - always_show: stays visible at the bottom of its monitor; normal or maximized windows do not hide it. It still hides while a true fullscreen app (video, game) is on that monitor. It renders cleanly above the bottom edge of the work area (no work-area reservation).
    - smart_hide: hides smoothly while the active window overlaps the dock's area; returns when uncovered, or when the pointer is pushed to the bottom edge under it. Hidden while a fullscreen app is on that monitor.
    - auto_hide: hidden unless the pointer is pushed to the bottom edge under it; hides again when the pointer leaves it. Hidden while a fullscreen app is on that monitor.
  - Stacked monitors: when the dock's bottom edge is shared with a monitor below, smart_hide and auto_hide need about 150ms of pointer rest in the bottom trigger strip before the dock expands, so moving between the monitors never flickers it.
  - Dock monitor (`dock_monitor`, default `primary`): primary, or bottom_most (the monitor reaching lowest on the desktop).
  - Both are in the Settings window (Dock section) and apply at once.
- Workspaces and system status appear in the preview as future modules; they are not part of the current scope.

## States and motion
- Focus ring: 2px accent, 2px offset.
- Island size changes ease in 220ms; equaliser bars loop while playing. Under prefers-reduced-motion both are off. Switching the active app crossfades the app pill's icon and glow with a slight scale-in over 120ms; off under reduced motion (Windows "show animations" off). The Dock slides in and out over 160ms and its hovered icon rises 2px; off under reduced motion. No other motion.
