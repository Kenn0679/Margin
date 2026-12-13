Mirror of .claude/DESIGN_FROZEN.md. Do not edit; on conflict the frozen file wins.

STATUS: FROZEN (2026-12-13, neutral Ink, compact desktop widgets, native Settings, taskbar replacement, Dock shortcut and identity matching, Topbar tray and Quick Settings)

# Margin design: "Ink"

## Mandatory Design Governance (Ink Design System)

1. **Read Design Spec First.** Read .claude/DESIGN_FROZEN.md in full before designing, modifying, or implementing any UI surface, widget, visual token, layout rule, or user-facing feature. It is the canonical specification.
2. **Strict Ink Tokens Only.** Use the locked Ink tokens for every surface, border, typography style, and accent. Dark Glass is neutral #111114, Dark Solid is #121215, and Dark primary text is #F4F4F6. Use the specified Light tokens, 1px neutral borders, Ink Red (#EF4444 in Dark and #E11D48 in Light), Inter, and JetBrains Mono. Warm cream, sepia, amber and ad-hoc palettes are outside the approved design.
3. **Keep Spec Synchronized.** When an explicitly approved change alters UI layout, visual tokens, or user-facing behavior, update .claude/DESIGN_FROZEN.md, mark it frozen again, and refresh DESIGN.md in the same commit.
4. **Pure Native Stack.** Keep margin-core pure Rust, Win32, Direct2D, and DirectWrite. Preserve native Win32 EDIT popups for UniKey Vietnamese input. WebView2 and Node.js are outside the application stack.

The HTML mockups under .claude/design record earlier iterations. This specification governs the native application.

## Principles
- Neutral charcoal and zinc in Dark, paper white and zinc in Light. Ink Red is the only UI signal color.
- Keep floating modules visually separate, with thin borders and no gradients on surfaces.
- One theme, Ink. Material (Glass or Solid) and color mode (Dark or Light) are independent choices.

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
| Dock shortcut | Modifier plus key, including Space and Backtick/Grave | Alt+B |

## Color tokens

| Token | Dark | Light | Role |
|---|---|---|---|
| Solid | #121215 | #FFFFFF | Opaque surfaces |
| Glass | #111114 at 0.84 alpha | #F8F8FA at 0.88 alpha | Layered surfaces; translucent fill |
| Primary | #F4F4F6 | #111113 | Text, icons and clock digits |
| Secondary | #A1A1AA | #52525B | Labels, conditions and supporting values |
| Metadata | #71717A | #71717A | Low-emphasis timestamps and tags |
| Hairline | rgba(255, 255, 255, 0.10) | rgba(0, 0, 0, 0.08) | 1px borders, dividers and meter tracks |
| Ink Red | #EF4444 | #E11D48 | Active indicators, meter fills, checkboxes, edit borders and keyboard focus |
| On accent | #111113 | #FFFFFF | Glyphs and labels on an Ink Red fill |

Use neutral palette tones and alpha variations for hover, selection, disabled states and secondary surfaces. Keep essential values on the primary or secondary token. Use Ink Red for the active-app bar dot, Island date dot, Dock active-app indicators, CPU and active RAM fills, Power arcs, Notes checks, Edit Widgets outlines and handles, and Settings focus rings. App icons, media art and the existing icon-derived glow retain their intrinsic colors.

Glass uses translucent fill without backdrop blur. The App Launcher result surface uses the same neutral Glass RGB at 0.92 alpha in Dark and 0.94 in Light. Its native search field uses the matching opaque Solid fill.

## Typography
- Inter 400/500/600/700: module text 12.5px/500, island 12px/600, widget clock in Inter tabular numbers.
- JetBrains Mono 400: status data 11.5px, island detail 11px. The bar clock pill is JetBrains Mono 13px (config value `inter` for clock digits means these plain digits; `dot matrix` is unchanged).
- Card headers use 11px Inter with tracked uppercase labels. Readouts and status badges use tabular digits where applicable.
- Fonts are embedded in the app and rendered with DirectWrite, including Vietnamese; fallbacks Segoe UI and Consolas for other scripts.
- Dot matrix clock: own 3x5 grid, dot radius .44 of a cell, about 13px tall.

## Layout
- Bar thickness: `bar.height`, default 38. Window is transparent; only modules are painted.
- Module 28px thick, radius 10px, side padding 11px, 1px line border; 5px from the screen edge, 6px between modules.
- Zones: start, center, end (the existing modules_left / center / right).
- Left/right edges: zones stack top to bottom; modules are 28px wide; status text rotates (reading bottom-to-top on the left, top-to-bottom on the right) and truncates with an ellipsis; clock stacks HH over MM.
- Bar monitors: primary monitor only (default). A Primary / Secondary / Both choice comes later with the display options.
- **Ink System Tray Drawer.** Place a 24×24px chevron module with 10px corners immediately before the clock pill. If the clock is omitted, keep the tray toggle in the end zone. Keep raw notification icons inside the drawer. The 240px popover has a 14px radius, 1px neutral border and standard Ink Glass or Solid fill. Place it beside the bar on the monitor side, clamped to that monitor. Show running background icons in four columns, with a wrapped footer for the hovered item's full tooltip or name. Use a neutral initial when Explorer supplies no matching bitmap. Scroll additional rows with the wheel.
  - Read the hidden Explorer notification area and overflow through UI Automation. Use the legacy notification toolbar when present. Left and right clicks activate the underlying item or open its context menu. Close the drawer on either action, an outside press, Esc, or another click of the chevron.
  - Left-clicking the clock pill opens Windows Quick Settings through Win+A. The right-click bar menu remains available.
- Active app module: an icon-only pill, 46x28, radius 10, 1px line border; no window title text in the bar. A 16px app icon (sharp at the monitor's DPI) with a soft, low-opacity radial glow behind it tinted to the icon's dominant colour, and a 4px accent dot beside the icon. Hidden when no app window is active. Pointing at it for 250ms shows a floating tooltip "App Name · Window Title" (12px, one line, ellipsis, same fill and border, radius 8) next to the pill on the screen side: below on a top bar, above on a bottom bar, beside on a left or right bar. The tooltip is its own window, never clipped by the bar, and closes as soon as the pointer leaves or the pill hides. On left/right edges the pill is 28 wide x 46 tall with the dot below the icon.
- Island: a pill in line with the bar modules, centred on the primary monitor, above the bar and all windows: top 5px from the screen edge, height bar.height - 10 (28px by default), radius 10px on all corners, 1px line border on all sides, fill follows Material and Mode; hidden while a fullscreen app is on that monitor. Names: **Island** is any collapsed view, **Hover** is the open controls. The pointer hit-box of the collapsed Island reaches the screen edge, so the 5px gap above it counts.
  - Idle (no media session, no timer): when the primary bar is on the top edge, a pill about 128px wide with the red dot and the date "Fri 11 Dec"; pointing at it does nothing. When the bar is on another edge, hidden.
  - Playing: 190px wide with 18px cover art, title truncated with an ellipsis, and four bouncing accent equaliser bars (3px wide, 3px apart, up to 10px tall). It does not shrink.
  - Paused: the same, with the bars still and muted.
  - Later setting (not built): "show title and cover in the Island", default on; off gives a 64x18 equaliser-only pill (radius 9).
  - Hover (pointer on the Island while media is playing or paused): 360x132, radius 22px, opening downward from the same 5px line. 46px art (radius 10), title 13px/600, "artist · app" 12px muted, 3px progress line in accent with elapsed and total in JetBrains Mono 11px (display only, no seeking), then previous, play/pause, next (32x28 targets; disabled when the player does not allow it). Stays open at this size for as long as the pointer is inside it, updating in place through track changes; closes shortly after the pointer leaves. If the player really goes away, it shows "nothing playing" with the buttons disabled.
  - Missing cover art: a plain neutral square.
- App launcher: a floating panel 540px wide, centred horizontally on the monitor that has the active window, top at 22% of its height; radius 14px, 1px line border, fill follows Material and Mode at the launcher opacities above. Opens with the global hotkey or the bar's search button; takes keyboard focus; Esc or clicking outside closes it.
  - Search field on top: 48px tall, search icon, 15px/500 text, placeholder "Search apps…", a 1px line separator below. It is a styled Windows EDIT control.
  - Results: rows 40px, up to 8 visible then scroll; 24px app icon, name 13px/600 truncated, source tag "App" or "Store" 11px muted at the right.
  - Selected row: soft line-colour fill, radius 8px, with a 3px accent bar at its left edge. Pointer hover selects.
  - States: "No apps match" 13px muted; "Indexing apps…" before the first index is ready; a failed launch shows one muted line and keeps the panel open.
  - No web search, suggestions or other content. No motion.
  - Bar search button: a 28px square module with a search icon, first in the start zone.
- Desktop widgets are layered desktop cards above the wallpaper and below app windows. They stay visible on Win+D and preserve saved positions, explicit visibility and sizes. Use thin borders, stable bounds and compact content. Transparent areas pass clicks through.
  - Each widget has a tracked 11px uppercase header and a right-aligned compact badge when it has a meaningful state. Use real status data and show a placeholder or omit unavailable secondary values.
  - **Weather**, about 272px wide. The WEATHER header pairs with the location or an offline status. Show the current temperature in bold Inter, a weather glyph, condition, and the daily high and low (for example, H 36° · L 27°). A 1px divider separates the current reading from three forecast slots labeled +3h, +6h and +9h. Each slot shows the provider's weather glyph and temperature for that horizon. Keep the configured unit across current, daily and hourly values. Distinguish last-known weather from live data and keep placeholders for missing forecast slots. Without a city, direct the user to Settings.
  - **System**, about 272px wide. The SYSTEM header has a LIVE badge while valid samples are arriving. CPU shows its JetBrains Mono percentage, a bounded rolling sparkline from measured CPU samples, and a 2px Ink Red utilization bar. RAM shows used and total GB and a segmented bar for Active (Ink Red), Cached/Standby (secondary zinc) and Free (hairline track). Segment data comes from Windows counters. When a breakdown is unavailable, show the measured aggregate with a neutral remainder. Sampling follows the existing visibility and fullscreen rules.
  - **Power**, about 272px wide. Keep the existing batteries config key. The POWER header pairs with a badge for the AC state and reported percentage, such as AC · 100%. The 44px circular gauge frames a plug or battery glyph and uses an Ink Red arc for the measured charge. Show Plugged In on AC or the reported percentage on battery power. Show Full capacity for a reported full battery and the remaining time when Windows provides it. A desktop with no battery uses the plug and an empty gauge. Keep connected devices with reported battery levels as compact secondary entries.
  - **Notes**, 280×220px by default. The NOTES header shows the count as X OPEN. Keep 28px checklist rows, Ink Red completed checkboxes, struck-through completed text, and a hover × for removal. Scroll with the wheel when rows exceed the viewport, with up to six rows visible. Anchor Add a task… at the bottom in a native Win32 EDIT popup for selection, clipboard, IME and UniKey Vietnamese input. Enter adds the note. Resize freely from 240×160px to 520×440px on the 8px edit grid.
  - **Clock & Date**, optional in Canvas. The CLOCK header sits above large tabular Inter time and the date. Keep the separate Bar clock.
  - **Now Playing**, optional in Canvas. The NOW PLAYING header identifies the playback state. Preserve artwork, title, artist, elapsed and total time, progress and previous/play/pause/next controls. Keep the friendly app-name fallback when usable media metadata is missing. Drop raw package, process and AUMID strings. Hide the card when the session goes idle, with the same track-skip grace as the Island.
  - **Focus Timer**, optional in Canvas. The FOCUS header and round badge identify the timer state. Keep the existing Focus, Break and Long break phase labels, MM:SS display and start/pause, reset and skip controls. Keep the 25/5-minute defaults and 15-minute break after every fourth round. A finished phase waits for Start and plays the Windows notification sound. The Island shows the timer when eligible behind media in priority.
  - Each widget has its own Settings switch. The desktop widgets switch remains the master control. Preserve interaction hit areas, keyboard input and existing fullscreen behavior. Meter and forecast updates use data changes without adding decorative animation.
- Layout mode (`layout_mode`, default `canvas`): one of
  - Canvas defaults to the Clean Layout on the primary monitor. Stack Weather above Notes in the left column and System above Power in the right column. Start each column 16px in from its work-area edge, align preferred anchors to the 8px grid and leave 16px between stacked cards. Clock and Now Playing are off by default because the Bar and Island already surface them. The clean default also leaves Focus Timer off until enabled. All seven switches remain available.
  - Existing explicit visibility, positions and sizes take precedence. For unset positions, clamp defaults to the usable work area, respect the bar and Dock, and use nearby free space when preferred positions would overlap. Retain the current configuration schema.
  - Zen Rail: no desktop cards; compact chips for Weather, CPU/RAM and Battery sit in the end zone of the bar, before the clock. A chip is a bar module: icon plus value in JetBrains Mono 11.5px (weather icon and temperature; "CPU 12% · RAM 41%"; battery icon and percent, or a plug icon without a battery). On left/right edges the chip stacks icon over value. Chips are locked to the bar (no dragging or resizing) and each can be switched on or off in Settings.
  - Saved widget positions and sizes are kept while in Zen Rail and come back unchanged in Canvas.
- Edit Widgets (Canvas only): widgets are locked by default (View mode). Read-only cards (Clock, Weather, System, Batteries) let clicks through and never take focus; Notes, Now Playing and the Focus timer keep their controls. Edit mode starts from Settings, the bar's context menu or the hotkey (default Alt+E, configurable) and ends with the Done button or Esc.
  - Each card shows a 1px dashed accent border and a bottom-right resize handle (16px); a Done button (a 28px bar-style module) sits at the top centre of the work area.
  - Position and size snap to an 8px grid (Alt held: no snapping); cards keep a 12px margin from screen edges, the bar and the Dock. Positions saved before this rule stay until the card is moved.
  - Notes resizes freely from 240x160 to 520x440. Other cards resize in three steps, 100%, 125% and 150% of their size, scaling their content, so text never clips.
- Settings: keep the ordinary, resizable native window with four sidebar pages. Use the neutral Solid palette, native Win32 controls, selected and hover treatments derived from Ink tokens, and a 2px Ink Red keyboard focus ring. Settings opens from the tray and the bar menu. Changes apply immediately through config.toml, including text-field saving on Enter or focus loss.
  - Appearance includes layout, material, theme, bar position, Dock visibility, Dock monitor and the Windows taskbar toggle.
  - Widgets includes the desktop master switch, each widget switch, the Edit Widgets action and Zen Rail chip switches.
  - Shortcuts & Location includes the Edit widgets, App launcher and Dock shortcuts, weather city and Start with Windows.
  - About shows the product version and configuration location.
- Dock: a floating pill centred at the bottom of its monitor's work area, 8px above the edge, 52px tall and radius 14px. Keep the neutral surface, 1px hairline, pinned section and running section, 32px icons with 6px gaps, 4px active-app indicators and 160ms slide when Windows animations are enabled.
  - Unpinned running apps keep creation order. New apps append and focus or Z-order changes leave their slots in place. Preserve existing grouping, click and middle-click actions, context menus and launcher button.
  - Dock pins absorb matching running groups. Prefer a shared AppUserModelID, then a normalized executable path, then the executable filename. Generic host filenames never identify an app on their own. Browser web apps keep their distinct explicit identities. The File Explorer Shell shortcut and Microsoft.Windows.Explorer both resolve to the Windows installation's explorer.exe for Dock grouping.
  - [dock] hide_windows_taskbar defaults to true when the Dock is enabled. Margin hides the Windows taskbar while active, including after Explorer restarts. Disabling taskbar replacement or the Dock restores it; normal exit and margin-guard restore it on quit or crash. Keep Quit Margin reachable from the bar and Dock menus while the Windows tray is hidden.
  - Dock visibility (`dock_visibility`, default `smart_hide`):
    - always_show: stays visible at the bottom of its monitor; normal or maximized windows do not hide it. It still hides while a true fullscreen app (video, game) is on that monitor. It renders cleanly above the bottom edge of the work area (no work-area reservation).
    - smart_hide: hides smoothly while the active window overlaps the dock's area; returns when uncovered, or when the pointer is pushed to the bottom edge under it. Hidden while a fullscreen app is on that monitor.
    - auto_hide: hidden unless the pointer is pushed to the bottom edge under it; hides again when the pointer leaves it. Hidden while a fullscreen app is on that monitor.
  - Global shortcut: [dock] hotkey defaults to Alt+B. Backtick and Grave name the same key on a US keyboard. Rebind live from config.toml or Settings. Invalid values are rejected, and a failed Win32 registration leaves the previous working shortcut available. The shortcut ignores Direct3D exclusive fullscreen and fullscreen on the Dock monitor.
  - In Smart hide and Auto hide, the shortcut reveals a hidden Dock and holds it open over covering windows. Press it again, activate an app from the Dock, let the pointer enter and then leave the pill, or press Esc during the hold to hide it. Another press or a fresh approach to the bottom edge brings it back. Fullscreen clears the hold. The Launcher, Edit Widgets and open Dock menus retain their Esc behavior.
  - In Always show, the shortcut pulses the active indicator in Ink Red for 120ms. If there is no active indicator, flash the pill outline. With Windows animations off, use static emphasis for the same duration.
  - Stacked monitors: when the dock's bottom edge is shared with a monitor below, smart_hide and auto_hide need about 150ms of pointer rest in the bottom trigger strip before the dock expands, so moving between the monitors never flickers it.
  - Dock monitor (`dock_monitor`, default `primary`): primary, or bottom_most (the monitor reaching lowest on the desktop).
  - Both settings appear on the Appearance page and apply at once.
- Workspaces remain outside the current scope.

## States and motion
- Focus ring: 2px accent, 2px offset.
- Island size changes ease in 220ms; equaliser bars loop while playing. Under prefers-reduced-motion both are off. Switching the active app crossfades the app pill's icon and glow with a slight scale-in over 120ms; off under reduced motion (Windows "show animations" off). The Dock slides in and out over 160ms and its hovered icon rises 2px; off under reduced motion. No other motion.
