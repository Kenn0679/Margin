# Margin native UI: handover report

Branch `native-ui` (every surface is native since N7a; release exe at `target/release/margin-core.exe`). Nothing is pushed or merged. No build from this branch has been started on screen yet: live swaps wait until you say `test`.

## Status

| Step | Scope | State |
|---|---|---|
| N1 | Native drawing layer, fonts, tokens, window host | done (`e15f391`) |
| N2 | Native bar, icon-only app pill, tooltip | done (`fe30756`) |
| N3-N4 | Native Island, remove bar and Island web views | done |
| N5 | Native Clock, Weather, System, Batteries cards; tooltip delay and bar clock font | done |
| N6 | Native Now Playing and Focus timer cards | done |
| N7a | Notes with native EDIT control | done |
| N7b | Edit Widgets mode, resize, 8px grid, Alt+E, bar context menu | done |
| N8a | Layout modes, Zen Rail chips, Settings window | waiting |
| N8b | Remove WebView2 and Tauri completely | waiting |
| N9 | App Launcher (Alt+Space) | waiting |
| N10 | Floating App Dock; `wallpaper_mode` note in config comments only | waiting |

## Decisions I made that you should know

- **Text fields:** Windows cannot draw a child control inside the kind of transparent window Margin uses. The native `EDIT` control will sit in a small borderless host window placed exactly over the field. Typing, selection, clipboard and UniKey stay native.
- **All seven widgets are kept**, including Now Playing, Focus timer and the separate Batteries card.
- **Corner radii:** bar modules stay 10px; cards, Island hover, launcher and Dock keep their own radii from the design.
- **Bar clock:** JetBrains Mono, as specified. The `inter` / `dot matrix` setting keeps its names.
- **Alt+E warning:** as a global hotkey it takes Alt+E away from every app (it often opens the Edit menu). It is configurable with `[widgets] edit_hotkey`.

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

### N7a Notes
- Native Notes card (`src-tauri/src/ui/notes_card.rs`): label, open count, 28px rows, checkbox, struck-through done rows, remove button on hover, 6 rows then wheel scroll, "Limit reached" and "Could not save notes" hints, unavailable state. Same `notes.json`, limits and validation as before (`src-tauri/src/notes.rs`).
- The "Add a task" field is a real `EDIT` control in a small borderless popup owned by the card and placed over the field the card draws. It follows the card on move, resize and DPI change and is destroyed with it. It is only shown while it has focus or holds text.
- The field uses Segoe UI 13px: Windows' text control cannot use the Inter files bundled for Direct2D.
- Clicking the field gives it keyboard focus. Enter adds the task and keeps focus. Enter on an empty field, Esc, or clicking elsewhere hands focus back to the window that had it. The card itself never activates and stays at the bottom.
- Keyboard focus on rows is not possible (the card never takes focus), so the remove button appears on hover only.
- The web front end is gone: `src/` and the JavaScript Notes test were removed (ported to Rust). `index.html` is a static stub until N8b.
- Checked: Rust tests (IME and Telex key handling, a hidden real `EDIT` taking Vietnamese input), off-screen renders `target/ui-gallery/notes-states-*.png`. Not checked live: everything in checklist item 9.

### N7b Edit Widgets mode
- Cards only move and resize in Edit Widgets mode (`src-tauri/src/edit_mode.rs`). Turn it on or off with Alt+E, the bar's right-click menu (right-click the clock pill) or the tray's "Edit widgets" item. Leave it with the "Done" button at the top of the main screen or Esc. Margin always starts with the mode off.
- While editing, every card has a dashed accent border and a grip in the bottom-right corner. Drag the card to move it, or drag the 16px corner handle to resize it. Hold Alt to turn snapping off.
- Moves snap to an 8px grid. A dropped card stays 12px inside the work area, which already leaves out the bar and the taskbar. On the grid, that puts the first position 16px from the edge.
- Notes resizes freely from 240x160 to 520x440 on the grid. The field stays at the bottom and the list takes the rest. The other cards snap to 100%, 125% or 150%: they are drawn at their 100% layout with the window's DPI raised, so text stays sharp.
- Positions and sizes are saved in the existing `[widgets.<card>]` position tables (`scale`, or `width` and `height` for Notes).
- `[widgets] edit_hotkey = "Alt+E"` sets the hotkey. The config comment warns that the hotkey stops reaching other apps. A hotkey that is already taken logs a warning, and the bar and tray menus still work.
- Changed behaviour:
  - The tray's "Lock widget positions" became "Edit widgets". `[widgets] locked` is still accepted but ignored.
  - Snapping to other cards and to the screen centre is gone; only the grid remains.
  - Esc works anywhere while editing, so it doesn't reach the Notes field then.
  - Outside edit mode, cards keep only their controls clickable (media and timer buttons, Notes rows and field). The rest of the card lets clicks through to the desktop, as before.
- The old web commands `set_widget_layout` and `start_widget_drag` were removed.
- Checked:
  - Rust tests for grid snapping, margins, resize limits, scale steps, config validation and saving.
  - Off-screen renders `target/ui-gallery/edit-mode-100.png` and `edit-mode-125.png`.
- Not checked live: everything in checklist item 10.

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

Written for what exists now (N2 to N7b); extended when later milestones land. Close games and fullscreen apps first. The running (old) Margin must be stopped and `target/release/margin-core.exe` started.

1. **Bar:** the clock (JetBrains Mono) at the end; the icon pill at the start. Switch between apps, including a Store app: icon, glow, red dot and a quick crossfade follow. Hover the pill for about a quarter second: "App Name · Window Title" opens below, closes at once when you leave. On the bare desktop the pill hides and hovering that spot does nothing.
2. **Bar edges:** change `bar.edge` in config to left, right and bottom: the pill stands upright on the sides, the tooltip opens towards the screen.
3. **Island:** idle shows the date; play music: cover, title, four bars; pause: bars still. Hover: controls open, stay open while you click previous, play and next, and across a track change. Flick the mouse to the very top edge: it still catches. Island sits at the top edge (not 38px low).
4. **Fullscreen:** fullscreen a video: bar and Island hide; leave fullscreen: they return. Try with focus on the other monitor.
5. **Cards:** Clock, Weather (city should already be Ho Chi Minh City), System, Batteries, Now Playing, Focus timer: compare against the design; try the buttons on Now Playing and Focus without the foreground app losing focus; Focus end sound.
6. **Locked cards:** outside edit mode, clicking a card's background reaches the desktop icons behind it. Its buttons, and the Notes rows and field, still work.
7. **Edge cases:** Win+D, restart Explorer, unplug or change scaling of the second monitor.
8. **Resources:** idle CPU in Task Manager (should be about 0) and private memory (no WebView2 surface is left; the runtime itself goes in N8b).
9. **Notes:**
   - Click "Add a task" and type Vietnamese with UniKey (Telex) and with the Windows Vietnamese keyboard. Press Enter: the task appears at the bottom, the field clears and keeps focus.
   - Esc clears the field and returns focus to the app you were in. Clicking another app also ends input. The card never covers app windows, before or after typing.
   - Select, cut, copy and paste in the field. Over 6 tasks the list scrolls with the wheel.
   - Click a checkbox and the X on a hovered row: the foreground app keeps focus.
   - In edit mode, move the card to the 125% monitor and back, then leave edit mode: the field stays exactly over its box and the text keeps its size.
   - Disable and re-enable Notes in config: tasks survive.
10. **Edit Widgets mode:**
   - Alt+E turns it on: dashed borders, corner grips, and "Done" at the top centre of the main screen. Alt+E again, Esc or Done turns it off. Esc and Alt+E then reach other apps normally again, apart from Alt+E itself, which stays taken.
   - Right-click the bar clock and choose "Edit widgets"; the menu closes on an outside click. The tray item's check mark follows the mode.
   - Drag cards around: they snap to an 8px grid. Hold Alt: no snapping. Drop one past a screen edge: it lands 12-16px inside, clear of the bar and the taskbar.
   - Drag the corner grip of the Clock, Weather or Focus card: it steps between 100%, 125% and 150%, with sharp text. Resize Notes: the field stays at the bottom and more or fewer rows show.
   - Restart Margin: positions and sizes are kept. Check that `config.toml` has `scale` or `width`/`height` under each moved card.
   - Resize and move a scaled card onto the 125% monitor and back: the size stays right with no blurry frame.
   - Set `edit_hotkey = "Ctrl+Alt+W"` in config: the new hotkey works right away, and Alt+E reaches apps again.
