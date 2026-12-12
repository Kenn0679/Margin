# Margin native UI: handover report

Branch `native-ui` (every surface is native since N7a; since N8b the app is a pure Rust/Win32 exe with no WebView2 or Tauri; release exe at `target/release/margin-core.exe`). Nothing is pushed or merged. No build from this branch has been started on screen yet: live swaps wait until you say `test`.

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
| N8a | Layout modes, Zen Rail chips, Settings window | done |
| N8b | Remove WebView2 and Tauri completely | done |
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
- The web front end is gone: `src/` and the JavaScript Notes test were removed (ported to Rust). The last stub (`index.html`) went in N8b.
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

### N8a Layout modes, Zen Rail and Settings
- `[widgets] layout_mode = "canvas" | "zen_rail"` (default `canvas`). Canvas is unchanged. Zen Rail hides every desktop card; saved positions and sizes stay in config untouched.
- Zen Rail chips (`src-tauri/src/rail.rs`) sit in the bar's end zone before the clock: weather icon and temperature, "CPU 12% · RAM 41%", battery icon and percent (a plug alone on a PC without a battery). JetBrains Mono 11.5px; on left and right bars the icon stands over the value (CPU and RAM as two lines). Each chip has its own switch under `[widgets.rail]`, and a chip also needs its widget enabled (`widgets.enabled` and `[widgets.<card>] enabled`).
- Click a chip to open that widget's card in a small topmost window beside the chip (placed like the app tooltip). Only one card is open at a time. Clicking the chip again, clicking anywhere outside, or Esc closes it. Outside clicks and Esc are caught with low-level input hooks that exist only while a card is open. Esc is swallowed then, like in Edit Widgets mode.
- Samplers run for the chips that are shown (CPU/RAM and battery stop again when the primary monitor has a fullscreen app, as for cards).
- Settings window (`src-tauri/src/settings.rs`): an ordinary 480px Ink window, pure Win32 (no web view). It opens from the tray ("Settings…") and the bar's right-click menu ("Settings…"). Controls are real Win32 buttons and edit fields, owner-drawn with the Direct2D painter and shown with a 2px accent focus ring:
  - Layout mode (Canvas / Zen Rail), the Edit widgets button (Canvas only), the three Zen Rail chips, the desktop widgets switch and the seven widgets, material, mode, bar edge, the Edit widgets key, the launcher key, weather city, and Start with Windows.
  - Each change is written to config.toml at once through the existing config writer; the config watcher then applies it everywhere, including back into the window.
  - Keys: Tab and Shift+Tab move between controls; Space or Enter presses a button; Enter in a field saves it (so does leaving the field); Esc closes the window (in a field it drops the unsaved text first). A bad hotkey or city shows a line under the title and is not saved.
- `[launcher] hotkey = "Alt+Space"` is new and only validated: nothing listens to it until N9. Hotkeys now accept `Space` as a key.
- Edit Widgets mode cannot turn on in Zen Rail (nothing to move); switching to Zen Rail turns it off. The bar menu's "Edit widgets" is greyed there.
- Checked:
  - Rust tests for the new config keys (defaults, old configs, bad values, round trip through the config writer, positions kept), chip activity, the sampler and card masks, chip content and length math, bar placement of chips on every edge, outside-click detection, and the Settings model (control ids, layout, state, accessible names, every edit accepted by the config writer, text-field validation).
  - Off-screen renders `target/ui-gallery/zen-rail-100.png`, `zen-rail-125.png`, `settings-100.png` and `settings-125.png`.
- Not checked live: everything in checklist items 11 and 12.

### N8b WebView2 and Tauri removed
- `margin-core.exe` is now a plain Rust/Win32 program. Nothing from Tauri, wry, tao, muda, tray-icon or WebView2 is linked, and no Node toolchain is needed. Build with `cargo build --release` (see `README.md`).
- Exe size: 11,944,960 bytes (11.4 MiB) at N8a, 3,052,544 bytes (2.9 MiB) now. `margin-guard.exe` is unchanged at 192,512 bytes. `Cargo.lock` lost about 4,600 lines.
- Every Tauri feature I found was ported, in `src-tauri/src/app.rs` and `tray.rs`:
  - **Main-thread dispatch and message loop:** `run_on_main_thread` now posts the closure to a hidden window and returns. Unlike Tauri it always queues, even when called on the main thread; the comments in Edit mode, Zen Rail and Settings already assumed this. The two blocking helpers (AppBar and widget workers) run inline when they are already on the main thread, so they can't wait on themselves.
  - **Exit:** tray Quit ends the loop. The same cleanup as before then runs: AppBars removed, windows destroyed, tray icon removed. When Windows logs off or shuts down (`WM_ENDSESSION`), the cleanup runs at once and the process exits, as Tauri did.
  - **Tray:** a native `Shell_NotifyIcon` icon with the same tooltip and the same menu (items, order, labels, check marks, separator before Quit). Left and right click both open it. The menu is built from config each time it opens, so the check marks always match. The icon comes back after Explorer restarts (`TaskbarCreated`). Menus follow the system dark theme as before.
  - **Single instance:** the same named mutex the Tauri plugin used (`com.margin.m0-sim`), so this build and an older one still block each other. A second copy logs one line and exits before it reads config.
  - **Global hotkeys, config watcher, autostart, window events:** these were already Margin's own code (`RegisterHotKey`, `notify`, the `Run` registry key, window procedures). They now run on the new loop unchanged.
  - **DPI awareness:** Tauri turned on per-monitor v2 at run time. The manifest now does it.
  - **Resources:** `build.rs` writes the `.res` file directly (no resource compiler and no new dependency). It holds the icon as resource 32512 (Settings and the tray use it), the manifest (Common Controls v6, per-monitor v2) and version info. FileDescription stays "Margin", so Task Manager shows the same name. I read all three back from the built exe.
- Deleted: `webview_config.rs`, `webview_visibility.rs`, `focus.rs` (only used by web widget windows), every WebView2 widget branch in `widgets.rs` (window creation, subclass, cursor polling, owner health check), the config `emit_to`/ack bookkeeping, the test-only cover-art `data:` URI helpers (and the `base64` crate), `tauri.conf.json`, `capabilities/`, `icons/32x32.png`, `index.html`, `package.json`, `pnpm-lock.yaml`, `tsconfig.json`, `vite.config.ts` and `tests/frontend.test.mjs`. The node test only checked that `index.html` loaded no script, so there was nothing to port. `node_modules/` is untracked and still on disk; you can delete it.
- Kept: the crash guard and AppBar restore on exit or crash (panic hook, Ctrl+C handler, `margin-guard` state file), the exe name, and the config, notes, log and state paths.
- **Settings fix:** closing the window with the X button (or Alt+F4, or Quit while it is open) now saves a text field that still had unsaved text. Before, the field's lost-focus notice arrived after the window state was gone, so the text was lost. Esc still drops unsaved text first.
- **Zen Rail hooks:** the outside-click and Esc hooks now run on their own small thread with its own message loop, so a busy main thread can never hold up mouse or keyboard input. They still exist only while a card is open, and they still post the close to the main thread.
- The folder is still called `src-tauri/`, to avoid moving every file. Renaming it is a separate, mechanical change.
- The tray's "Open user.css" item stays, so the menu is unchanged, although nothing reads `user.css` any more.
- Checked: `cargo build --release`, `cargo test --release --workspace` (191 core tests and 6 guard tests pass; 198 core tests before: 9 tests of deleted web code removed, 2 tray menu tests added), `cargo clippy --release --workspace --all-targets` with no warnings, off-screen renders regenerated, and the exe's version info, icon and manifest read back. Not checked live: everything in checklist item 13. The new exe has not been started.

## Part 5: launcher and Dock

Pending.

## Part 6: resource benchmarks

| Build | Private memory | Processes |
|---|---|---|
| WebView2 before browser flags | 200 MB | 15 |
| WebView2 after browser flags (on `main`) | 153 MB | 11 |
| Direct2D prototype (clock card and Island only) | 12 MB | 1 |
| Native Margin (N8b, no Tauri) | measured during your `test` | |

Memory can only be measured with the app running, so native figures wait for `test`.

## Part 7: live test checklist

Written for what exists now (N2 to N8b); extended when later milestones land. Close games and fullscreen apps first. The running (old) Margin must be stopped and `target/release/margin-core.exe` started.

1. **Bar:** the clock (JetBrains Mono) at the end; the icon pill at the start. Switch between apps, including a Store app: icon, glow, red dot and a quick crossfade follow. Hover the pill for about a quarter second: "App Name · Window Title" opens below, closes at once when you leave. On the bare desktop the pill hides and hovering that spot does nothing.
2. **Bar edges:** change `bar.edge` in config to left, right and bottom: the pill stands upright on the sides, the tooltip opens towards the screen.
3. **Island:** idle shows the date; play music: cover, title, four bars; pause: bars still. Hover: controls open, stay open while you click previous, play and next, and across a track change. Flick the mouse to the very top edge: it still catches. Island sits at the top edge (not 38px low).
4. **Fullscreen:** fullscreen a video: bar and Island hide; leave fullscreen: they return. Try with focus on the other monitor.
5. **Cards:** Clock, Weather (city should already be Ho Chi Minh City), System, Batteries, Now Playing, Focus timer: compare against the design; try the buttons on Now Playing and Focus without the foreground app losing focus; Focus end sound.
6. **Locked cards:** outside edit mode, clicking a card's background reaches the desktop icons behind it. Its buttons, and the Notes rows and field, still work.
7. **Edge cases:** Win+D, restart Explorer, unplug or change scaling of the second monitor.
8. **Resources:** idle CPU in Task Manager (should be about 0) and private memory. Task Manager shows one `Margin` process (plus `margin-guard`) and no `msedgewebview2.exe` children.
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
11. **Zen Rail:**
   - In Settings choose Zen Rail: every card disappears, and three chips appear before the bar clock (weather, CPU · RAM, battery or plug). Values update every few seconds. Back to Canvas: the cards return where they were.
   - Click each chip: its card opens beside the chip, inside the screen. Click the same chip, the desktop, another app, or press Esc: it closes, and Esc does not reach the app behind. Click a second chip while one card is open: only the new one is open.
   - Move the bar to the left and right edges: chips stand upright with the icon over the value; the card opens towards the screen.
   - Turn single chips off in Settings and turn a widget off: its chip goes. Fullscreen a video with a card open: the card closes with the bar.
   - Right-click the bar clock in Zen Rail: "Edit widgets" is greyed and Alt+E does nothing.
12. **Settings window:**
   - Open it from the tray and from the bar's right-click menu; opening it again brings the same window forward. It is 480px wide (crisp at 100% and 125%), in dark or light Ink to match the mode.
   - Without the mouse: Tab and Shift+Tab walk every control with a visible red ring (disabled ones are skipped), Space and Enter toggle, Esc closes.
   - Each change applies at once and shows in `config.toml`: layout, chips, widgets, material, mode, bar edge, Start with Windows. Edit the file by hand while Settings is open: the window follows.
   - Type a new Edit widgets key (e.g. `Ctrl+Alt+W`) and press Enter: it works right away. Type `E` alone: the window says it is not valid and nothing is saved. Type a Vietnamese city with UniKey and press Enter or Tab: the weather card follows.
   - Narrator reads each control with its state (for example "Weather chip, on").
13. **N8b, no Tauri:**
   - **Tray:** the icon is in the notification area with the Margin icon; hover shows "Margin – glass / dark". Left click and right click both open the menu, in dark or light to match Windows. Every item works: Settings, Material, Mode, Clock digits, Desktop widgets, Widgets shown, Edit widgets, Start with Windows, Open config.toml, Open user.css, Open logs folder, Reload config. The check marks match config after each change. The menu closes on an outside click or Esc.
   - **Explorer restart:** restart Explorer in Task Manager. The tray icon comes back, and the bar keeps its space.
   - **Quit:** tray Quit Margin. The bar, Island, cards and tray icon all go, the taskbar space is returned, and the process is gone from Task Manager.
   - **Hotkeys:** Alt+E (Edit widgets) and Esc while editing work as before.
   - **Single instance:** start `margin-core.exe` a second time while it runs. Nothing new appears, and `core.log` has "second instance blocked; exiting". Also try it while an older Tauri build is running: still blocked.
   - **Autostart:** turn on Start with Windows. The `Run` key has the quoted exe path. Sign out and back in: Margin starts once.
   - **Crash restore:** end `margin-core.exe` in Task Manager (End task). `margin-guard` gives back the bar's space within a few seconds.
   - **Sign out with Margin running:** sign back in. No stale reserved bar space is left.
   - **Settings:** type a new city and click the X without pressing Enter or Tab. Reopen Settings: the city was saved. Type in a field and press Esc: nothing is saved.
   - **Zen Rail:** with a card open, the mouse and keyboard stay smooth everywhere. Outside clicks and Esc still close the card.
   - **Explorer:** right-click `margin-core.exe`, Properties, Details: description "Margin", version 0.1.0. The file shows the Margin icon.

