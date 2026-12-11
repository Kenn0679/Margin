Mirror of .claude/DESIGN_FROZEN.md. Do not edit; on conflict the frozen file wins.

STATUS: FROZEN (2026-12-11)

# Margin design: "Ink"

Approved preview: `.claude/design/margin-ink.html`. Visual reference: familiardesktop.com (feel only; nothing copied).

## Principles
- Near-black, warm off-white, one red signal. No violet, no gradients on surfaces.
- Floating modules with space between them; no solid edge-to-edge bar.
- One theme, "Ink". It replaces Cozy, the old Glass theme and the five backdrop presets.

## User options (tray menu and config.toml now; a settings window later)
| Option | Values | Default |
|---|---|---|
| Material | glass, solid | glass |
| Mode | dark, light | dark |
| Clock digits | inter, dot matrix | inter |

## Color tokens
| Token | Dark | Light | Role |
|---|---|---|---|
| solid | #121212 | #F4F4EF | module and island fill (solid) |
| glass | rgb(18 18 18 / .72) | rgb(244 244 239 / .78) | module and island fill (glass) |
| ink | #F1F1EC | #161615 | text, icons, dot digits |
| muted | #A6A6A0 | #55554F | secondary text on solid; on glass use ink |
| line | rgb(255 255 255 / .13) | rgb(0 0 0 / .12) | 1px module border, separators |
| accent | #E0402F | #E0402F | live dot, active workspace; never body text |

Glass note: WebView2 `backdrop-filter` does not blur the desktop behind a transparent window, and Windows acrylic spills past the pill region (M1a tests). Glass ships as translucent fill without blur, at the opacities above. The preview shows a blur; if real per-module blur becomes possible, dark fill drops to .62 and light to .70 with blur 18px, saturate 1.4.

## Typography
- Inter 400/500/600: module text 12.5px/500, island 12px/600, clock 13px/600 tabular numbers.
- JetBrains Mono 400: status data 11.5px, island detail 11px.
- Fonts are bundled with the app (CSP is `font-src 'self'`), fallbacks Segoe UI and Consolas.
- Dot matrix clock: own 3x5 grid, dot radius .44 of a cell, about 13px tall.

## Layout
- Bar thickness: `bar.height`, default 38. Window is transparent; only modules are painted.
- Module 28px thick, radius 10px, side padding 11px, 1px line border; 5px from the screen edge, 6px between modules.
- Zones: start, center, end (the existing modules_left / center / right).
- Left/right edges: zones stack top to bottom; modules are 28px wide; window title and status text rotate (reading bottom-to-top on the left, top-to-bottom on the right) and truncate with an ellipsis; clock stacks HH over MM.
- Island: always top center. Collapsed 30px pill (red dot, date); under a top bar when the bar is on top, 12px from the top otherwise. Expanded 64px, radius 20px.
- Workspaces and system status appear in the preview as future modules; they are not part of the current scope.

## States and motion
- Focus ring: 2px accent, 2px offset.
- No motion decided. Respect prefers-reduced-motion when any is added.
