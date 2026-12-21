# Margin: PixelPerch feature migration plan (N12-N17)

Historical migration record for N12–N17. The [Desktop Themes checklist](DESKTOP_THEME_IMPLEMENTATION_PLAN.md) tracks current product work. The open N17 checkpoint records unfinished migration verification.

Desktop Themes extends the existing native Settings and config reload paths. Pure uses the inverse of `[widgets].enabled`. Scoped Apply writes the selected wallpaper and widget fields atomically. Gallery Local stores version 1 of `desktop-themes.json` beside `config.toml` and uses the native Win32 EDIT popup for naming. The [Desktop Themes handover](NATIVE_UI_HANDOVER_REPORT.md#desktop-themes-2026-12-15) records verification for this feature.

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
   - **Notifications was deferred during N12–N17.** Notification Station reverses that decision after validation of the unpackaged path. NS4 replaces the Island Task Manager tab with Notifications and retains the Dock's confirmed End task action. See the [Notification Station plan](NOTIFICATION_STATION_PLAN.md). The original exclusions also covered an installer,
     signed updater, MSIX, i18n packs and an AI brand-logo tab.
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

### N13-N17 checkpoint cadence

For N13-N17, add the milestone's tests, pass `cargo check --workspace --all-targets`, freeze the design and mirror, and commit the implementation before continuing. Run the aggregate release checks, inspect both gallery scales, update the handover, and restart after N17. The progress table records implementation through compile check. Final verification is recorded separately.

### Stop-and-ask items (ask before building, not after)

- Any config key, data file, or network endpoint **not named in this plan**.
- Any new error or status code, or a deviation from an existing schema.
- Any change to frozen tokens, or any use of wallpaper-derived colour.
- A conflict between the frozen spec and a milestone item (the spec wins until updated).

### Known spec conflicts this plan resolves (spec must be edited in the milestone that causes them)

| Frozen spec says | Milestone that changes it |
|---|---|
| Island hover is 360x132, display-only progress, "no seeking" | N12 (tabbed panel), N13 (seek bar) |
| Dock shortcut has separate windowed/fullscreen behavior and only reveals an existing Topbar on its display | N12 (one summon hold for Dock, Topbar, and Island on the active monitor) |
| Launcher opens a standalone window | N12 (shared Island shell and Search routing boundary), N13 (Island Search with native EDIT replaces the window) |
| Launcher: "No web search, suggestions or other content. No motion." | N13 (calculator, Settings pages, recents, web fallback) |
| Island size ease 220ms | N12 (spring easing, reduced-motion respected) |
| Dock "at most 32 slots", no power control, left click on a multi-window app cycles windows, bottom-only single monitor | N17 (D1-D4) |

### Data and network footprint (for the privacy page; each new item needs its milestone's note)

| Item | Milestone | Where |
|---|---|---|
| LRCLIB lyrics (`https://lrclib.net/api/get-cached`, optional, off by default) and explicit Google fallback (`https://www.google.com/search`) | N13 | network |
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

### Locked overlay and search decisions (N12–N13)

- **One global summon hotkey.** Default `Alt+B`. `[dock] hotkey` and
  `[overlay] summon_hotkey` configure the same action and share one registration. Shortcuts &
  Location has exactly three shortcut pills: **Show Dock & Topbar** (`Alt+B`), **Search**
  (`Alt+Space`), and **Edit widgets** (`Alt+E`).
- **One summon hold.** Resolve the target from the foreground app's monitor, then the cursor's
  monitor, then the primary. Shell/desktop focus uses the cursor fallback. Summon the Dock and
  Topbar (+ Island) together on that monitor. Per-monitor fullscreen detection never blocks
  the shortcut. The hold bypasses fullscreen hiding for the summoned surfaces and raises them
  and any popover opened from them to `HWND_TOPMOST` with `SWP_NOACTIVATE` over maximized and
  borderless-fullscreen windows. Keep per-monitor coverage tracking and the regular AppBar
  work-area reservation active.
- **Dismiss together.** A second press, Esc, launching or switching apps, or pointer entry
  followed by exit when no popover or input is active ends the hold. Demote the summoned surfaces
  together, including any associated popovers, restore normal placement and Z-order, and resume
  per-monitor fullscreen hiding.
- **One Search destination.** N12 establishes the Island shell and its tab lifecycle. In N13,
  route `Alt+Space` and the Topbar/Dock search icons directly to Island **Search** on the active
  monitor, with a fullscreen visibility override, `HWND_TOPMOST`, and focus on its native Win32
  `EDIT` host for Vietnamese UniKey IME. Keep `launcher.rs` as the shared pure-Rust search,
  index, calculator, and history backend. Retire the standalone window in `launcher_panel.rs`
  when Island Search lands in N13.
- **Island hold-open contract.** A tab-header click, focus on any Island native Win32 `EDIT`
  host, or a drag onto File Shelf sets `holds_open = true` until Esc or an outside click dismisses
  the Island. N12 establishes the contract. Search EDIT and File Shelf connect to it when their
  tabs land in N13 and N14, respectively.

---

## Milestone N12 (P0): Island Panel shell and motion polish

Goal: the Island's hover state becomes a tabbed panel that later milestones fill.

- [x] Read spec, handover report, `island.rs`, `ui/window.rs`, `ui/launcher_panel.rs`, `notes_card.rs`.
- [x] `Panel` trait, `PanelId`, and a tab strip (initial N12 treatment: 11px tracked uppercase labels, Ink Red active underline, 28px targets). The current design uses icon tabs with tooltips and an Ink Red active dot. See DESIGN.md.
- [x] Island hover grows into the panel downward from the same 5px line; the current media
      controls become the first tab (Music), unchanged in look until N13.
- [x] `HitRegion` registry shared by all panels.
- [x] Unified summon hold and active-monitor placement for Dock, Topbar (+ Island), and their
      popovers, with one configurable hotkey and coordinated dismissal.
- [x] Island hold-open lifecycle for tab clicks, with hooks for native input and File Shelf drag.
- [x] Atomic JSON store with corrupt-file quarantine (`*.bad`), tests for torn write and corrupt file.
- [x] Per-tab enable/disable toggles in Settings (applies immediately through `config.toml`).
- [x] Panel lifecycle test: a closed tab owns no thread, timer, hook or handle.
- [x] Denser-tint fallback: when Windows "Transparency effects" is off
      (`HKCU\...\Themes\Personalize\EnableTransparency` = 0) raise Glass alpha to a legible floor
      (at least 0.92 Dark / 0.94 Light) on all Glass surfaces. Re-read on settings change.
- [x] Spring easing for Island and panel size changes (replaces the 220ms ease), snapping instantly
      under Windows reduced motion ("show animations" off). No per-frame work while idle.
- [x] `THIRD_PARTY_NOTICES.md` with the PixelPerch MIT notice.
- [x] Spec: tabbed Island layout and hold-open behavior, spring motion, transparency fallback,
      unified summon, three shortcut labels, and config keys. Refresh `DESIGN.md`.
- [x] Milestone checkpoint (rule 5) and commit.

## Milestone N13 (P1): reuse tabs and full game search

- [x] **Music tab:** seek bar (drag and click, only when the player allows it), volume, optional
      LRCLIB synced lyrics (`[island] lyrics`, default off), with an offline fallback: no network
      or no match shows the track info only, never an error banner; short timeout, one request per
      track, results cached in memory.
- [x] **Search tab:** reuse the launcher index and fuzzy ranking.
  - [x] Route all launcher entry points to Island Search, including the tray action. Override
        fullscreen hiding on the active monitor and focus the native field. Retire the
        standalone `launcher_panel.rs` window in the same milestone.
  - [x] Index Internet Shortcut (`.url`) game protocols (`uplay:`, `steam:`,
        `com.epicgames.launcher:` and the existing fixed allowlist) from Start Menu and Desktop.
  - [x] Desktop folders (user and public) and `shell:AppsFolder` entries that are **not** `!`
        package entries (registered desktop apps), deduplicated by the existing priority order.
  - [x] Inline calculator (pure parser, no `eval`, tested).
  - [x] Settings pages (`ms-settings:` allowlist).
  - [x] Last 10 opened items when the query is empty.
  - [x] Web search fallback row ("Search the web for ..."), opened in the default browser, never
        automatic.
  - [x] Text field is the native `EDIT` host.
- [x] **Widgets tab:** weather summary, drives (used/total bars, Ink Red fill), and a quick link
      that opens or starts the Focus Timer.
- [x] **Notes and Todo tab:** Notes reuse `notes.json`; Todo adds tasks with natural-language
      dates (`"pay rent friday"`, tested pure parser), overdue in Ink Red, done items folded under
      "N done". Input through native `EDIT` only.
- [x] Spec: Music seek, launcher extras (replace "No web search ..."), new tabs, new files and the
      LRCLIB endpoint. Refresh `DESIGN.md`.
- [x] Milestone checkpoint and commit.

## Milestone N14 (P2): Calendar, Clipboard History, File Shelf

- [x] **Calendar and reminders:** month grid; natural-language reminder parser (`"call mum 6pm"`,
      `"tea in 5 min"`, `"dentist tomorrow 9:30"`) with a live "understood as ..." line; reminders
      in `reminders.json` kept a week past due; Island toast when due; missed reminders (PC off or
      fullscreen) shown on next start/exit; a single wait timer that exists only while reminders
      exist. Input in native `EDIT`.
- [x] **ICS feeds:** read-only Google, Outlook and Todoist links; link validated on paste with an
      event count; stored DPAPI-encrypted in `calendars.json`; refresh every 30 minutes only while
      the tab is enabled; 10-minute-before alerts (switchable). Parser handles RRULE basics,
      all-day events, time zones; tested with fixtures. Network is HTTPS only, size-capped.
- [x] **Clipboard history:** up to 200 items (pictures capped at 200 MB total), pin, search (native
      `EDIT`), paste, drag-out. Capture runs only while the tab is enabled, uses
      `AddClipboardFormatListener`. Password-manager formats
      (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`=0,
      `CanUploadToCloudClipboard`=0) are excluded by default; anything stored as text is
      DPAPI-encrypted. A delete-all action.
- [x] **File shelf:** OLE drop target on the Island panel and drag-out (`DoDragDrop`); Copy/Move
      toggle; entries stored as paths in `%USERPROFILE%\.margin\shelf.json`, missing files shown
      as unavailable, never deleted by us; files are not copied on drop.
- [x] Spec: Calendar, Clipboard, Shelf layouts, files, ICS endpoint. Refresh `DESIGN.md`.
- [x] Milestone checkpoint and commit.

## Milestone N15 (P3): system tabs, OSD popups, Space-to-Preview

- [x] **Quick Controls tab:** reuse `audio_devices.rs` for volume and devices. Add brightness
      (DDC/CI through `dxva2` for external monitors, WMI `WmiMonitorBrightness` for internal),
      Wi-Fi (`wlanapi`), Bluetooth and Airplane/radios (radio management), Night Light. Tiles that
      the PC lacks are greyed and sorted last. Night Light must use a safe documented gamma-ramp
      fallback or disable the tile if unsupported. Never write undocumented CloudStore binary
      blobs. Record which behavior is available in the handover report.
- [x] **Island OSD popups:** one Ink overlay in the Island for volume, brightness, mic mute, Caps
      Lock and Bluetooth connect/disconnect; shows briefly, no polling when idle (event-driven:
      Core Audio callbacks, keyboard state on key events). Never shown over a fullscreen game
      unless the Island itself is allowed there.
- [x] **Task Manager tab:** lightweight process list sampled only while open, CPU/RAM per row,
      end-task with a confirm, protected system processes excluded.
- [x] **Screen Time tab:** per-app foreground time, today and 7 days, persisted in
      `screentime.json` (14-day cap), counted only while the tab is enabled, names and minutes
      only.
- [x] **Tools tab:** screenshot hotkey with region/window/screen capture saved to
      `%USERPROFILE%\.margin\screenshots\`; local file conversion limited to what Windows APIs do
      without Office (image formats via WIC, PDF out of scope until asked). No new third-party
      dependency without asking.
- [x] **Explorer Space-to-Preview:** a low-level hook or UI Automation on Explorer's selection only
      while enabled, `Space` opens a lightweight Win32/D2D preview popup (images, text, PDF/video
      shown as an icon plus metadata). Require focus on Explorer's file list (`DirectUIHWND` /
      `SysListView32`). Leave Space untouched in rename/search `Edit` controls and when file-list
      focus cannot be verified. Space or Esc closes the preview. Arrows move to the next file.
- [x] Spec: Quick Controls, OSD, Task Manager, Screen Time, Tools, Preview. Refresh `DESIGN.md`.
- [x] Milestone checkpoint and commit.

## Milestone N16 (P4): online wallpaper feeds

- [x] Wallhaven (SFW only), Bing Daily and Picsum as sources on top of the N11 D3D11 wallpaper
      engine (static image path first; shader and video modes unchanged).
- [x] Sections (Top, Calm, Nature, Space for Wallhaven), cut to each display's aspect ratio,
      saved in `%USERPROFILE%\.margin\wallpapers\` (latest picture per source and section).
- [x] `"Daily"` auto-rotation: one fetch a day at most, no polling, skipped when offline.
- [x] **Keep strict Ink tokens: no wallpaper colour extraction.**
- [x] Settings entries for source, section, Change daily and Refresh now; endpoints documented.
- [x] Spec and `DESIGN.md` refresh; milestone checkpoint and commit.

## Milestone N17 (P5): Dock parity with PixelPerch (D1-D5), power controls, watchdog hardening

Goal: the Dock behaves like PixelPerch's dock (`src/taskbar/*`, MIT) while keeping Margin's Ink
look: floating pill, 2px hover rise, no icon zoom ("lens"), no notch shape, tray/clock/audio stay
in the Topbar, no notification counts, no tray-host (`Shell_TrayWnd`) replacement. Dock code lives
in `dock.rs` and new `dock_*.rs` files. Every sub-phase ends with `cargo check --workspace
--all-targets`, its tests, the frozen spec + mirror, and a commit.

Locked defaults and guards:

- `[dock] show_power_button = true`. Lock, Sleep, and Restart / Shut down with a 2-click inline
  confirm (the second click within a short window, otherwise it resets).
- Number shortcuts `Alt+1..9` are **opt-in** (off by default); **no persistent `WH_KEYBOARD_LL`
  hook** by default. Registered only while the Dock is enabled and the option is on.
- Reserve screen space (AppBar mode) is opt-in: `[dock] reserve_space = false`; active only in
  `always_show`; tracked by `margin-guard`.
- Windows taskbar pin import: automatic, once, only when `[dock] pinned` is unset, plus a manual
  "Import Windows taskbar pins" action in Settings.
- `margin-guard` persists the original Windows `ABS_AUTOHIDE` state before the taskbar is toggled
  and restores it on exit or crash.
- DWM previews (`DwmRegisterThumbnail`) and their 120 ms leave-check timer exist only while the
  preview popup is open; released at once on dismiss or fullscreen.
- Left click on an app with several windows brings the most recent window forward, then cycles
  subsequent clicks; `Ctrl+Click` opens the window picker; middle click opens a new window.
- Dock `End task` needs a confirmation and a PID + creation-time check; never Margin or Explorer.
- `HSHELL_GETMINRECT` (minimise animation target) is tested on Windows 11 and skipped cleanly when
  Explorer wins.

- [x] **D1 clicks, menus, keys (done):** cycling on multi-window click (`Ctrl+Click` opens the picker,
      middle click new window); End task with confirmation and an id + creation-time check;
      opt-in `Alt+1..9` (Shift for a new window), no keyboard hook; power button (Lock, Sleep,
      two-pick Restart / Shut down); adaptive compaction (existing 32-slot fit now counts the
      power button).
- [x] **D1b done:** Dock menu on the launcher button (Settings, Edit widgets, Always show toggle,
      Show / Hide Windows taskbar, Quit), flash indicator from the shell hook, "more" overflow
      button. Not done: Pause and Restart entries (Margin has no restart path), and the
      `HSHELL_GETMINRECT` minimise target (needs a live Windows 11 test; skipped).
- [x] **D2 previews done:** DWM thumbnail popup (title per card, Solid fill, 1px hairline), 300 ms
      rest, 120 ms leave check over popup, Dock and gap, released on dismiss, hide and menu.
      Each card has a `×` close button (laptop-friendly; middle click stays as a shortcut). Deviation: the leave check uses a
      bounding gap box instead of PixelPerch's triangle aim test.
- [x] **D3 drag and drop done:** drag-to-reorder pinned icons, drop files on an app to open with it,
      rest-to-raise (700 ms), program or shortcut dropped on the pill is pinned, one-time Windows
      pin import (only when `[dock] pinned` is unset) plus the Settings > Dock action. Unpinned
      order is kept by creation order as before.
- [x] **D4 placement done:** dock speed, "apps on this screen only", opt-in AppBar
      `reserve_space` (always_show only, every dock's AppBar tracked by margin-guard),
      `[dock] edge` (bottom/top/left/right), `[dock] monitor = "all"` (one dock per monitor),
      smart_hide also hides while a window is maximised or snapped under the Dock.
- [x] **D5 hardening done:** startup self-heal of a dead run's guard state file (taskbar shown, stale
      AppBars removed), Dock AppBar HWND listed in the guard file before `ABM_NEW`. The
      `ABS_AUTOHIDE` persistence has nothing to guard yet: Margin hides the taskbar window and
      never toggles Windows' auto-hide setting.
- [x] Spec: picker, previews, drag and drop, overflow, flash, Dock menu, speed, reserve space, this
      screen, taskbar pins, power button, shortcuts, Dock Settings page. `DESIGN.md` refreshed.
- [ ] Milestone checkpoint and commit.

---

## Resume protocol for migration maintenance

1. Read `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md`, this file, and the
   newest sections of `NATIVE_UI_HANDOVER_REPORT.md`.
2. Use the unchecked boxes to track verification when revisiting this migration.
3. Keep unrelated working-tree changes untouched; commit only the milestone's files.
4. Finish with the rule 5 checkpoint. Update the boxes before committing.

## Progress

| Milestone | Scope | State |
|---|---|---|
| N12 | Island Panel shell, motion polish, unified Dock and Topbar summon | [x] |
| N13 | Music, Search, Widgets, Notes and Todo | [x] |
| N14 | Calendar, Clipboard, File Shelf | [x] |
| N15 | Quick Controls, OSD, Task Manager, Screen Time, Tools, Preview | [x] |
| N16 | Online wallpaper feeds | [x] |
| N17 | Dock parity D1-D5, Power, watchdog | [ ] |

## Notification Station checkpoint

- [x] NS0 đối chứng lịch sử: sparse package xác nhận identity, đọc toast và nhận callback Win32 trên máy thật.
- [x] NS0 unpackaged: exe chạy không cert, không admin trên màn phụ, đọc 3/3 toast bằng poll 1,5 giây. Đăng ký sự kiện trả `0x80070490`.
- [x] NS0: đọc được toast trong Do Not Disturb và xác nhận Windows lọc sender đã tắt thông báo. Đã khôi phục công tắc sender.
- [x] NS0 unpackaged: release build, workspace tests và Clippy đạt sau khi gỡ identity.
- [x] NS1 identity đã bỏ theo yêu cầu mới. Chờ Ken xác nhận NS0 unpackaged trước NS2.
- [x] Ken duyệt kết quả NS0 và chốt đường unpackaged. NS2 bổ sung feed thuần và worker STA. UI chỉ nối worker ở NS3.
- [x] NS3: tab Notifications, toast và Settings đã có gallery offscreen cho 12 tổ hợp màu, chất liệu và DPI.
- [x] Ken kiểm tra NS3 trên máy thật và xác nhận tab đọc được toast Windows.
- [x] Phần A: giữ Island khi có toast qua smart-hide, thêm công tắc DND, mã chẩn đoán và nút Open app. Qua ba cổng Cargo, fixture hai màn hình và ma trận gallery đã cập nhật.
- [x] Ken duyệt tiếp sau phần A. Bản sửa fullscreen đã vào `main` và nhánh Notifications đã rebase.
- [x] NS4 gỡ Task Manager, giữ Dock End task và chuyển mục `task_manager` trong cấu hình cũ.
- [x] Ken duyệt NS4 qua review và giao Codex chạy NS5.
- [x] NS5 đã chạy hồi quy toast thật, ma trận fullscreen hai màn hình, kiểm tra Dock, gallery và đo tài nguyên. Kết quả và giới hạn nằm trong [báo cáo NS5](NATIVE_UI_HANDOVER_REPORT.md#notification-station-ns5--windows-qa).
- [x] Ken duyệt merge sau NS5 và chấp nhận mức đo +3,7 MiB working set, +1 MiB private memory khi bật và +3,6 MiB working set còn lại khi tắt. Windows giữ WinRT/WIC đã nạp dù worker và cache feed đã dừng.
- [ ] Cần kiểm trong môi trường Windows sạch: cấp quyền lần đầu từ Unspecified hoặc Denied, thu hồi/cấp lại và xác nhận Clear all với lịch sử chỉ có toast thử.
- [ ] Cần kiểm Windows khóa/mở khóa thật. NS5 đã kiểm đường xử lý sự kiện phiên bằng tín hiệu mô phỏng.
