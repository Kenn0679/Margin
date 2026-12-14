# Margin: PixelPerch feature migration plan (N12-N17)

Persistent master roadmap. Execute one milestone at a time, across as many sessions as needed.
Tick the `[x]` boxes in this file as work lands, so a fresh session can resume from the first
unchecked box without re-deriving context.

Source of ideas: [PixelPerch](https://github.com/Rover1218/PixelPerch) by Rover1218, MIT licence.
We port **behaviour and structure**, written natively in Margin's own stack and Ink design.
Anything adapted from PixelPerch source carries an attribution comment (see rule 4).

Baseline when this plan was written: branch `native-ui`, N1-N11 done (native bar, Island, widgets,
Settings, launcher, dock, D3D11 wallpaper). See `NATIVE_UI_HANDOVER_REPORT.md`.

---

## Rules and architectural constraints (apply to every milestone)

1. **Stack lock.** Pure Rust + Win32 + Direct2D + DirectWrite + Direct3D 11 + Core Audio, all in
   `src-tauri/src/`. **No** WebView2, Tauri, Node.js, or WinRT `Windows.UI.Composition`.
   PixelPerch's compositor backdrop blur ("P6, real glass") is **skipped permanently**.
   Glass stays the Ink translucent fill without backdrop blur. Other WinRT or COM APIs are used
   only when no Win32 equivalent exists, and each such use is named in the handover report.
2. **Design governance.** Read `.claude/DESIGN_FROZEN.md` in full before every milestone. Use the
   locked Ink tokens only: Dark Glass `#111114`, Dark Solid `#121215`, Dark text `#F4F4F6`, Light
   Glass `#F8F8FA`, Light Solid `#FFFFFF`, panel glass alpha `0.92` Dark / `0.94` Light (the
   launcher and popover fill), 1px neutral hairlines, Ink Red `#EF4444` Dark / `#E11D48` Light,
   `Inter` and `JetBrains Mono`. No warm, cream, amber or ad-hoc colours, no gradients on surfaces,
   no colours extracted from wallpaper. Whenever a milestone changes layout, tokens, config keys or
   user-facing behaviour, update `.claude/DESIGN_FROZEN.md`, keep it `STATUS: FROZEN`, and refresh
   `DESIGN.md` (mirror) **in the same commit**.
3. **Vietnamese IME / UniKey.** Every text input uses the existing native borderless Win32 `EDIT`
   popup host pattern (Notes card, launcher field, Settings city). Never a custom Direct2D text
   box. Reuse the existing host helpers; do not write a second one.
4. **Zero idle cost and attribution.**
   - A closed or inactive tab does no polling, timers, hooks, threads or network. Work starts in
     `Panel::open` and stops in `Panel::close`. Background features that must run while closed
     (reminders, clipboard capture, screen time) run only while their tab is enabled and are
     stopped by `Drop` when disabled.
   - Code adapted from PixelPerch carries `// Adapted from PixelPerch (MIT, (c) Rover1218)`.
     Each milestone's section in `NATIVE_UI_HANDOVER_REPORT.md` lists what was adapted. Add the
     MIT notice once to a `THIRD_PARTY_NOTICES.md` in N12.
   - **The Notifications tab is skipped** (needs signed MSIX package identity and an admin-trusted
     certificate). Not planned. Also not planned: installer, signed updater, MSIX, i18n packs, AI
     brand-logo tab.
5. **Milestone checkpoint (definition of done).** A milestone is done only when all of these hold:
   - [ ] unit tests for the new logic (pure logic separated from Win32 so it is testable);
   - [ ] `cargo build --release`;
   - [ ] `cargo test --release --workspace`;
   - [ ] `cargo clippy --release --workspace --all-targets` with **zero** warnings;
   - [ ] gallery PNGs regenerated and inspected in `target/ui-gallery/` (100% and 125%);
   - [ ] `NATIVE_UI_HANDOVER_REPORT.md` updated (what changed, deviations, "not checked live");
   - [ ] `[x]` boxes updated in this file;
   - [ ] one clean git commit (spec files included when rule 2 applies).
   Never claim a check that was not run. Live checks that were not run are listed as such.

### Stop-and-ask items (ask before building, not after)

- Any config key, data file, or network endpoint **not named in this plan**.
- Any new error or status code, or a deviation from an existing schema.
- Any change to frozen tokens, or any use of wallpaper-derived colour.
- A conflict between the frozen spec and a milestone item (the spec wins until updated).

### Known spec conflicts this plan resolves (spec must be edited in the milestone that causes them)

| Frozen spec says | Milestone that changes it |
|---|---|
| Island hover is 360x132, display-only progress, "no seeking" | N12 (tabbed panel), N13 (seek bar) |
| Launcher: "No web search, suggestions or other content. No motion." | N13 (calculator, Settings pages, recents, web fallback) |
| Island size ease 220ms | N12 (spring easing, reduced-motion respected) |
| Dock "at most 32 slots", no power control | N17 |

### Data and network footprint (for the privacy page; each new item needs its milestone's note)

| Item | Milestone | Where |
|---|---|---|
| LRCLIB lyrics lookup (title + artist), optional, off by default | N13 | network |
| ICS calendar feeds (user-pasted secret links) every 30 min | N14 | network |
| Wallhaven, Bing Daily, Picsum | N16 | network |
| `%USERPROFILE%\.margin\`: `todo.json`, `reminders.json`, `calendars.json` (DPAPI), `clipboard\`, `shelf.json`, `screentime.json`, `screenshots\` | N13-N15 | disk |

---

## Shared building blocks (built in N12, reused after)

- `Panel` trait: `open`, `close`, `draw`, `action`, `event`, plus defaults for `on_hover`,
  `holds_open`. Registered in a `PanelId` list.
- `HitRegion` registry: panels push regions while drawing, clicks are matched against them.
- `kept` store: JSON written atomically (temp file then rename); an unreadable file is renamed
  `*.bad` and the tab starts empty; contents never logged.
- Per-tab enable switches in Settings and `config.toml` (`[island] tabs = [...]`, new keys are
  listed in the spec in the same commit).

---

## Milestone N12 (P0): Island Panel shell and motion polish

Goal: the Island's hover state becomes a tabbed panel that later milestones fill.

- [ ] Read spec, handover report, `island.rs`, `ui/window.rs`, `ui/launcher_panel.rs`, `notes_card.rs`.
- [ ] `Panel` trait, `PanelId`, and a tab strip (11px tracked uppercase labels, Ink Red active underline, 28px targets).
- [ ] Island hover grows into the panel downward from the same 5px line; the current media
      controls become the first tab (Music), unchanged in look until N13.
- [ ] `HitRegion` registry shared by all panels.
- [ ] Atomic JSON store with corrupt-file quarantine (`*.bad`), tests for torn write and corrupt file.
- [ ] Per-tab enable/disable toggles in Settings (applies immediately through `config.toml`).
- [ ] Panel lifecycle test: a closed tab owns no thread, timer, hook or handle.
- [ ] Denser-tint fallback: when Windows "Transparency effects" is off
      (`HKCU\...\Themes\Personalize\EnableTransparency` = 0) raise Glass alpha to a legible floor
      (at least 0.92 Dark / 0.94 Light) on all Glass surfaces. Re-read on settings change.
- [ ] Spring easing for Island and panel size changes (replaces the 220ms ease), snapping instantly
      under Windows reduced motion ("show animations" off). No per-frame work while idle.
- [ ] `THIRD_PARTY_NOTICES.md` with the PixelPerch MIT notice.
- [ ] Spec: tabbed Island panel layout, tab strip, spring motion, transparency fallback, new
      config keys. Refresh `DESIGN.md`.
- [ ] Milestone checkpoint (rule 5) and commit.

## Milestone N13 (P1): reuse tabs and full game search

- [ ] **Music tab:** seek bar (drag and click, only when the player allows it), volume, optional
      LRCLIB synced lyrics (`[island] lyrics`, default off), with an offline fallback: no network
      or no match shows the track info only, never an error banner; short timeout, one request per
      track, results cached in memory.
- [ ] **Search tab:** reuse the launcher index and fuzzy ranking.
  - [ ] Index Internet Shortcut (`.url`) game protocols (`uplay:`, `steam:`,
        `com.epicgames.launcher:` and the existing fixed allowlist) from Start Menu and Desktop.
  - [ ] Desktop folders (user and public) and `shell:AppsFolder` entries that are **not** `!`
        package entries (registered desktop apps), deduplicated by the existing priority order.
  - [ ] Inline calculator (pure parser, no `eval`, tested).
  - [ ] Settings pages (`ms-settings:` allowlist).
  - [ ] Last 10 opened items when the query is empty.
  - [ ] Web search fallback row ("Search the web for ..."), opened in the default browser, never
        automatic.
  - [ ] Text field is the native `EDIT` host.
- [ ] **Widgets tab:** weather summary, drives (used/total bars, Ink Red fill), and a quick link
      that opens or starts the Focus Timer.
- [ ] **Notes and Todo tab:** Notes reuse `notes.json`; Todo adds tasks with natural-language
      dates (`"pay rent friday"`, tested pure parser), overdue in Ink Red, done items folded under
      "N done". Input through native `EDIT` only.
- [ ] Spec: Music seek, launcher extras (replace "No web search ..."), new tabs, new files and the
      LRCLIB endpoint. Refresh `DESIGN.md`.
- [ ] Milestone checkpoint and commit.

## Milestone N14 (P2): Calendar, Clipboard History, File Shelf

- [ ] **Calendar and reminders:** month grid; natural-language reminder parser (`"call mum 6pm"`,
      `"tea in 5 min"`, `"dentist tomorrow 9:30"`) with a live "understood as ..." line; reminders
      in `reminders.json` kept a week past due; Island toast when due; missed reminders (PC off or
      fullscreen) shown on next start/exit; a single wait timer that exists only while reminders
      exist. Input in native `EDIT`.
- [ ] **ICS feeds:** read-only Google, Outlook and Todoist links; link validated on paste with an
      event count; stored DPAPI-encrypted in `calendars.json`; refresh every 30 minutes only while
      the tab is enabled; 10-minute-before alerts (switchable). Parser handles RRULE basics,
      all-day events, time zones; tested with fixtures. Network is HTTPS only, size-capped.
- [ ] **Clipboard history:** up to 200 items (pictures capped at 200 MB total), pin, search (native
      `EDIT`), paste, drag-out. Capture runs only while the tab is enabled, uses
      `AddClipboardFormatListener`. Password-manager formats
      (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`=0,
      `CanUploadToCloudClipboard`=0) are excluded by default; anything stored as text is
      DPAPI-encrypted. A delete-all action.
- [ ] **File shelf:** OLE drop target on the Island panel and drag-out (`DoDragDrop`); Copy/Move
      toggle; entries stored as paths in `%USERPROFILE%\.margin\shelf.json`, missing files shown
      as unavailable, never deleted by us; files are not copied on drop.
- [ ] Spec: Calendar, Clipboard, Shelf layouts, files, ICS endpoint. Refresh `DESIGN.md`.
- [ ] Milestone checkpoint and commit.

## Milestone N15 (P3): system tabs, OSD popups, Space-to-Preview

- [ ] **Quick Controls tab:** reuse `audio_devices.rs` for volume and devices. Add brightness
      (DDC/CI through `dxva2` for external monitors, WMI `WmiMonitorBrightness` for internal),
      Wi-Fi (`wlanapi`), Bluetooth and Airplane/radios (radio management), Night Light. Tiles that
      the PC lacks are greyed and sorted last. Night Light has no public API: use the documented
      fallback if the CloudStore blob is not usable, and say so in the report.
- [ ] **Island OSD popups:** one Ink overlay in the Island for volume, brightness, mic mute, Caps
      Lock and Bluetooth connect/disconnect; shows briefly, no polling when idle (event-driven:
      Core Audio callbacks, keyboard state on key events). Never shown over a fullscreen game
      unless the Island itself is allowed there.
- [ ] **Task Manager tab:** lightweight process list sampled only while open, CPU/RAM per row,
      end-task with a confirm, protected system processes excluded.
- [ ] **Screen Time tab:** per-app foreground time, today and 7 days, persisted in
      `screentime.json` (14-day cap), counted only while the tab is enabled, names and minutes
      only.
- [ ] **Tools tab:** screenshot hotkey with region/window/screen capture saved to
      `%USERPROFILE%\.margin\screenshots\`; local file conversion limited to what Windows APIs do
      without Office (image formats via WIC, PDF out of scope until asked). No new third-party
      dependency without asking.
- [ ] **Explorer Space-to-Preview:** a low-level hook or UI Automation on Explorer's selection only
      while enabled, `Space` opens a lightweight Win32/D2D preview popup (images, text, PDF/video
      shown as an icon plus metadata); Space or Esc closes; arrows move to the next file.
- [ ] Spec: Quick Controls, OSD, Task Manager, Screen Time, Tools, Preview. Refresh `DESIGN.md`.
- [ ] Milestone checkpoint and commit.

## Milestone N16 (P4): online wallpaper feeds

- [ ] Wallhaven, Bing Daily and Picsum as sources on top of the N11 D3D11 wallpaper engine
      (static image path first; shader and video modes unchanged).
- [ ] Sections (for example Calm, Nature, Space), cut to the display's aspect ratio, saved in
      `%USERPROFILE%\.margin\wallpapers\`.
- [ ] `"Daily"` auto-rotation: one fetch a day at most, no polling, skipped when offline.
- [ ] **Keep strict Ink tokens: no wallpaper colour extraction.**
- [ ] Settings entries for source and Daily; network endpoints documented.
- [ ] Spec and `DESIGN.md` refresh; milestone checkpoint and commit.

## Milestone N17 (P5): Dock extras, Power controls, watchdog hardening

- [ ] **Power button:** symmetric trailing Dock button (mirrors the leading launcher button) with
      `Lock`, `Sleep`, and `Restart` / `Shut down` that require an inline two-click confirm
      (second click within a short window, otherwise it resets). Hidden or disabled by config.
- [ ] **Adaptive icon compaction** for 24+ pinned apps, extending the existing 32-slot fit.
- [ ] **Live window previews:** DWM thumbnails (`DwmRegisterThumbnail`) on hover, released when
      hidden.
- [ ] **Badge counters** on Dock icons (taskbar progress/overlay information where Windows
      exposes it; no notification-listener API, rule 4).
- [ ] **Drag-to-reorder** pinned icons (writes `[dock] pinned`).
- [ ] **Drop a file onto an app icon** to launch the app with that file.
- [ ] **`Win+1..9`** shortcuts for the first nine Dock slots (only while the Dock is enabled,
      registered/unregistered with it).
- [ ] **All-edge and all-monitor Dock placement** (bottom, top, left, right; one monitor or all).
- [ ] **`margin-guard` hardening:** restore the Windows taskbar on every exit path including both
      processes being killed (startup self-heal from the state file), with tests.
- [ ] Spec: Dock power button, compaction, previews, badges, reorder, placement. Refresh `DESIGN.md`.
- [ ] Milestone checkpoint and commit.

---

## Resume protocol (read this first in a new session)

1. Read `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md`, this file, and the
   newest sections of `NATIVE_UI_HANDOVER_REPORT.md`.
2. Find the first milestone with an unchecked box; do not start a later milestone.
3. Keep unrelated working-tree changes untouched; commit only the milestone's files.
4. Finish with the rule 5 checkpoint. Update the boxes before committing.

## Progress

| Milestone | Scope | State |
|---|---|---|
| N12 | Island Panel shell, motion polish | [ ] |
| N13 | Music, Search, Widgets, Notes and Todo | [ ] |
| N14 | Calendar, Clipboard, File Shelf | [ ] |
| N15 | Quick Controls, OSD, Task Manager, Screen Time, Tools, Preview | [ ] |
| N16 | Online wallpaper feeds | [ ] |
| N17 | Dock extras, Power, watchdog | [ ] |
