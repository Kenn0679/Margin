# Margin native UI: handover report

Branch `native-ui`. Nothing is pushed or merged. No build from this branch has been started on screen yet: live swaps wait until you say `test`.

## Status

| Step | Scope | State |
|---|---|---|
| N1 | Native drawing layer, fonts, tokens, window host | done (`e15f391`) |
| N2 | Native bar, icon-only app pill, tooltip | done (`fe30756`) |
| N3-N4 | Native Island, remove bar and Island web views | done |
| N5 | Native Clock, Weather, System, Batteries cards; tooltip delay and bar clock font | done |
| N6 | Native Now Playing and Focus timer cards | done |
| N7a | Notes with native EDIT control | in progress |
| N7b | Edit Widgets mode, resize, 8px grid, Alt+E, bar context menu | waiting |
| N8a | Layout modes, Zen Rail chips, Settings window | waiting |
| N8b | Remove WebView2 and Tauri completely | waiting |
| N9 | App Launcher (Alt+Space) | waiting |
| N10 | Floating App Dock; `wallpaper_mode` note in config comments only | waiting |

## Decisions I made that you should know

- **Text fields:** Windows cannot draw a child control inside the kind of transparent window Margin uses. The native `EDIT` control will sit in a small borderless host window placed exactly over the field. Typing, selection, clipboard and UniKey stay native.
- **All seven widgets are kept**, including Now Playing, Focus timer and the separate Batteries card.
- **Corner radii:** bar modules stay 10px; cards, Island hover, launcher and Dock keep their own radii from the design.
- **Bar clock:** JetBrains Mono, as specified. The `inter` / `dot matrix` setting keeps its names.
- **Alt+E warning:** as a global hotkey it takes Alt+E away from every app (it often opens the Edit menu). It will be configurable.

## Part 1: N1 foundation and Vietnamese typography

- `src-tauri/src/ui/`: Direct2D/DirectWrite drawing, layered window host, Ink tokens, off-screen gallery.
- Inter and JetBrains Mono are embedded and loaded privately; latin, latin-ext and Vietnamese subsets work in one line of text.
- Checked: rendered sample sheets at 100% and 125% (`target/ui-gallery/`). Not checked: live window behaviour.

## Part 2: N2 bar

- `src-tauri/src/bar.rs`: native bar on all four edges; 46x28 icon-only pill with glow, red dot, 120ms crossfade and tooltip. Web bar code removed.
- Margin's own windows and the bare desktop never count as the active app.
- Checked: unit tests and off-screen renders of every edge. Not checked live: Store-app icons, hover feel, Explorer restart, DPI change, fullscreen hiding, stacking with the Island.

## Part 3: N3-N4 Island

- Native Island with every state (date, playing, paused, hover controls, focus timer), 220ms size ease, equaliser only while visible and playing. Web Island window and code removed.
- Hover stays open while the pointer is inside; the hit area reaches the screen edge (an almost invisible 1/255 backing: check on pure white and black wallpaper).
- Checked: 171 Rust tests, off-screen renders at 100% and 125% (`target/ui-gallery/island-states-*.png`). Not checked live: media buttons, hover across the top edge, fullscreen hide and restore, tray Quit now that no web window is declared, idle CPU.
- Some JavaScript tests for media logic still used by the web Now Playing card were removed; they must be ported with that card in N6.

## Part 4: N5-N8 widgets, layout modes, Settings, WebView2 removal

### N5 cards
- Native Clock, Weather, System and Batteries cards (`src-tauri/src/ui/widgets.rs`) in every state; off-screen renders in `target/ui-gallery/widgets-states-*.png`.
- Locked cards let every click through to the desktop. Native cards have no cursor polling (zero idle CPU); they recover from an Explorer restart through its broadcast, so an unusual shell change without one is only noticed at the next display or config event.
- Not checked live: drag across a 100% to 125% seam, Win+D, Explorer restart, fullscreen cover and uncover.

### N6 Now Playing and Focus timer
- Native cards reusing the Island's media logic; every old JavaScript test has a Rust counterpart (`target/ui-gallery/widgets2-states-*.png`).
- Not checked live: clicking the buttons without stealing focus, real track skips and cover art, the timer's end sound, show/hide when playback starts and stops.
- Cover art decodes at up to 128px, so it is lightly upscaled above 200% display scaling.

## Part 5: launcher and Dock

Pending.

## Part 6: resource benchmarks

| Build | Private memory | Processes |
|---|---|---|
| WebView2 before browser flags | 200 MB | 15 |
| WebView2 after browser flags (on `main`) | 153 MB | 11 |
| Direct2D prototype (clock card and Island only) | 12 MB | 1 |
| Native Margin | measured during your `test` | |

Memory can only be measured with the app running, so native figures wait for `test`.

## Part 7: live test checklist

Written when the last milestone is done.
