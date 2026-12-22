# Margin native UI: handover report

Branch `native-ui` (every surface is native since N7a; since N8b the app is a pure Rust/Win32 exe with no WebView2 or Tauri; release exe at `target/release/margin-core.exe`). The sections below retain the earlier migration record and live test checklist.

## Notification Station NS0 · 2026-12-20

- Spike Rust Win32 dùng WinRT UserNotificationListener. Trên Windows 11 25H2 build 26200.9974, sparse package đăng ký được, exe xác nhận package identity, API trả Allowed và đọc được toast. Cửa sổ hiển thị nhận một callback Added khớp ID của toast thử. Hộp thoại từ Unspecified chưa được xác minh vì trạng thái ban đầu đã là Allowed.
- Đăng ký với cert chỉ tin cậy theo tài khoản trả 0x800B0109. Kho Trusted People của máy cho phép đăng ký với đúng cert thử Ken đã chấp thuận. Đã xác nhận gỡ package và cert. Xem [kết quả và cách đăng ký](NOTIFICATION_STATION_PLAN.md#kết-quả-ns0--2026-12-20).
- Cargo release build và Clippy với warnings denied đạt sau khi sao chép font build có sẵn vào worktree riêng. Lượt workspace tests ban đầu dừng khi đang biên dịch để tránh ảnh hưởng game. Lượt chạy lại đạt 412 core, 7 guard và bỏ qua 5 bài opt-in.
- Ken đã chốt cho tiếp tục, duyệt luồng toast → hover → danh sách → chi tiết và yêu cầu chỉ dùng màn phụ khi thử tương tác. Hộp thoại từ Unspecified và quyết định ký bản phát hành còn mở.

## Notification Station NS1 · 2026-12-20

- Thêm AppxManifest.xml cho sparse package. Build lấy Name, Publisher và Application ID từ manifest này để nhúng vào exe. `MakeAppx` dựng được gói chưa ký. `mt.exe` đọc resource #1 từ exe release, xác nhận identity khớp và kiểm Common Controls v6 cùng PerMonitorV2.
- Kiểm tra identity trên process hiện tại để nhận biết đường portable và trả Unavailable. NS1 chưa đăng ký package sản phẩm hoặc thay đổi installer. Kiểm tra đăng ký lặp cần gói đã ký được duyệt theo mục 8 của plan.
- Release build, workspace tests (414 core, 7 guard, bỏ qua 5 bài opt-in) và Clippy `-D warnings` đều đạt. Bài portable trả Unavailable trong process test không có package. NS1 chưa có UI mới để chạy trên màn phụ.

## Notification Station NS0 unpackaged · 2026-12-20

- Thay quyết định identity ở trên. Trên Windows 11 Pro 25H2 build 26200.9974, exe Margin chưa package chạy trên `DISPLAY2` với token người dùng thường, một thread WinRT STA. `RequestAccessAsync` và `GetAccessStatus` trả `Allowed`; trạng thái đầu đã là `Allowed` nên chưa thử được hộp thoại từ `Unspecified`.
- Đọc được 3/3 toast Windows qua poll 1,5 giây, độ trễ 426–1.457 ms từ CreationTime. Đăng ký `NotificationChanged` trả `0x80070490`. Exe trả 15700 khi hỏi package identity. Xem [bảng HRESULT và điều kiện thử](NOTIFICATION_STATION_PLAN.md#kết-quả-ns0-unpackaged--2026-12-20).
- Windows Settings được đặt trên màn phụ trước khi thao tác. Khi Do Not Disturb đang bật, listener nhận 2/2 toast gửi với yêu cầu banner bình thường. Khi tắt thông báo của sender thử, không có toast tương ứng trong 16 snapshot. Sau khi bật lại, nhận được toast mới. DND giữ nguyên và công tắc sender đã khôi phục.
- Gỡ phần manifest và kiểm tra identity đã thêm ở NS1. Mã spike nằm ngoài nhánh sản phẩm. Dừng ở NS0 để Ken xác nhận trước NS2.
- Sau khi gỡ identity, release build, workspace tests (412 core, 7 guard, 5 bài opt-in được bỏ qua) và release Clippy `-D warnings` đều đạt. Spike chỉ xác nhận tích hợp WinRT trên máy hiện tại. Các ca thu hồi quyền, vòng đời feed, UI và ngân sách tài nguyên thuộc các mốc tiếp theo.


## Notification Station NS2 · 2026-12-20

- Feed tách biệt WinRT, giữ tối đa 50 mục trong RAM. Snapshot thay thế mục bị Windows xóa, khớp ID và CreationTime, giữ cờ đã đọc và bỏ dựng lại khi khóa snapshot giữ nguyên.
- Worker STA unpackaged sở hữu mọi thao tác listener. Poll 1,5 giây, hủy phép chờ và join khi drop; cấp quyền chỉ theo lệnh UI. Phân biệt Unspecified, Denied, Unavailable và lỗi timeout. Kiểm tra lại quyền trước khi công bố snapshot.
- Unit test kiểm tra feed, lọc, Unicode, thời gian, quyền, thao tác cùng thread qua provider giả và xóa dữ liệu khi thu hồi quyền. Build release, Clippy -D warnings và workspace tests đạt (418 core, 7 guard, 5 opt-in bỏ qua). Chưa thử hộp thoại cấp quyền hoặc thu hồi quyền bằng Windows Settings. UI và config được nối ở NS3.

## Notification Station NS3 · 2026-12-20

- Desktop settings bật tab Notifications và hiện trạng thái Windows notification access. Từ toast thu gọn hoặc thẻ hover, bấm để focus đúng hàng. Bấm hàng đọc chi tiết và đánh dấu đã đọc. Open app dùng Application Activation Manager, với lỗi inline nếu app nguồn không mở được.
- Worker dùng app logo Windows/WIC có giới hạn. Feed, logo và trạng thái chi tiết được dọn khi tắt tab, khóa hoặc ngắt phiên. Clear all cần xác nhận. Windows quản lý việc lọc sender bị tắt thông báo.
- Toast dùng tín hiệu Shell, fullscreen trên màn chứa Island và Focus session khi API có hỗ trợ. Do Not Disturb bật riêng có thể nằm ngoài các tín hiệu này. Chưa kiểm tay hộp thoại từ Unspecified hay thao tác thu hồi quyền trên máy Ken.
- ui-gallery dùng dữ liệu giả và renderer Direct2D/DirectWrite thật. Ảnh offscreen kiểm tra Ink và bố cục theo từng chất liệu. Khúc xạ Liquid từ desktop, hai màn hình, quyền Windows và ngân sách RAM thuộc lượt kiểm thực tế.
- Ma trận nằm trong `target/ui-gallery/notifications-{dark,light}-{frosted,liquid,solid}-{100,125}.png`. Đã kiểm đủ 12 ảnh, cả 100% và 125% DPI. Release build và Clippy `-D warnings` đạt. Workspace tests qua 421 core và 7 guard, bỏ qua 5 bài opt-in. Bài tự động kiểm cấu hình, hit targets của xem chi tiết và xóa riêng, cùng việc dựng ma trận ảnh.
- Dừng sau NS3 để Ken duyệt gallery. Việc gỡ Task Manager khỏi Island và chuyển `task_manager` trong cấu hình thuộc NS4.
## Notification Station · Sửa NS3 phần A

- Toast mới giữ Island trên màn chủ qua nhánh smart-hide khi có cửa sổ che hoặc maximize. Giữ trong vòng đời toast rồi trao quyền hiển thị lại cho quy tắc bình thường. Topbar dùng kết quả smart-hide riêng như trước. Fullscreen/busy/presentation vẫn chặn card.
- Công tắc **Show during Do Not Disturb** mặc định bật ở Settings → Desktop → Island tabs and popups. Khi tắt, kết hợp tín hiệu Quiet Hours đọc theo yêu cầu, Windows Shell và Focus session. Trên màn phụ, đối chiếu công tắc Windows Settings với Quiet Hours khi Off → On → Off, nhận mức 0 → 1 → 0 và đã khôi phục trạng thái gốc. Đây là phép kiểm tín hiệu hệ thống. Luồng toast thật với cả hai giá trị của công tắc Margin vẫn chờ Ken thử build.
- Log bỏ toast chỉ có mã lý do. Open app nằm dưới nội dung, dùng nền Ink Line, bo 8 DIP, Inter 12 SemiBold, hover và focus ring Ink Red. Gallery tái tạo đủ 12 tổ hợp, gồm tám ảnh Dark/Light × Frosted/Solid × 100%/125% kiểm tra nút.
- Release build, workspace tests và Clippy `-D warnings` đều đạt. Workspace có 422 bài core và 7 guard đạt, với sáu bài opt-in bỏ qua ở lượt chạy mặc định. Lượt riêng cho fixture Win32 qua trên hai màn hình đang gắn: mô phỏng che lần lượt từng màn, xác nhận cửa sổ toast chỉ hiện ở màn chính, trả về quyết định cũ sau khi nhả giữ, giữ focus của app hiện tại và bị chặn khi fullscreen. Fixture dùng dữ liệu giả. Phiên Margin đang chạy được giữ nguyên để Ken thử binary phần A riêng trong `target/a-release/release/`.
- Dừng trước NS4 để Ken thử bản sửa. Quyền `Unspecified`, thu hồi quyền thật, Liquid trên desktop và ngân sách RAM vẫn thuộc kiểm thử trực tiếp.

## Desktop mode S8 legacy cleanup

- **Removed legacy paths.** Deleted `desktop_themes.rs`, the Settings `Themes` page and `Gallery Local` preset UI/save/apply flow, `ThemeRollback` and its 4 `wallpaper.rs` rollback call sites, the `Pure` toggle, the legacy single-card Zen Rail popup (`rail.rs`), and the standalone loose-widget runtime (`NATIVE_WIDGETS` in `ui/widgets.rs`, `margin-widgets` worker thread and per-card placement/drag/resize in `widgets.rs`, `patch_widget_position_toml`/`save_widget_layout` in `config.rs`, and raw desktop-mouse proximity polling in `app.rs`).
- **Preserved behavior.** Kept unified `Dashboard / Zen Rail / Off` desktop modes, `Edit Dashboard`, shared painters and providers, native Win32 Notes `EDIT` popups, `Settings -> Desktop`, and the entire independent `Settings -> Wallpaper` stack (`Static`, online feeds, `Ink Shader` presets including `Topographic`, `Local Video`, per-display assignment, renderer and lifecycle). Kept in-memory legacy config migration (`layout_mode`, `widgets.enabled`, `dashboard.enabled`, `rail.clock`, per-widget layout keys) with `"Ignoring removed config keys"` logging, and never deletes a user's `desktop-themes.json` from disk.
- **Gallery fix & verification.** Increased the `ui-gallery` Dashboard sheet row height from `720` to `904` DIP so `"Zen Rail / Expanded"` renders unclipped at 100% and 125% DPI. Release Clippy (`--all-targets -- -D warnings`), 366 core + 7 guard tests, and release build in `D:\Margin\target-desktop-verify` all passed. Live checks remain for Settings page navigation, Wallpaper apply, Off/Dashboard/Zen Rail switching, and legacy config upgrade.

## N12 Island Panel and unified summon

- **Island Panel.** Music uses the existing playback controls below a 28px tab strip. A tab press keeps the panel open through pointer exit. Esc or an outside click closes it. Disabling Music in Settings closes an open tab. The shared panel lifecycle and hit regions give later tabs the same interaction path. Island geometry uses a 320ms critically damped spring that stops at its target. Windows reduced motion snaps directly to the target.
- **Show Dock & Topbar.** The default Alt+B raises the Dock, Topbar, and Island on the foreground app's monitor, with cursor and primary fallbacks. An unconfigured monitor receives a temporary Topbar without a work-area reservation. The existing monitor coverage tracker continues running throughout the hold. Alt+B again, Esc, an app launch or switch, or pointer entry followed by exit without active popover or input ends the hold. `[overlay] summon_hotkey` takes precedence over `[dock] hotkey`. Recording writes the overlay key and synchronizes the legacy key when present. The Settings Search pill keeps the N9 native launcher path until N13.
- **Rendering and persistence.** Windows Transparency effects disables the lower Glass opacity. The fallback uses at least 0.92 alpha in Dark and 0.94 in Light and refreshes on Windows settings changes. The shared JSON store syncs a temporary file before replacement and quarantines corrupt data as `*.bad`, preserving earlier quarantines. Notes and launcher history share the byte writer and keep their existing file formats and recovery behavior.
- **Attribution.** PixelPerch informed the tabs, atomic store and dock feature roadmap. The Win32 and Direct2D implementation is Margin's own. The PixelPerch MIT license is in `THIRD_PARTY_NOTICES.md`.
- **Release checks.** The release build passed. The workspace suite passed 266 core and 7 guard tests. All 5 opt-in interactive native tests passed separately. Release Clippy passed with warnings denied. Regenerated the off-screen gallery and visually reviewed Island, denser Glass, Settings, Dock, and Topbar at 100% and 125% in `target/ui-gallery/`.
- **Live checks.** A temporary native Win32 fixture exercised maximized and topmost borderless windows on both displays (96 and 120 DPI). Alt+B raised all three surfaces on the target without taking foreground focus. The fixture checked Alt+B toggle, Esc and pointer enter/leave dismissal, including teardown of the temporary secondary Topbar. Windows reported no exclusive fullscreen session at the final swap. The previous build exited cleanly, the Windows taskbar returned between processes, and the release started as PID 9924 with margin-guard PID 15140. Taskbar replacement resumed.
- **Not checked live.** A real game, manual media playback through the Music panel, and changing the Windows transparency preference in Settings. Automated tests cover panel state, rendering and transparency alpha.

## December 13 Ink refresh

- **Design and governance.** .claude/DESIGN_FROZEN.md is the canonical specification, mirrored by DESIGN.md. Root AGENTS.md and CLAUDE.md require reading the full spec before UI work, using locked Ink tokens, refreshing the frozen spec in the same commit as approved changes, and keeping the native stack and Win32 EDIT popups.
- **Neutral Ink.** Dark Glass is #111114 at 84% alpha with #121215 Solid. Light Glass is #F8F8FA at 88% alpha with #FFFFFF Solid. Borders use 10% white in Dark and 8% black in Light. Crisp neutral text and zinc metadata replace the warm colors. Ink Red (#EF4444 Dark and #E11D48 Light) drives active indicators, meters, Notes checks, Edit Widgets grips, and Settings focus rings.
- **Clean Canvas defaults.** Weather and Notes stack on the left and System and Power stack on the right, 16px from the work-area edges on the 8px grid. Clock, Now Playing, and Focus Timer remain available in Settings as optional cards. Explicit visibility, saved sizes, and saved positions still take precedence.
- **Real widget data.** Weather requests Open-Meteo hourly conditions for +3h, +6h, and +9h. System plots up to 30 CPU samples on the existing sampler and combines total and available memory with the Windows Free & Zero Page List Bytes counter. Power uses the 44px charge arc and Windows-reported AC state and remaining time. Notes defaults to 280×220px, keeps wheel scrolling and the resizable viewport, and uses the existing native text field.
- **Preserved behavior.** Settings retains its four resizable pages. The Dock continues to replace the taskbar when enabled, with margin-guard crash restoration and creation-order grouping. The Launcher retains 92%/94% Glass backing. Now Playing retains its friendly application-name fallback.
- **Validation.** Release build, 226 core and 7 guard tests, and release Clippy with warnings treated as errors passed. Regenerated and visually reviewed the Widgets, Settings, Launcher, and Dock gallery PNGs at 100% and 125% under target/ui-gallery. The previews cover multiple modes and data fixtures.
- **Live swap.** Windows reported no exclusive fullscreen session. The prior process exited through its main message loop, and the Windows taskbar was visible between processes. The new release registered the bar, restored Dock replacement, and ran with margin-guard. Weather reported a successful fetch. This smoke test kept the current config, including its disabled Notes card and saved widget preferences; the previews and tests cover the clean defaults.

## Dock shortcut

- [dock] hotkey defaults to Alt+B. The Dock field on Shortcuts & Location uses the same native edit and save behavior as App launcher and Edit widgets. The shared parser accepts the backtick character, Backtick, and Grave. Invalid values are reported by Settings or the config log. A registration conflict logs a warning and retains the previous working shortcut.
- Smart hide and Auto hide support a manual hold. The shortcut summons the Dock over covering windows. A second press, an app launch or switch, leaving the pill after entering it, or Esc dismisses the hold. A fresh edge approach can resume the automatic reveal. D3D exclusive fullscreen blocks the shortcut, and fullscreen on the Dock monitor clears the hold.
- Always show uses a 120ms Ink Red indicator pulse. Reduced-motion mode uses a static flash, and when no app is active the outline gives the feedback. Reveals and dismissals use the existing 160ms slide or snap when animations are off.
- Validation passed in the release build with 230 core tests, 7 guard tests, and warning-free Clippy. Inspected the focused Dock shortcut field in the regenerated 100% and 125% Settings previews. Windows reported no exclusive fullscreen session, the prior process exited gracefully, the taskbar returned during the swap, and the new process registered Alt+B. Toggle and fullscreen scenarios were exercised by unit tests.

## Topbar tray and Quick Settings

- The 24px chevron before the clock opens the native Ink tray drawer. The 240px drawer keeps background icons in four columns, wraps the hovered item's Windows tooltip in the footer, and scrolls when more rows are available. Esc, an outside press, and the chevron dismiss it.
- The tray worker queries Explorer's XAML notification area and overflow while the taskbar is hidden, with a legacy toolbar fallback. It keeps the automation targets on the worker thread and forwards activation or context actions to the selected item. The drawer uses the notification bitmap when a match is available and a neutral initial otherwise.
- The clock sends Win+A for Windows Quick Settings. The bar previews include the drawer at 100% and 125% DPI.
- **Preload (2026-12-20).** One `margin-tray-bridge` thread starts with the app, keeps COM and UI Automation, and publishes the icon list with decoded bitmaps to a main-thread cache. It scans at startup, on each drawer open and 2 s after `TaskbarCreated`; an empty scan is retried after 1, 2, 4, 8, 16 and 32 s. It blocks while idle. Hovering an icon re-reads that one element's tooltip; there is no UI Automation event subscription. A click carries the list it was made on, so a refresh that reorders icons does not redirect it. A measured scan took 65 to 94 ms for 19 icons.
- **Memory (2026-12-21).** Cached artwork is averaged down to at most 40 px (20 DIP at 200%). In a test process the whole tray path held about 1.7 MB of private commit; dropping the UI Automation targets, the client and the COM apartment returned nothing, so they are kept.
- **Known limit.** Artwork is the registry `IconSnapshot`, which does not change when Cloudflare WARP switches state, so WARP keeps its old icon. Only its tooltip (`Connected`/`Disconnected`) changes. A `Shell_TrayWnd` proxy, DLL injection and PrintWindow/WGC capture were ruled out.
- **Not checked live.** The preload build has not been run on the two displays at 100% and 125%: another Margin build was running.

## Edit over fullscreen, tray chevron, launcher raise, recorded shortcuts, Auto location (not checked live)

None of this has been run on screen yet: Margin was running under a fullscreen game, so only unit tests, Clippy and gallery PNGs were used. The live checks are item 19 in Part 7.

- **Edit Widgets over fullscreen.** Alt+E is never suppressed by fullscreen detection. The target is the foreground window's monitor, else the cursor's, else the primary. Cards on other monitors move there keeping their offset, snapped to the 8px grid with the 12px margin, clear of the Dock and of each other, and the positions are saved. While editing, cards and Done are HWND_TOPMOST (through the WM_WINDOWPOSCHANGING clamp, so every existing HWND_BOTTOM call follows) and fullscreen pausing of cards is off. Hotkey, Esc, Done, Zen Rail and quit all put the cards back at HWND_BOTTOM.
- **Tray chevron.** Closed it points away from the bar (Top down, Bottom up, Left right, Right left); open it turns back toward the bar with a 12% Ink Red tint and Ink Red border. Every close path repaints it closed. The drawer uses the launcher fill (0.92 Dark, 0.94 Light).
- **Launcher raises running apps.** Choosing an app that runs closes the panel and focuses its most recent window, matched with the Dock's identity rules on the launch worker thread (also with the Dock off), and records launch history. Dock New window and middle-click still start a new instance.
- **Settings.** The three shortcut fields are click-to-record pills. Recording releases Margin's three hotkeys and uses a low-level keyboard hook only while recording; the result is saved at once, a combination owned by another app (test registration) or another Margin shortcut keeps the old one with a status message. Weather city keeps its native EDIT with a six-row searchable dropdown; choosing or typing a city turns Auto off. The new Auto switch (`[weather] auto_location`, default false) lets Windows location drive the card without touching `[widgets.weather] city`; without a fix it uses the Windows region's main city from a built-in list and says so on the status line.

## December 13 audio, Dock targeting, motion, and N11 wallpaper

- **Phase 1, Core Audio.** The Topbar audio pill exposes output volume, wheel steps of 2%, and middle-click mute. The expanded Media Island shares the same popover and holds its expanded state while the popover is open. The popover lists active playback and recording endpoints, marks the console defaults, and sets console and communications together. Core Audio device and volume callbacks update the controls after external changes. The audio popover, tray and Zen Rail card share exclusive dismissal hooks.
- **Phase 2, Active Dock.** Appearance offers Active alongside Primary and Bottom-most. Always show tracks the foreground app and retains the last target through desktop or shell focus. With Smart hide and Auto hide, Alt+B uses the foreground app or pointer fallback. Bottom-edge triggers can target another display with the existing shared-edge dwell and fullscreen rules. Smart and Auto hide reuse the Dock's cursor timer to detect approaches on other displays.
- **Phase 3, motion and visualizer.** System graphs and Power arcs ease for 180ms with Windows animations enabled, including in Zen Rail popovers. Card and Dock border highlights follow mouse movement. The Canvas uses raw mouse input to preserve click-through on locked cards. The Audio visualizer switch is off by default and inherits the desktop widgets master switch. It draws 20 bands from event-driven WASAPI loopback, hides at silence, and stops capture while the Dock display is fullscreen. A silent stream that continues delivering packets still requires loopback callbacks.
- **Phase 4, N11.** Appearance offers Static, Ink Shader and Video Loop. The three HLSL presets are Topographic, Ink Embers and Audio Waves. Video uses a native MP4/WebM picker and Media Foundation decoding into D3D11 textures. The renderer presents through a DirectComposition swap chain on the Explorer wallpaper layer, with the raised desktop using a Progman child below the icon view and the classic layout using its background WorkerW. A fullscreen monitor or a locked session pauses the shared virtual-desktop renderer. Static starts no renderer and the executable delay-loads the D3D11, DirectComposition and Media Foundation entry points.
- **Verification.** Release build and Clippy with warnings denied passed. The workspace suite passed 251 core tests and 7 guard tests. The hardware smoke test ran separately and passed for H.264 MP4 and VP9 WebM hardware textures. All shader entry points compiled, and the shader smoke test rendered to a hidden Progman child. The 100% and 125% Bar, Island, Dock and Settings PNGs in `target/ui-gallery` were regenerated and inspected. Fullscreen handoff, session locking and working-set budgets remain live measurements.
- **Live restart.** Windows reported `QUNS_ACCEPTS_NOTIFICATIONS` at the swap. Margin exited through its standard cleanup, the taskbar came back, and release PID 12516 started with margin-guard PID 9068. The log shows Alt+E, Alt+Space and Alt+B registered and the Dock enabled. The hardware smoke tests used generated fixtures and did not change the user's wallpaper or audio defaults.

## Borderless fullscreen and popover dismissal

- **Topbar fullscreen.** The live log showed a display-sized borderless game translated by the 38px Topbar reservation and rounded a pixel short. The fullscreen detector now recognizes that geometry on the affected display. Regression coverage also checks the normal maximized and work-area-only cases.
- **Popover controls.** The System Tray drawer, Audio popover and Zen Rail cards share their outside-press and Escape hooks. Opening another popover counts as an outside action. Internal actions keep the drawer and its active chevron visible. The Audio slider captures mouse movement when a drag extends past the panel, and endpoint selection keeps the same panel open.
- **Tray forwarding.** The Explorer worker stays alive for the life of the app. It waits up to the Windows double-click interval to distinguish a single click from two clicks on the same item, then forwards the native message sequence or falls back to UI Automation Invoke if native delivery cannot be posted. A single click may therefore take up to that interval to dispatch.
- **Verification.** The release build passed, 255 core and 7 guard tests passed, and release Clippy passed with warnings denied. The tray tests exercise the native window click path and worker dispatch. The Audio test exercises both endpoint rows in the same window.
- **Live restart.** Windows reported `QUNS_ACCEPTS_NOTIFICATIONS` before the graceful swap. The taskbar returned between processes. Margin PID 23168 and guard PID 21512 started. The runtime log shows fullscreen hiding on the primary display while the borderless game was up and the Topbar repositioning when the game exited.
- **Remaining live checks.** In the tray drawer, try a single click, a double-click on UniKey, and a context menu while checking that the chevron stays active. Check the three dismissals on each popover. Switch both audio defaults and drag across the panel edge in one session.

### Explorer forwarding follow-up

- A registered smoke-test icon showed that the Windows 11 XAML bridge accepted posted mouse messages without delivering an icon callback. The worker now sends the four-message sequence to legacy toolbars or an icon's native HWND and uses UI Automation Invoke for icons exposed only through XAML. The live Explorer fixture received the fallback activation as a single down/up pair. The native queue test verifies the exact double-click sequence independently.
- The System Tray drawer remains open throughout the action. UniKey-specific behavior remains a live check because the fixture receives notification callbacks without changing the user's input language.
- The release build, 256 core tests, 7 guard tests and Clippy with warnings denied passed. The live tray fixture passed separately. After the fullscreen check, Margin restarted gracefully as PID 22660 with margin-guard PID 1948.

## Launcher game and desktop discovery

- **Indexing.** The launcher scans the full user and common Start Menus and the user and public Desktops using Windows Known Folders. It watches all four trees with the existing 1.5-second debounce. Deduplication uses the clean name and prefers Start Menu .lnk, Start Menu .url, Desktop .lnk, Desktop .url, then AppsFolder. The existing help, documentation and uninstaller filter still runs.
- **Game shortcuts.** Internet Shortcuts accept UTF-8, UTF-16LE with BOM, and Windows-1252. URLs must use the fixed game and app protocol allowlist, which excludes web bookmarks. Margin opens the validated URI through ShellExecuteW, checks for shortcut changes before launching, and records successful launches in the existing history. It reads local icon resources at the shortcut's signed icon index and falls back to the protocol's DefaultIcon registration.
- **AppsFolder.** The index accepts packaged entries, registered desktop apps, and allowlisted game URIs. Desktop app IDs are opened as Windows Shell items to preserve their registered launch information. Desktop entries use the existing App tag.
- **Live discovery probe.** The new index found exactly one Assassin's Creed Valhalla entry from an Internet Shortcut and extracted its icon. All four AppsFolder desktop entries that remained after deduplication resolved through the Windows Shell. The probe did not start any game.
- **Release checks.** The build passed, along with 260 core tests, 7 guard tests, and Clippy with warnings denied. The live discovery probe passed separately. After the exclusive-fullscreen check, Margin restarted as PID 30764 and indexed 183 apps. margin-guard is running as PID 14644.

## Alt+B over borderless fullscreen

- Alt+B raises the Dock and an existing Topbar on the foreground borderless fullscreen display without activating either window. The Dock follows its monitor setting. Both surfaces still hide automatically during fullscreen until invoked. Esc, a second Alt+B, a Dock app selection, or a change of fullscreen window ends the reveal.
- Margin keeps the AppBar reservation and fullscreen coverage state while the surfaces are raised. Direct3D exclusive fullscreen still blocks the shortcut. The Media Island and other fullscreen-aware surfaces continue to use the original coverage state.
- The release tests cover the hold in all Dock modes, focus and coverage changes, and the native Z-order of a raised nonactivating window over another topmost window. In a live game, verify the reveal, dismiss it with Alt+B and Esc, and check that switching back from a windowed application starts with both surfaces hidden.

## December 14 Dock pins and adaptive fit

- [dock] pinned accepts up to 32 Launcher names, executable paths or filenames, and Windows AppUserModelIDs. The Dock uses indexed shortcut metadata first, then falls back to a local executable or an AppsFolder shell item for launch and artwork. Filename lookup uses Windows App Paths, Windows directories and PATH. Unpin removes the configured spelling and any aliases that resolved to the same entry. An unresolved entry logs one warning while it remains unresolved.
- The Dock measures buttons, app slots, dividers and side margins. It tries 6px, 4px and 2px gaps at 32px, then 28px icons at 2px. If that still does not fit, it omits running apps before pins and restores omitted slots as soon as more width is available.
- The release build, 265 core tests, 7 guard tests and Clippy with warnings denied passed. A separate live Windows Shell test resolved Explorer and Calculator and loaded both icons without the Launcher index. Margin restarted after the exclusive-fullscreen check, with PID 16544 and guard PID 23048. The taskbar returned during the swap and hid again after startup.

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
| N9 | App Launcher (Alt+Space) | done |
| N10 | Floating App Dock and active-display targeting | done |
| N11 | Opt-in D3D11 shader and video wallpaper | implemented, see live checks |
| N12 | Island Panel, spring motion, shared summon, transparency fallback | done |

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

### N9 App Launcher
- `src-tauri/src/launcher.rs` (index, fuzzy search, history, launching, hotkey) and `src-tauri/src/ui/launcher_panel.rs` (panel, search field, keys).
- **Opening:** the global hotkey from `[launcher] hotkey` (default Alt+Space), the bar's search button, or the tray's new "App launcher" item. Pressing the hotkey again closes it. The hotkey does nothing while a Direct3D exclusive-fullscreen game runs (`SHQueryUserNotificationState`). A new key typed in Settings (or in config.toml) is registered at once. A bad or taken key logs a warning; the bar button and tray still work.
- **Panel:** 540px, centred on the monitor of the active window, top at 22% of its height, radius 14, 1px line border, fill by Material and Mode. Search band 48px with the search icon and a 1px separator; rows 40px, up to 8 visible then scroll (wheel or keys); 24px icon, name 13px/600 with ellipsis, "App" / "Store" tag 11px muted; selected row has the line-colour fill (radius 8) and a 3px accent bar. "Indexing apps…" before the first index, "No apps match", and "Could not open <name>" after a failed launch (the panel stays open). No motion. Created on first open, then hidden and reused.
- **Search field:** a real `EDIT` in a small borderless topmost popup owned by the panel (the Notes pattern), so UniKey, the Windows IME, selection and clipboard are native. Unlike widgets it takes foreground focus as soon as the panel opens; the panel itself never activates, so clicking a row keeps focus in the field.
- **Keys:** typing filters at once. Up/Down, Ctrl+J/Ctrl+K, Ctrl+N/Ctrl+P move (PageUp/PageDown move 8); Enter launches the selected row; Esc closes and gives focus back to the window that had it. While an IME composes, Enter, Esc and the arrows go to the IME, so a half-composed query never launches. Pointer hover selects a row, a click launches it.
- **Closing:** Esc, focus loss (click elsewhere, Alt+Tab), a successful launch, or the hotkey again.
- **Index:** The user and common Start Menus, the user and public Desktops, and AppsFolder. Start Menu shortcuts take priority over Desktop shortcuts, then AppsFolder, with .lnk before .url in each shortcut group. The worker refreshes the index after 1.5 seconds of quiet following shortcut-folder changes or when the launcher opens an index older than 10 minutes. Names are sanitised. Icons follow in a second pass and are cached for indexed targets.
- **Search:** subsequence fuzzy match with bonuses for the name start, word starts (also camelCase) and consecutive letters; accents are folded on both sides (Vietnamese, Latin-1, Latin Extended-A, NFD input), so "tieng viet" finds "Tiếng Việt".
- **Frequency:** `%USERPROFILE%\.margin\launcher.json` counts launches (atomic writes, at most 300 apps, never logged). Empty query: most launched, then most recent, then name. With a query: a bounded boost of up to 10 points (less than a word-start bonus), then recency, then the shorter name. A corrupt or unknown file is kept untouched and history only lives in memory for that session.
- **Launching:** The worker opens indexed Shell Links, validated app protocol URLs, and AppsFolder items after allowing foreground activation. A removed or changed Internet Shortcut fails cleanly and schedules a rebuild. Successful launches and raises count toward launcher history.
- **Bar button:** bar module `"launcher"`, a 28px square with the search icon. The default `modules_left` is now `["launcher", "active_window"]`. Your config.toml does not set `modules_left`, so the button appears for you without a change. A config that sets its own `modules_left` without `"launcher"` is left alone and shows no button.
- **Deviations:**
  - The search band is drawn with the opaque solid fill, also in Glass: a Win32 `EDIT` cannot be translucent, and the field must match the pixels around it. In Glass the result list below stays glass.
  - The field uses Segoe UI 15px regular (GDI cannot use the bundled Inter files, as in Notes). The "Search apps…" placeholder in the live field is the `EDIT` cue banner, drawn in Windows' own grey.
  - No `[launcher] enabled` key (only the hotkey was asked for): remove the hotkey's effect by setting a key you never press, and drop `"launcher"` from `modules_left` to hide the button.
  - If Windows refuses keyboard focus for the field, the panel closes again (logged) instead of staying open without keys.
  - Clicking the bar button while the panel is open does nothing (the hotkey toggles).
- **Memory:** no panel window or surface exists until the first open; afterwards it is hidden and reused. Expected cost: index and icons about 1-2 MB for 300 apps (4 KB per icon), panel surface about 1.5 MB at 125% (540x413 DIP, 32-bit). Measure in your `test`: in Task Manager, Details tab, add the "Memory (private working set)" column; note `margin-core.exe` 30 seconds after start, open and close the launcher, wait a few seconds and note it again. The difference is the launcher's hidden cost (budget 40 MB). `Get-Process margin-core | Select PrivateMemorySize64` gives private bytes the same way.
- Checked: `cargo build --release`, `cargo test --release --workspace`, `cargo clippy --release --workspace --all-targets` (no warnings), off-screen renders `target/ui-gallery/launcher-100.png` and `launcher-125.png`. Tests cover accent folding, fuzzy ranking (prefix, word start, runs, accents, ties), frequency boost and its bound, history persistence across reloads, pruning, corrupt-file handling, non-app filtering, dedupe, the shortcut walk, key handling with IME composition, selection and scrolling, panel geometry and placement at 100% and 125%, keeping the selection across index rebuilds, and the bar button layout and hit area. Tests never read or write the real `%USERPROFILE%\.margin`.
- Not checked live: everything in checklist item 14. The new exe has not been started.

### N10 Floating App Dock
- `src-tauri/src/dock.rs` (pure placement, hide logic and drawing, a worker thread for apps and icons, the window controller), the `[dock]` config section, two rows in Settings.
- **Look:** the frozen design: a pill 52px tall, radius 14, 1px line border, Material and Mode fill, 8px above the bottom of the work area (so above the Windows taskbar), centred. Pinned apps, a 1px divider, then running apps that are not pinned; 32px icons 6px apart; a 4px accent dot under the active app; hover raises the icon 2px and shows the app name in the bar's tooltip. At most 24 icons (fewer on a narrow screen). Slides 160ms (instant when Windows animations are off).
- **Click (taskbar parity, after the first live run):** a pinned app that is not running starts through the launcher's safe launch; a running app in the background or minimised comes to the front with its most recent window (restored if minimised); the app already in front minimises when it has one window and cycles to its next window when it has more (`dock::click_action`, tested). Activation from the never-activating dock restores a minimised window, attaches to the foreground thread's input for the call (always detached again; hung windows are skipped), then `BringWindowToTop` and `SetForegroundWindow`.
- **Indicators:** 4px dots 4px under the icon: none when not running, one muted dot per window (up to three, 2px apart) when running, accent dots plus the bar pill's icon-tinted glow behind the icon for the active app.
- **Right-click** opens a small owner-drawn menu (Inter 12.5px on the solid fill, 28px rows, line-colour hover): the app's open window titles (click focuses that one), New window (Open when not running), Pin to Dock / Unpin from Dock (writes `[dock] pinned`), Close window (the app's active window, else its most recent; `WM_CLOSE`), Close all windows with 2 or more. Esc or an outside click closes it; arrows and Enter work. The dock stays shown and keeps its active dot while it is open; the menu acts on the app by its identity, so a refresh while it is open cannot retarget it. Focus goes back to the previous app after Esc, Pin/Unpin or Close. New window on a single-instance app (most Store apps, Spotify, Teams, Settings) only brings its window up.
- **Pinned apps (my choice, the source was not specified):** `[dock] pinned = ["Firefox", ...]`, launcher app names, matched without case or accents. With no list, the 6 most-launched apps from the launcher history (`launcher.json`) are shown; with no history, only running apps. The first right-click writes the full list into config.toml.
- **Running apps:** top-level taskbar windows (visible, not owned or owned-and-app-window, not tool windows, not cloaked), grouped like the taskbar: the window's own AppUserModelID, else the package's, else the exe path (the bar's pill uses the same key). Pinned shortcuts are matched by the AppUserModelID stored in the `.lnk` when it has one, else its target exe, so browser web apps (shortcut to `chrome_proxy.exe --app-id=…`) and Store apps (including minimised ones whose frame has no app window) group with their pin, and a plain browser pin does not take web app windows. Running apps keep their slots; new ones join on the right.
- **Visibility (`[dock] visibility`, the addendum's `dock_visibility`):** `always_show` stays up even over maximised windows; `smart_hide` (default) slides away while the active window overlaps the dock and returns when it is uncovered or the pointer touches the bottom edge under it; `auto_hide` only appears from that edge and leaves when the pointer leaves the dock. Every mode hides while a fullscreen app is on the dock's monitor (the bar's per-monitor fullscreen check). Once shown by the edge, the dock stays while the pointer is over it.
- **Stacked monitors:** when another monitor touches the dock monitor's bottom edge, the trigger strip is 8px tall inside the bottom of the dock monitor and the pointer must rest there for 150ms; crossing to the lower monitor never opens it. A free bottom edge uses a 2px strip with no wait.
- **Monitor (`[dock] monitor`, the addendum's `dock_monitor`):** `primary` (default) or `bottom_most` (the monitor reaching lowest; ties go to the primary, then the leftmost). It follows display and DPI changes.
- **Settings:** a "Dock" section with Visibility (Always show / Smart hide / Auto hide) and Monitor (Primary / Bottom-most). Changes apply at once, from Settings or from a hand edit.
- **Idle cost:** no polling while the dock is simply shown or the desktop is idle. Reactions come from the bar's existing WinEvent hooks (foreground, move/size, minimise) and a shell hook (windows created and destroyed). A 100ms cursor check runs only while the dock is hidden and could be revealed by the edge (smart_hide covered, auto_hide) or while it was revealed; 50ms only during the 150ms dwell. A low-level mouse hook was rejected: it adds input latency for every app and anti-cheat tools flag it.
- **Desktop cards:** dropped or resized cards keep 12px clear of the dock band on its monitor in Edit Widgets mode.
- **Deviations:**
  - Config keys are `[dock] visibility` and `[dock] monitor` (the section already says dock), not `dock_visibility` / `dock_monitor`.
  - `[dock] enabled = true` exists in config only. The design has no on/off option in Settings, so there is no switch there; when it is `false` the Dock rows in Settings are greyed.
  - No work-area padding toggle for always_show: windows are not pushed up, the dock floats over the bottom of maximised windows.
  - The 12px card clearance is a full-width band on the dock's monitor, not just the pill.
  - An app whose windows set an AppUserModelID that its Start Menu shortcut does not carry shows a pinned icon and a separate running icon, as on the Windows taskbar.
  - The right-click menu is a Windows popup menu: Windows draws its frame, rounded corners and shadow, and it always uses the solid fill (a popup menu cannot be translucent).
- **Click reliability (investigated after the first live run):** no hit-test fault was found. The dock never has `WS_EX_TRANSPARENT` (a test asserts it); `WM_NCHITTEST` answers `HTCLIENT` inside the painted pill and slots and `HTTRANSPARENT` only outside them; the pill fill is at least 72% opaque, so the layered window's per-pixel hit test keeps it; the tooltip has no hit area and is on the same thread; after the 160ms slide the timer tick retires the transition and repaints at once with the hit areas back, and item and placement changes repaint synchronously. Real faults fixed: right-click acted on the hovered slot, and every worker refresh (any window created or destroyed anywhere) cleared that, so a right-click without moving the mouse afterwards did nothing (now resolved from the click point, `dock::slot_at`, tested); clicking the app already in front only re-focused it, which looks like a dead click (now minimise or cycle); `SetForegroundWindow` from Margin without attaching to the foreground input can be refused by Windows' foreground lock (attach added, see Click); clicks were addressed by slot index across a posted call (now by app identity).
- After the first live run: `cargo build --release`, `cargo test --release --workspace` (218 core and 6 guard tests), `cargo clippy --release --workspace --all-targets` with no warnings. New tests: stable order, click decision, menu rows, indicator dots, slot lookup, web app and Store app grouping, shortcut identity. The off-screen dock sheets were not regenerated.
- Checked at N10: `cargo build --release`, `cargo test --release --workspace` (211 core and 6 guard tests pass), `cargo clippy --release --workspace --all-targets` with no warnings, off-screen renders `target/ui-gallery/dock-100.png` and `dock-125.png` and the Settings sheets with the new rows. Unit tests cover monitor selection (primary, bottom-most, ties), placement at 100% and 125%, the three modes with overlap and fullscreen on this or another monitor, the instant free-edge reveal, the 150ms dwell on a shared edge, staying open while hovered, layout metrics and fit, pinned source and fallback, merge order and active dot, pin edits and the taskbar-window rule.
- Not checked live: everything in checklist item 15. The new exe has not been started.
- **13 Dec, dock follow-ups (not yet checked live; only `cargo test --workspace` and `cargo clippy --workspace --all-targets` run, debug):**
  - Auto-hide taskbar: when the taskbar on the dock's monitor pops up, the dock moves so its bottom is 8px above the taskbar's top, in every mode; when it slides away the dock returns to 8px above the bottom. Detected by a WinEvent `EVENT_OBJECT_LOCATIONCHANGE` hook on Explorer's process, filtered to `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`, coalesced into the normal re-place; re-hooked when Explorer restarts. No polling. A normal taskbar is outside the work area already, so nothing changes there (`dock::taskbar_lift`, tested). The window still ends above the taskbar, so a slide-out never shows below; the hot area runs from the dock down to the screen edge.
  - Starter pins: with no `[dock] pinned` and fewer than 4 launched apps, the history apps come first, then one each of File Explorer, the default browser (else Chrome, Edge, Brave, Firefox...), a terminal (Terminal, PowerShell, Command Prompt) and an editor (VS Code, Cursor, Notepad++, Notepad) from the launcher index, at most 6, no duplicates. An explicit list (even empty) is used as is.
  - Reveal strip and hot area are at least 480px (DIP) wide, centred on the dock, clamped to the monitor; strip heights and the 150ms shared-edge dwell are unchanged.
- **13 Dec, the Dock replaces the Windows taskbar (not yet checked live; `cargo test --release --workspace` 223 core + 7 guard tests, `cargo clippy --workspace --all-targets` clean):**
  - `[dock] hide_windows_taskbar = true` (default; only while the dock is enabled) and a Settings Dock toggle "Hide Windows Taskbar while Margin runs". It hides `Shell_TrayWnd` and every `Shell_SecondaryTrayWnd` (`ShowWindowAsync(SW_HIDE)`, async so a hung Explorer cannot block Margin), re-hides at once on `EVENT_OBJECT_SHOW` (WinEvent hook on Explorer's process) and after Explorer restarts (TaskbarCreated -> re-place -> re-hook and re-hide). Turning the option or the dock off shows them again, live. While hidden, the auto-hide avoidance above is off and the dock sits 8px above the work-area bottom.
  - Restore: margin-core writes `taskbar=hidden` into margin-guard's state file BEFORE hiding (`guard::set_taskbar_hidden`; older guards skip the line, older files without it still parse; round trip tested on both sides). Quit (tray and bar menu), `WM_ENDSESSION` and normal exit (`on_exit`), the panic hook (first statement) and the Ctrl+C handler call `dock::restore_windows_taskbar()`: it clears the suppressed flag first (so the re-hide hook stops), then `ShowWindowAsync(SW_SHOW)` on every taskbar. Atomics, `FindWindow` and async calls only: no lock, no main thread. margin-guard shows every taskbar when the core exits with the marker in its file.
  - Recovery if both margin-core and margin-guard are killed: restart Explorer (Ctrl+Shift+Esc, Processes, Windows Explorer, Restart; Explorer re-creates a visible taskbar), or start Margin and quit it from the bar's right-click menu, or sign out and in. To turn it off for good: `hide_windows_taskbar = false` under `[dock]` in config.toml, or the Settings toggle.
  - Limitations: while hidden, the notification area (tray icons, including Margin's own), the clock, and the taskbar's Wi-Fi, volume and battery buttons can't be clicked. The Win key, Win+A, Win+N and Alt+Tab probably still work, but that isn't checked. A non-auto-hide taskbar keeps its reserved work area when hidden (Windows does not release it): maximised windows still stop above an empty band, and the dock sits 8px above that band, not the monitor edge. The Settings window grew to 810 DIP; on 1080p at 125% with a top bar or a visible taskbar its last row can be cut off.
  - Quit stays reachable: "Quit Margin" (after a separator) in the bar's right-click menu, and the same menu on right-click of the dock's launcher button; both use the tray's quit path (`tray::quit`).
  - `[dock] show_launcher_button = true` (default): a leading launcher button (the bar's 16px search icon in ink, centred in a 32px slot), then the same 1px divider; it counts in width, fit, hit testing and the reveal maths; click opens the App Launcher. No hover rise or tooltip on it (not specified in the frozen design).
  - Middle click on a dock app launches a new instance/window (the menu's New window path). New `WM_MBUTTONUP` handling in `ui/window.rs` (`on_middle_click`, hit-tested on release, no capture); the left-button capture code is unchanged.
  - Verified against the code, not rewritten: left click (`click_action`), right-click menu (window titles, New window, Pin/Unpin, Close window via `WM_CLOSE`, Close all), indicator dots, stable order and grouping.

## Part 6: resource benchmarks

| Build | Private memory | Processes |
|---|---|---|
| WebView2 before browser flags | 200 MB | 15 |
| WebView2 after browser flags (on `main`) | 153 MB | 11 |
| Direct2D prototype (clock card and Island only) | 12 MB | 1 |
| Native Margin (N10, live on 12 Dec, idle, dock shown) | 23 MB (25 MB after opening the launcher and Edit Widgets) | 2 (core and guard) |

Private working set of `margin-core`, the same counter as the WebView2 rows (`margin-guard` adds about 1 MB). Private bytes: 65 to 71 MB. Idle CPU over 60 s: 0.13% of one core.

### First live run, 12 Dec
Seen working: startup with no errors, bar, Island, the enabled cards, dock over the desktop, Alt+E edit mode on and off, Alt+Space launcher on the active monitor, UniKey input with accent-free matching, Esc.

Found, now fixed in code (not yet checked live):
- Dock: unpinned running apps changed order when focus changed (they followed Windows z-order). Fixed: running apps keep their slots, new apps are added on the right, the row only closes up when an app quits; each app's windows stay in first-seen order (`dock::stable_running`, tested).
- Launcher: the glass result list has no blur, so text behind it showed through. Fixed: in Glass the launcher panel alone fills at 0.92 alpha (dark) / 0.94 (light) instead of 0.72 / 0.78 (`launcher_panel::launcher_fill`); other surfaces keep the token. No DWM backdrop (the layered window cannot use one).
- Now Playing showed the raw app id as the artist (Riot Client). Fixed in the shared media payload, so the Island and the card both get it: a title or artist that is a package, AUMID or process id (starts with `com.`, contains `!`, an exe or path, or equals the session's source id or process name) is dropped; the app name falls back to a readable name derived from the id, never the id itself; the "artist · app" line leaves out a part that repeats the title or the other part (`media::is_raw_app_id`, `media::friendly_app_name`, `island::format_media_subtitle`, tested).
- Left click did nothing on any native window: `WM_LBUTTONUP` released the mouse capture before handling the release, and the `WM_CAPTURECHANGED` that sends cleared the press, so no Click. Fixed: the release is handled first, then the capture is freed outside the window-state borrow; the widget drag's own capture release also moved out of its state borrow, since the drag now commits on MouseUp (`ui::window` test `left_click_through_the_window_procedure_emits_click` drives the real window procedure).
- Launcher: Esc only worked while the search field had keyboard focus. Fixed: Esc is a global hotkey while the panel is open, unregistered on every close (`launcher::set_esc_hotkey`); if Edit Widgets mode already holds Esc it logs a warning and the field's own Esc still closes.

Everything else in Part 7 is still unchecked.

## Part 7: live test checklist

One sitting, in this order. Close games and fullscreen apps first. Roughly 45 minutes.

### Swap in
1. Note the old build's numbers first (see "Measuring" below) if you want a before/after.
2. Tray icon, **Quit Margin**. Check Task Manager: no `margin-core.exe` left.
3. Copy `target/release/margin-core.exe` and `target/release/margin-guard.exe` together to where you run Margin from (or run them from `target/release`). Keep them in the same folder. Start `margin-core.exe`.
4. If autostart was on, Settings "Start with Windows" off and on again so the `Run` key points at the new path.

### Roll back
Tray **Quit Margin**, then start the previous exe (for example `target/release/margin-core.main-build.exe`, which this work never touched). `notes.json` and `launcher.json` are untouched by the old build. `config.toml` is read strictly: if the new build wrote a key the old build does not know (for example `[dock]`, `[launcher]`, `[weather]` (written when you touch the Weather Auto switch or pick a city while Auto is on) or the layout and Zen Rail settings, written when you change them or pin an app), the old build will not accept the file. Copy `config.toml` aside before the swap and put it back when rolling back.
- Taskbar hidden by the Dock and Margin gone (both margin-core and margin-guard killed): restart Windows Explorer from Task Manager, or start Margin and choose Quit Margin from the bar's right-click menu. Set `[dock] hide_windows_taskbar = false` to stop hiding it.

### Measuring
- **RAM:** Task Manager, Details tab, right-click a column header, Select columns, add "Memory (private working set)". Read `margin-core.exe` 30 seconds after start and again after each step below that opens something. Or in PowerShell: `Get-Process margin-core | Select-Object Name, Id, @{n='PrivateMB';e={[math]::Round($_.PrivateMemorySize64/1MB,1)}}, @{n='WorkingSetMB';e={[math]::Round($_.WorkingSet64/1MB,1)}}`.
- **Processes:** `Get-Process margin-core, margin-guard, msedgewebview2 -ErrorAction SilentlyContinue | Group-Object Name | Select Name, Count`. Expected: one `margin-core`, one `margin-guard`, no `msedgewebview2` started by Margin.
- **CPU:** Task Manager, Details, the CPU column for `margin-core.exe` with the desktop idle for a minute: should read 0 almost all the time. For a number: `$p=Get-Process margin-core; $a=$p.TotalProcessorTime; Start-Sleep 60; $p.Refresh(); ($p.TotalProcessorTime-$a).TotalMilliseconds/600` gives the average CPU percent of one core over that minute (expect well under 0.1). Repeat once with an app maximised and the dock hidden in smart_hide (the 100ms pointer check runs then).
- Write the figures into Part 6.

### Checks
1. **Start and resources:** one `margin-core` and one `margin-guard`, no web view processes; idle CPU about 0; note private memory (Part 6). Explorer, `margin-core.exe` Properties, Details: description "Margin", version 0.1.0, Margin icon.
2. **Single instance:** start `margin-core.exe` again: nothing new appears, `core.log` has "second instance blocked; exiting".
3. **Tray:** the icon has the Margin icon; hover shows "Margin – glass / dark". Left and right click open the menu in Windows' dark or light. Every item works and its check mark follows config: Settings, App launcher, Material, Mode, Clock digits, Desktop widgets, Widgets shown, Edit widgets, Start with Windows, Open config.toml, Open user.css, Open logs folder, Reload config. Outside click or Esc closes it.
4. **Bar:** clock (JetBrains Mono) at the end; the 28px search button then the icon pill at the start. Switch between apps, including a Store app: icon, glow, red dot and a quick crossfade follow. Hover the pill about a quarter second: "App Name · Window Title" opens below and closes when you leave. On the bare desktop the pill hides and hovering that spot does nothing.
5. **Island:** idle shows the date; play music: cover, title, four bars; pause: bars still. Hover: controls open and stay open while you click previous, play and next, also across a track change. Flick the mouse to the very top edge: it still catches. It sits at the top edge.
6. **Cards:** Clock, Weather (Ho Chi Minh City), System, Batteries, Now Playing, Focus timer against the design. Buttons on Now Playing and Focus work without the foreground app losing focus; Focus end sound. Outside edit mode a click on a card's background reaches the desktop icons behind it.
7. **Notes:**
   - "Add a task", type Vietnamese with UniKey (Telex) and the Windows Vietnamese keyboard, Enter: the task appears at the bottom, the field clears and keeps focus.
   - Esc clears and returns focus to your app; clicking another app also ends input. The card never covers app windows.
   - Select, cut, copy, paste. Over 6 tasks the list scrolls with the wheel. Checkbox and the X on a hovered row: the foreground app keeps focus.
8. **Edit Widgets mode:**
   - Alt+E on: dashed borders, corner grips, "Done" at the top centre of the main screen. Alt+E, Esc or Done off; Esc then reaches apps again. Right-click the bar clock, "Edit widgets" works too; the tray check follows.
   - Drag cards: 8px snapping, Alt for none. Drop one past a screen edge: it lands 12-16px inside, clear of the bar, the taskbar and the dock band.
   - Corner grip of Clock, Weather or Focus: 100%, 125%, 150% with sharp text. Resize Notes: the field stays at the bottom.
   - Move a card (Notes too) to the 125% monitor and back: sizes stay right, no blur, the Notes field stays over its box.
9. **Zen Rail:**
   - Settings, Zen Rail: cards go, three chips appear before the clock (weather, CPU · RAM, battery or plug). Back to Canvas: cards return where they were.
   - Click a chip: its card opens beside it. The same chip, the desktop, another app or Esc closes it (Esc does not reach the app). A second chip swaps cards. The mouse and keyboard stay smooth with a card open.
   - Right-click the clock: "Edit widgets" greyed, Alt+E does nothing.
10. **Settings window:**
    - Opens from the tray and the bar menu; again brings the same window forward. 480px wide, crisp at 100% and 125%, Ink dark or light.
    - Tab and Shift+Tab walk every control with a red ring (disabled ones skipped), Space and Enter toggle, Esc closes. Narrator reads each control with its state (for example "Dock visibility: Smart hide, selected").
    - Each change applies at once and shows in `config.toml`. Edit the file by hand while Settings is open: the window follows.
    - Edit widgets pill, click and press `Ctrl+Alt+W`: saved at once, Alt+E reaches apps again. City in Vietnamese with UniKey: the weather card follows. Type a city and click X without Enter: saved; type and Esc: not saved. (Recording and the dropdown are covered in item 19.)
11. **App Launcher:**
    - Alt+Space over an app: the panel opens centred on that app's monitor, you can type at once; sharp on the 125% monitor, field exactly over the band.
    - Start Menu and Store apps (tag "Store") with icons, no uninstallers, no duplicates. "tieng viet", "vscode", "term" find the expected app; UniKey and the Windows IME work (Enter while a word is underlined only commits it).
    - Up/Down, Ctrl+J/K, Ctrl+N/P, wheel, hover; Enter or click launches with focus. Esc, clicking elsewhere or Alt+Space again closes and returns focus.
    - Apps launched a few times rise to the top of the empty list. A new or deleted Start Menu shortcut shows up within seconds. The search button and the tray item open it. Not in Alt+Tab or the taskbar.
    - Note memory after opening and closing it once (budget 40 MB).
12. **Bar edges:** set the bar edge to left, right and bottom in Settings: the pill and chips stand upright on the sides, tooltips and chip cards open towards the screen. Back to top.
13. **Fullscreen:** fullscreen a video on each monitor: bar, Island, any open chip card and the dock (if on that monitor) hide; leave fullscreen: they return. Start a game in exclusive fullscreen and press Alt+Space: nothing opens.
14. **System events:** Win+D. Restart Explorer in Task Manager: the tray icon returns, the bar keeps its space, the dock comes back on its monitor. Change the scaling of the second monitor, unplug it and plug it back.
15. **Dock** (stacked monitors, secondary below the primary):
    - Default (smart hide, primary): the pill sits centred 8px above the taskbar on the primary monitor with pinned apps (your 6 most-launched if `[dock] pinned` is not set), a divider and running apps; a red dot under the active app. Sharp at 100% and 125%. Hover: the icon rises 2px, the name shows above it.
    - Click a running app in the background: it comes forward first time, every time (also while a game launcher or an elevated window had focus); click a minimised one: it restores. Click the active app with one window: it minimises; with two or three windows: it cycles them in the same order each time. Click a pinned app that is not running: it starts. Open and close an app: its icon appears on the right and goes within a moment; switching focus never reorders icons. (Unverified.)
    - Dots: none under a pinned app that is not running, a muted dot under a running one, two or three dots for two or three windows, red dots and a soft tinted glow under the active app. (Unverified.)
    - Pin a Chrome or Edge web app (install it, pin from the launcher name) and a Store app (Calculator, Settings): running, each shows only its pinned icon with dots, no second icon; with only the browser pinned, the web app window gets its own icon. Minimise the Store app: still one icon. (Unverified.)
    - Right-click an app, right away and again after an app opened or closed elsewhere without moving the mouse: the menu opens every time above the dock, in Ink, with the window titles, New window, Pin/Unpin, Close window, and Close all windows with two or more. Click a title: that window comes forward. Pin to Dock / Unpin: `config.toml` gets `[dock] pinned` and focus returns to your app. Close window closes the active one. Esc and an outside click close the menu; arrows and Enter work; the dock stays up while it is open, also in smart and auto hide. (Unverified.)
    - Smart hide: maximise a window on the primary: the dock slides away (160ms); restore or move the window off it: it slides back. With a maximised window, move the pointer slowly down from the primary into the secondary: the dock must not flicker. Rest the pointer at the bottom of the primary for a moment (about 150ms): it appears, stays while you are over it, and leaves when you move away.
    - Settings, Auto hide: hidden over the desktop too, appears only from the bottom edge rest. Always show: stays over maximised windows (it does not push them up), hides only in fullscreen.
    - Settings, Monitor, Bottom-most: the dock moves to the secondary. Its bottom edge is free, so touching the very bottom reveals it at once in smart and auto hide. Back to Primary.
    - Fullscreen a video on the dock's monitor: it hides in every mode; fullscreen on the other monitor: it stays.
    - Turn Windows animations off (Settings, Accessibility, Visual effects): the dock shows and hides without sliding.
    - Not in Alt+Tab or the taskbar; never takes focus from your app.
    - CPU: with an app maximised in smart hide, `margin-core` stays near 0 (see Measuring).
16. **Autostart:** Start with Windows on: the `Run` key holds the quoted exe path. Sign out and in: Margin starts once, no stale bar space.
17. **Crash restore:** End task on `margin-core.exe`: `margin-guard` gives back the bar's space within a few seconds. Start Margin again.
18. **Quit:** tray Quit Margin: bar, Island, cards, dock and tray icon go, the taskbar space returns, no process left. Take the final memory figure before this step.
19. **December 13 additions (not checked live yet):**
    - Edit over fullscreen: start a borderless fullscreen game or video on the secondary monitor, focus it, Alt+E. Cards from the primary appear on that monitor, above the game, on the grid, not stacked, clear of the Dock; Done sits at the top centre of that monitor and is sharp at its scale. Alt+E, Esc and Done each end it: cards go back behind apps (open an app over a card to check). Repeat ending by switching Settings to Zen Rail and by Quit. Restart Margin: the cards stay where they were moved. With the bare desktop focused, Alt+E uses the monitor under the pointer.
    - Tray chevron: on each bar edge the closed chevron points toward the screen centre side where the drawer opens; open it points back at the bar with a red tint and border. Internal icon actions leave it open. Close by Esc, an outside click or the chevron and verify it returns to the closed appearance.
    - Launcher: open Notepad, switch away, Alt+Space, type notepad, Enter: the existing window comes forward (also when minimised) and no second Notepad starts. Repeat with the Dock disabled, and with a Store app. A Chrome web app and the browser itself stay separate. Dock middle-click and New window still open another instance.
    - Shortcut pills: Tab to a pill, Space: it shows "Press shortcut…" with a red border, and Alt+E, Alt+Space and Alt+B do nothing while it records. Press Ctrl+Shift+F5: saved and working at once. Record `E` alone: hint, still recording; Esc: cancelled, old shortcut works. Record Alt+Space on Edit widgets: refused as the App launcher shortcut. Record a combination another app owns (for example one registered by a running tool): refused, old one kept. Start recording, then click another window or close Settings: recording ends and all three shortcuts work. Narrator reads "Edit widgets shortcut, Alt+E".
    - City dropdown: focus the city field: six cities appear under it, above Start with Windows. Type `sao`: São Paulo; Up/Down, Enter picks; a click picks; Esc closes the list without closing Settings. Type a city not in the list and Enter: saved as typed.
    - Auto: switch it on: the card moves to the Windows-located city, `config.toml` gets `[weather] auto_location = true` and `[widgets.weather] city` is unchanged. Turn Windows location off for apps and switch Auto off and on: the card uses your region's main city (Hanoi for VN) and the status line says location is unavailable. Pick a city from the list: Auto turns off and the card follows the pick.
20. **Audio, Active Dock, motion and live wallpaper**
    - Audio: Use the Topbar wheel and middle button, then change volume externally in Windows. Switch render and capture defaults and verify both console and communications roles. Hot-plug USB audio or headphones with the drawer open. Check both themes, a side bar, scrolling with many devices, Ellipsis, Esc, outside click and tray mutual exclusion.
    - Island: Start playback, hover, and open Audio from the expanded controls. Move to the popover and check that the Island stays expanded. Dismiss from the Island trigger, Esc and the desktop. Repeat when fullscreen hides the Island.
    - Active Dock: With two displays at different DPI, switch focus between apps in Always show, then click bare wallpaper on the other display. Verify Alt+B and bottom-edge dwell on both displays in Smart hide and Auto hide. Cross the shared edge without stopping. Check a fullscreen app on each display and repeat with Edit Widgets enabled.
    - Motion: Observe the CPU graph and fill and the Power arc in Canvas and Zen Rail. Sweep the pointer along a card and the Dock and move off it. Confirm that clicking a locked card reaches the desktop, and that turning Windows animations off snaps telemetry.
    - Visualizer: Enable it, play audio on the default output, switch endpoints, and then pause playback. Check the strip above the Dock at 100% and 125%. Fullscreen the Dock display and verify immediate disappearance and capture suspension. Measure idle activity both with stopped playback and with a playing but silent stream.
    - Wallpaper: Try all three presets. Select a local MP4 and WebM, watch each loop, then fullscreen an app on either monitor and lock and unlock the session. Confirm the desktop icons and Win+D remain usable, move or disconnect a display, and verify Static and Quit release the wallpaper window and rendering resources. Measure memory and idle GPU use on this display arrangement.

## Part 8: N13 to N17 (Island Panel tabs, system tools, online wallpaper, Dock parity)

Current Desktop Themes work is tracked in [the Desktop Themes checklist](DESKTOP_THEME_IMPLEMENTATION_PLAN.md).

Source of truth for scope and rules: `MIGRATION_PLAN.md`. Behaviours adapted from PixelPerch
(MIT, (c) Rover1218) are written natively and carry an attribution line in their module header:
`dock_actions.rs`, `dock_preview.rs`, `dock_drop.rs`.

| Milestone | Commit | What it adds |
|---|---|---|
| N13 | `910619f` | Music, Search (with the Google fallback row), Widgets, Notes, Todo tabs |
| N14 | `6f935c5` | Calendar, Clipboard history, File Shelf |
| N15 | `e982383` | Quick Controls, OSD, Task Manager, Screen Time, Tools, Preview |
| N16 | `b2cdec4` | Online wallpaper feeds (Wallhaven, Bing Daily, Picsum), cached per monitor |
| N17 D1 | `7ca7ea0` | Window picker, End task, Power button, opt-in Alt+1..9 |
| N17 D1b-D5 | see git log | More button, flash dots, Dock menu, previews, drag and drop, taskbar pin import, speed, this-screen filter, opt-in AppBar reserve, startup self-heal, Dock Settings page |
| N17 sizing | `0804924` | Dock sizing (`height`, `icons`, `gap`, `width = fit\|full`) with full-width centring across all four edges and `monitor = "all"`, plus Settings > Dock preset controls. Adapted from PixelPerch (MIT, `src/config/mod.rs` `TaskbarCfg` and `src/taskbar/layout.rs` `stretch`): `DockWidth` in `config.rs`, `Metrics::from_config` and `stretch_layout` in `dock.rs`. |
| N17 parity | see git log | Unpinned slot retention (`KEEP_PLACE = 5s`, untimed while cloaked on another virtual desktop) adapted from PixelPerch `src/taskbar/tasks.rs` in `dock.rs` (`RunningSlots`); global cloak/uncloak virtual-desktop refresh adapted from `src/taskbar/winwatch.rs` in `appbar.rs` + `dock.rs`; `ITaskList_Deleted` exclusion adapted from `tasks.rs`/`winwatch.rs` in `dock.rs`; Squirrel `Update.exe`/`app-<ver>` matching adapted from `tasks.rs` (`same_program`) in `dock.rs` (`squirrel_root`). |
| N17 flyout | see git log | Rounded Ink Dock flyout (`dock_menu.rs`, replacing square `TrackPopupMenuEx` for Power, app right-click, window picker, More overflow and Dock menu) with in-place Power two-click confirm and 300ms reopen guard. Adapted from PixelPerch (MIT, `src/taskbar/flyout.rs`). |

### Deviations from the plan
- **Settings has a Dock page** (Dock visibility, monitor, speed, taskbar, Power, Alt+1..9, reserve,
  this screen, import pins). The Appearance page had no room left; the window is 636x640 DIP.
- **Previews:** each card has a `×` close button (middle click closes too); the leave check uses a
  bounding box over popup, Dock and gap instead of PixelPerch's triangle aim test.
- **Dock menu** has Settings, Edit widgets, Always show, Windows taskbar and Quit. No Pause or
  Restart: Margin has no restart path.
- **ABS_AUTOHIDE persistence** was not needed: Margin hides the taskbar window and never changes
  Windows' auto-hide setting. The guard already restores the hidden taskbar.
- **Taskbar pin import** pins Chromium web apps by shortcut name (when the App Launcher knows them) and skips a bare `chrome_proxy.exe`; it orders pins by shortcut name; Windows keeps the real order in a registry
  blob that is not read.
- **D4 placement implemented:** the Dock supports all four edges, one Dock per monitor with `[dock] monitor = "all"`, and smart-hide when a window is snapped against the Dock's edge and overlaps it. Live checks remain open.
- **N17 verification remains open.** The `HSHELL_GETMINRECT` minimise target was skipped and needs a separate Windows 11 investigation if revisited.

### Guards kept
- Alt+1..9 are off by default and use `RegisterHotKey` only while the Dock is on and the option is
  set; there is no keyboard hook.
- Preview popup, its thumbnails and its 120 ms timer exist only while open.
- End task asks for confirmation and re-checks process id and creation time; never ends Margin,
  Explorer or core system processes.
- `reserve_space` is off by default, only acts in always_show, and the Dock's AppBar window is
  written to margin-guard's state file before `ABM_NEW`. A new Margin also heals the state file of
  a dead run (taskbar shown, stale AppBars removed).

### Live checks not run (please do these)
1. Left-click an app with two windows to bring the most recent window forward, then click again to cycle. Ctrl+Click opens the picker. Middle-click opens a new window.
2. Right-click an app: End task asks first and ends only that app. Power button: Lock, Sleep, and
   Restart / Shut down only on the second pick (do not confirm unless you mean it).
3. Rest on a running app 0.3 s: live previews; move into them and click one; leave: closes.
4. Drag a pinned icon onto another; drop a file on an app; drop an .exe or .lnk on the pill.
5. Settings, Dock page: Import Windows taskbar pins; speed; Reserve screen space with Always show,
   then kill `margin-core.exe` in Task Manager and confirm the space and taskbar come back.
6. Crowd the Dock (many apps) for the More button; flash a window (a chat app) for accent dots.
7. Opt-in Alt+1..9 (and Alt+Shift) after turning it on in Settings, Dock.
8. New Margin icon in Explorer, tray and Alt+Tab; N16 wallpaper sources and Refresh now.

## Part 9: Music tab after PixelPerch

The Island Panel's Music tab now follows PixelPerch's layout in Ink tokens (`ui/panels/music.rs`), with the player's own volume (`app_volume.rs`), two lyric lines and an idle record with quick starts. The hover card is unchanged.

Checked: release clippy with `-D warnings`, the workspace tests, and `target/ui-gallery/music-tab-100.png` and `-125.png`. Built in `target/verify` because the running `margin-core.exe` locked `target/release`.

Not checked live: the volume bar against a real player, seek drag, the wave's frame rate and CPU cost, the output chip's popover, and the quick starts.

Known limits: quick starts show a music glyph instead of app logos; a mixer change to the player's level shows at the next track or volume event; a failed lyrics request reads as "No lyrics".

The tab strip is now an icon row with wheel switching (paging is gone). The Widgets tab (`ui/panels/tiles.rs`) has PixelPerch's three tiles; Open-Meteo is now asked for apparent temperature and five days. Checked with `target/ui-gallery/widgets-tab-100.png` and `-125.png`; the live forecast, the countdown's sound and the wheel are not checked live.

## Part 10: the other Island tabs after PixelPerch

Calendar, Notes & Todo, Clipboard, File Shelf, Quick Controls, Task Manager, Screen Time and Tools now follow PixelPerch's layouts in Ink, with new actions: remove a reminder, delete one clipboard entry, clipboard kind chips, "clear" keeps pinned entries, drag all, clear shelf, show in folder, click-to-set volume and brightness bars, output switching, CPU and memory meters and seven day bars.

Checked: clippy `-D warnings`, unit tests, release build, and the gallery sheets `calendar-tab-100.png`, `todo-tab-100.png`, `keep-tabs-100.png`, `system-tabs-100.png` (100% DPI only). Nothing here has been clicked in the running app.

Not ported, on purpose: multi-line notes (needs a new notes.json shape), clipboard image thumbnails and copied files, shelf thumbnails, GPU, disk and network meters and app icons in Task Manager, app icons in Screen Time, per-app volume in Quick Controls, PixelPerch's document converter. Search is unchanged. AI, Notifications and Wallpapers tabs are out of scope.

## Desktop Themes (2026-12-15)

- **Pure** replaces the master switch in Settings → Widgets. Pure On writes `[widgets].enabled = false`. The existing watcher controls Canvas, Zen Rail and the Audio Visualizer. Turning Pure off restores the enabled widgets through their existing layout.
- **Themes → Topographic** applies an existing Ink Shader wallpaper and a Canvas layout. The demo places a 125% Clock 8% from the left and top of the primary display's usable work area when placement resolves. **Apply all**, **Wallpaper only** and **Widget layout only** share a config transaction. It validates the requested fields, checks the scoped baseline, preserves unrelated settings and uses the existing watcher. An asynchronous startup failure can roll back only if the config file still matches the applied version.
- **Gallery Local** captures the wallpaper assignment for the selected display and saves widget visibility, layout, positions and sizes in version 1 of `%USERPROFILE%\.margin\desktop-themes.json`. Preset names use the Win32 EDIT popup. Thumbnails use the existing wallpaper preview path. Local video references stay as paths, and missing videos are reported before any config write. The store preserves unreadable files and files with an unsupported version.

| Check | Result |
|---|---|
| Release workspace build in `target/verify` | Passed |
| Release workspace tests | Margin Core 358 passed, 5 ignored. Margin Guard 7 passed. |
| Release workspace Clippy, all targets, `-D warnings` | Passed |
| Settings gallery at 100% and 125% DPI | Generated and inspected `target/ui-gallery/settings-100.png` and `settings-125.png`. |
| GDI Static, exact isolated test | Passed 1/1 in this session, including in the workspace suite. The previous baseline failure remains documented. |
| Native Settings and config watcher | An isolated profile exercised Pure, Canvas restoration, Zen Rail dismissal, Alt+E, Visualizer visibility with audio, all Apply scopes, repeated Apply, the native name popup, restart persistence and missing video. The existing user instance was relaunched after the tests. |
| Provider and display live probe | A temporary diagnostic build confirmed that Pure cleared the System, Batteries and Weather timers, released Batteries device notifications and left the Island with the paused media session. Selecting All displays wrote both display assignments and preserved Pure. The release binary was verified byte for byte after the probe. |

For a desktop acceptance pass, use a Vietnamese name typed via UniKey, a personal video wallpaper and a real media app. Exercise fullscreen transitions and display hot-plugging with the preferred layout. The automated live checks used a disposable profile and a paused media session. The asynchronous renderer failure rollback was reviewed in code, while missing asset and stale draft rejection were verified separately.

See the [Desktop Themes checklist](DESKTOP_THEME_IMPLEMENTATION_PLAN.md) for commit references and the scope of each check.

## Canvas Dashboard (2026-12-15)

Dashboard is opt-in under Settings → Widgets. It groups the enabled Weather, System, Power and Notes sections into a single pinned Canvas surface. Clock, Now Playing and Focus Timer remain separate. Zen Rail uses the same Dashboard surface. A chip chooses the compact section and Expand shows all enabled sections. Glass uses Composition with the existing fallback and Windows Transparency effects. Solid uses a LayeredWindow. Both use the native Win32 EDIT for Notes.

Edit Widgets moves and resizes Canvas Dashboard on the widget grid. Placement records the display name, work-area offset and logical size. A disconnected display temporarily falls back to the primary display and restores the saved placement on reconnection. Gallery Local version 1 presets can capture the opt-in and placement. Apply all and Widget layout only honor that field while preserving Pure. Wallpaper only and older presets keep the current Dashboard settings.

| Check | Result |
| --- | --- |
| Release workspace build with `CARGO_TARGET_DIR=D:/Margin/target-glass-verify` | Passed |
| Release workspace tests | Margin Core 377 passed, 5 ignored. Margin Guard 7 passed. |
| Release workspace Clippy, all targets, `-D warnings` | Passed |
| Dashboard offscreen gallery | Passed in the workspace and in isolation. Reviewed [100% DPI](target/ui-gallery/dashboard-100.png) and [125% DPI](target/ui-gallery/dashboard-125.png) in Dark and Light, Glass and Solid. Both sheets show the pinned, expanded and three compact states. |
| GDI Static | Passed in the workspace and 1/1 in isolation. |

The existing live instance stayed running for all checks. Use one Margin instance for desktop acceptance with the Dashboard build.

1. Turn Pure on with Canvas Dashboard visible and again with a Rail popup open. Confirm the Dashboard hides or closes with the Notes input. Turn Pure off and check the saved Canvas placement.
2. In Zen Rail, try each chip, switch between chips, expand and collapse, then dismiss with the same chip, Escape and a click outside.
3. Type Vietnamese with UniKey in pinned and expanded Notes. Check input alignment while moving or resizing the Dashboard and after a DPI change. Confirm entering Edit Widgets closes the editor.
4. Try the Topbar on all four edges. Move the Dashboard between two monitors, disconnect its saved monitor and reconnect it. Check fullscreen on each monitor separately.
5. Restart Margin, then apply an older preset and a new Dashboard preset with each of the three Apply scopes.

See the [Canvas Dashboard checklist](DASHBOARD_IMPLEMENTATION_PLAN.md) for implementation commits and verification.

## Settings motion M0 — mixed-DPI Island and fullscreen detection (`e600a05`)

Island smart-hide publishes state and releases the mutable borrow before native hover cancellation or window hiding. A layered-window regression drives the pointer callback at 120 and 96 DPI. A maximized app with a native resize frame, including the captionless ChatGPT window, follows maximized-window behavior. Non-resizable borderless fullscreen still hides the shell.

Verified with release Clippy with warnings denied, 381 core and 7 guard release tests, and the Island gallery at 100% and 125%. Five tests were ignored. Static GDI passed on this run. Dual-monitor live checks on DISPLAY1 (96 DPI) and DISPLAY2 (120 DPI) were completed during the M1 pass below.

## Settings motion M1 — Settings-only animations (`7f7fa1a`)

Appearance groups Look, Topbar and Motion. The Dock visibility row identifies Topbar, Dock and Island and keeps the full label at compact widths. Settings animations is stored as `[settings] animations`, defaults on for old configs, and observes the Windows Animation effects preference. Settings switch tracks and section chevrons settle in 120 ms. The Wallpaper loader has a static fallback. Shell surfaces keep their own animation policy.

Release build and Clippy with warnings denied passed. The release workspace suite passed 384 core and 7 guard tests, including Static GDI; five tests were ignored. Settings galleries were checked at 100% and 125%. Live automation moved Settings across DISPLAY1 (96 DPI) and DISPLAY2 (120 DPI) and verified the native switch state and persisted values on both. On both displays, the M0 live fixtures confirmed maximized edge reveal, borderless fullscreen hiding, and Island Search geometry without panic. Narrator speech, real UniKey input on the city field, and changing the Windows Animation effects preference mid-transition remain manual checks.

## Settings motion M2 — Wallpaper drafts and page fade (`c5cf5d8`)

Settings keeps Wallpaper drafts and preview results through sidebar navigation. Changing the display target or closing Settings with an edited draft opens a native TaskDialog. Apply commits to the original target before continuing, Discard proceeds, and Cancel keeps the draft. The initial mixed All displays selection does not count as an edit. A new page's painted content fades in over 120 ms using the existing Settings motion timer. Sidebar, native text entry and input routing update immediately. Desktop mode controls, Dashboard-scoped Edit Dashboard, and the Dashboard/Zen Rail/Off preview were already present from `f361259`.

Verified with release build, Clippy with warnings denied, and 387 core plus 7 guard release tests. Five tests were ignored. The Wallpaper gallery was reviewed at 100% and 125%. Live automation on DISPLAY2 verified target-specific Apply after visiting Desktop, Cancel and Discard when choosing another target, and Apply-to-All before close. On DISPLAY1, applying an unready video in the prompt kept the draft and window open, then Discard closed it. The live run used a separate profile and restored the previous Margin executable. The regression suite also covers a failed Apply and a stale asynchronous callback.

### Live checklist pass & fixes (`1cc053e`, 2026-12-16)

Running the remaining live checklist checks (UIA accessibility tree, Weather city Vietnamese Unicode input/filtering, and toggling `SPI_SETCLIENTAREAANIMATION` mid-fade and mid-switch across DISPLAY1 96 DPI and DISPLAY2 120 DPI) caught two real issues that are now fixed in `1cc053e`:

1. **Dashboard `RefCell` panic on `WM_SETTINGCHANGE` (`src-tauri/src/ui/dashboard.rs`):** toggling Windows Animation effects mid-transition caused a synchronous re-entrant `reconcile_canvas()` call while `CANVAS` was mutably borrowed across Win32 calls (`RefCell already mutably borrowed` at line 2505). Fixed by taking `Canvas` out of `CANVAS` during Win32 calls and coalescing re-entrant calls via `run_canvas_reconcile()`, with unit test `reconcile_canvas_coalesces_reentrant_calls_without_refcell_panic`.
2. **Win32 `BUTTON` UIA/Narrator `&` stripping (`src-tauri/src/settings.rs`):** single `&` characters in `SetWindowTextW` were stripped by Win32's button UIA provider (`Topbar, Dock  Island visibility`, `Shortcuts  Location`, `Show Dock  Topbar shortcut`). Fixed via `escape_button_ampersands()` / `button_window_text()` without altering owner-drawn visuals.

Verified with `cargo clippy --release --workspace --all-targets -- -D warnings` (0 warnings), `cargo test --release --workspace` (388 core + 7 guard passed, 5 ignored, Static GDI and 100%/125% offscreen galleries passed), and a clean re-run of the live DISPLAY1/DISPLAY2 pass. Built and launched `D:\Margin\target\release\margin-core.exe` (5,429,248 bytes, built `2026-12-16 16:26:10`, PID 24120) with `D:\Margin\target\release\margin-guard.exe` (205,824 bytes, built `2026-12-16 16:25:11`, PID 27104) detached in Session 1. Optional human spot-checks (Narrator voice output and physical UniKey Telex keystrokes) remain `[ ]` for Ken.


## Layered window fullscreen crash fix (2026-12-21)

Branch `fix/layered-liquid-preload` is based on `main` at `5ec6a01`. The Notification Station fullscreen diagnosis identified an invalid access in the pre-existing edge preload path from `ec8950a7`. The separate heap-corruption report (`0xC0000374`) still has no matching dump that ties it to this defect.

[`prepare_liquid_at_edge`](src-tauri/src/ui/comp_window.rs#L1353) now uses a checked lookup before reading userdata. A null, invalid, or non-Composition HWND exits without reading `GWLP_USERDATA`. Win32's `IsWindow` and the exact registered Composition class name provide the check. The existing preload creation and cleanup for hidden Composition windows are unchanged.

The userdata audit covered both shared-HWND callers and both backend implementations. [Appbar](src-tauri/src/appbar.rs#L3119) passes the Island HWND and [Dock](src-tauri/src/dock.rs#L3299) passes the Dock HWND. Both now reach the checked lookup. The remaining raw `comp_inner_mut` readers belong to typed `CompositionWindow` methods, the registered Composition window procedure, and tests with known Composition HWNDs. The Layered backend [installs](src-tauri/src/ui/window.rs#L709), [reads](src-tauri/src/ui/window.rs#L1061), and [clears](src-tauri/src/ui/window.rs#L1462) its own `WindowInner` in typed methods and its registered procedure. These class-local paths retain their direct lookup.

| Verification | Result |
|---|---|
| `cargo build --release` | Passed. |
| `cargo test --release --workspace` | Passed. 413 core and 7 guard tests passed, with 5 core tests ignored. The native regression calls preload with and without bounds for a hidden Layered HWND and for null. It verifies that the Layered HWND remains valid and hidden, with its userdata and bounds unchanged. |
| `cargo clippy --release --workspace -- -D warnings` | Passed. |
| Opt-in Composition native fixture, Frosted and Liquid | Both passed on two displays. Hidden Liquid queued and cleared a preload scene. Hidden Frosted left the preload empty. The existing live visual and recovery assertions passed. |
| Solid baseline on `main` | First Chrome fullscreen entry reproduced `0xC0000005` at `margin-core.exe+0x39BDC`. |
| Solid fix, same smart-hide fixture | Passed 3 fullscreen enter/exit cycles on DISPLAY1. |
| Solid fix, both monitors | Passed 3 cycles on each monitor. |
| Frosted fix, both monitors | Passed 3 cycles on each monitor. |
| Liquid fix, both monitors | Passed 3 cycles on each monitor. |

Desktop reproduction used Windows 11 Pro 25H2 build 26200.9974, Chrome 159.0.8154.110 and the same generated H.264 video as the diagnosis. Playback and foreground bounds were verified at 1920×1080 on DISPLAY1 and at 1920×1080 on DISPLAY2. The direct Solid comparison used smart-hide with Dock off. The two-monitor run enabled Topbar and Dock on both displays with Always Show so that each surface could be observed from a visible baseline. During fullscreen the Topbar and Dock on the covered monitor hid, and the primary Island hid only when its own display was covered. The other monitor retained its prior visibility, and the shell windows recovered their prior bounds and visibility on exit. The previous Margin process was relaunched with its original profile. Local logs and stack extracts are in `D:/Margin-fullscreen-qa/`.

## Notification Station Part A — fullscreen crash diagnosis (2026-12-21)

**The crash is present on `main` before Notification Station.** A clean, locked release build of `5ec6a01` crashed on the first fullscreen transition. A second build of the same source with debug symbols reproduced it and identified an existing window-backend type mismatch in `prepare_liquid_at_edge`. No source fix was made. The underlying window-surface bug belongs in a separate issue before NS4.

### Live comparison

Windows 11 Pro 25H2 build 26200.9974, DISPLAY1 at 1920×1080 and 96 DPI. Every row uses Google Chrome 159.0.8154.110 and the same local, generated H.264 test-pattern video. The video was playing before entry, then the fixture requested HTML video fullscreen and verified both the fullscreen element and the physical foreground window bounds. Each surviving row completed three enter/exit cycles, observing at least 4.4 seconds in fullscreen per cycle. Test runs used disposable Margin and Chrome profiles, a Topbar on both displays, smart-hide, and no deliberately generated notifications. Solid provides the original reproduction, followed by separate Glass comparisons. The builds used `cargo build --release --locked` in an isolated worktree. The existing font assets were copied to its ignored dependency directory.

| Case | Commit | Appearance | Notifications | Result and Event Log |
|---|---|---|---|---|
| a | `5ec6a01` (main) | Solid | Feature absent | Crash on entry. `margin-core.exe+0x39BDC`, `0xC0000005`. |
| b | `ed3709c` (NS2) | Solid | Worker exists in the source, UI startup is unwired at this commit | Crash on entry. `margin-core.exe+0x2ED4C`, `0xC0000005`. |
| b | `773960f` (NS3) | Solid | Tab on, toast on | Crash on entry. `margin-core.exe+0x2FC1C`, `0xC0000005`. |
| c | `63969a3` (Part A) | Solid | Tab off | Crash on entry. `margin-core.exe+0x2FC1C`, `0xC0000005`. No Notifications worker in the dump. |
| d | `63969a3` | Solid | Tab on, toast off | Crash on entry in the clean build and in the original `a-release`. Both show `margin-core.exe+0x2FC1C`, `0xC0000005`. The Notifications worker is present in both dumps. |
| e.a | `5ec6a01` | Glass / Frosted | Feature absent | 3 cycles passed. Composition window confirmed. |
| e.a | `5ec6a01` | Glass / Liquid | Feature absent | 3 cycles passed. Composition window and Liquid frame submission confirmed. |
| e.c | `63969a3` | Glass / Frosted | Tab off | 3 cycles passed. Composition window confirmed. |
| e.c | `63969a3` | Glass / Liquid | Tab off | 3 cycles passed. Composition window and Liquid frame submission confirmed. |
| Control | `63969a3` | Solid | Tab on, toast on | Crash on entry. `margin-core.exe+0x2FC1C`, `0xC0000005`. The Notifications worker is present in the dump. |
| Symbols | `5ec6a01` (diagnostic build) | Solid | Feature absent | Crash on entry. `margin-core.exe+0x39AFC`, `0xC0000005`. |

Evidence is local to `D:/Margin-fullscreen-qa/`. The `browser-*.log` files record the results and generated paths. The `matrix-*/` directories contain allowlisted Margin lifecycle and rendering logs and symbolized or module-relative WER stack extracts. The live thread-name probe missed the worker, so the worker observations in the table come from the dump thread lists. Original WER dumps stayed in Windows' local CrashDumps directory. No notification payload or app label was written into the report or the captured logs. The older ffplay reproduction on the original `a-release` executable also faulted at `margin-core.exe+0x2FC1C`, reading address `0x18`, followed by `0xC000041D`. The 07:55 heap-corruption entry on 2026-12-21 was `0xC0000374` at `ntdll.dll+0x112FC5` from `target/release/margin-core.exe`. No matching PID 7468 dump was found. Its relationship to this crash remains unverified.

### Confirmed crash path and source

The diagnostic main dump identifies the UI thread through `app::run_message_loop` and `DispatchMessageW`. The native callback entered `appbar::host_subclass_proc → evaluate_foreground → set_bar_fullscreen → evaluate_bar_smart_hide → comp_window::prepare_liquid_at_edge`. It failed in `Scene` drop glue while dropping an `Rc<RefCell<Capture>>` from a vector, attempting to read address `0x19`. The affected HWND was a `MarginNativeUiLayeredWindow`.

- [appbar.rs](src-tauri/src/appbar.rs#L3119) passes the Island HWND to `prepare_liquid_at_edge` regardless of the backend. This call predates Notification Station.
- [window.rs](src-tauri/src/ui/window.rs#L690) stores a boxed `WindowInner` in the layered window's `GWLP_USERDATA`. [Backend selection](src-tauri/src/ui/window.rs#L934) uses that window for Solid and as a fallback when Composition is unavailable.
- [comp_window.rs](src-tauri/src/ui/comp_window.rs#L1353) reads the userdata through [`comp_inner_mut`](src-tauri/src/ui/comp_window.rs#L1374) as a `CompWindowInner` without validating the window class or backend. After fullscreen hides the native window, the helper reaches `inner.glass_preload = None`, which drops a supposed `Scene` from the wrong struct layout. The frame and faulting read match this code path. The helper and untyped appbar call are present in `ec8950a7` on `main`.
- The appropriate follow-up is a separate main-branch issue to make preload dispatch backend-aware. Its regression should exercise a hidden layered Island and verify the Composition preload path still works. Config selection alone would miss a Glass surface that falls back to the layered backend.

### Branch audit

**Fullscreen and Island.** Existing WinEvent location and foreground hooks, shell messages, and rechecks route to the appbar on the UI thread. The stack above confirms the thread for this reproduction. Notification Station's separate [`interrupt_state`](src-tauri/src/ui/panels/notifications.rs#L311) runs from the UI's dispatched arrival handling or an applicable configuration change. It queries `SHQueryUserNotificationState` for busy, presentation and D3D fullscreen, consults tracked monitor fullscreen state, and conditionally queries Quiet Hours. It does not subscribe to a shell notification callback. The worker callback posts a Rust closure to the dispatcher, whose existing Win32 implementation transports a boxed task and executes it on the owning thread. It carries no listener, WinRT operation, D2D or Composition object.

Part A adds a pure visibility decision and applies it through the existing smart-hide transition. Its new fullscreen discard path clears a thread-local toast value and its timer. The new notification rendering path changes geometry and draws through the existing SurfaceWindow. No new window or surface creation/destruction, raw pointer, or fullscreen FFI is introduced by that decision. Existing fullscreen calls can hide the window and reach the faulty shared preload helper even with notification code absent. The audit found no cross-thread UI or WinRT object use in the observed path.

**Listener lifetime.** [`Worker::spawn`](src-tauri/src/notification_listener.rs#L145) constructs and uses `WindowsBackend` inside `margin-notifications`. [The backend](src-tauri/src/notification_listener.rs#L379) owns the listener and declares its STA guard last, so the COM fields are dropped on the worker before `RoUninitialize`. The worker pumps messages while polling the async operation and cancels it on stop or timeout. There is no `NotificationChanged` subscription or completion closure. [`Worker::drop`](src-tauri/src/notification_listener.rs#L202) sets the stop flag, clears the view, signals the event and joins. The event allocation is shared by `Arc`. Only the last owner closes it. The release build dispatches the permission request to that STA as well.

| New `unsafe` in `main..63969a3` | Size and lifetime review |
|---|---|
| `appbar.rs` native test: `GetForegroundWindow`, `IsWindowVisible`, and both `MonitorFromWindow` calls | Passes live fixture HWNDs or reads the foreground HWND, with no caller-owned output buffer. The test owns the two windows across each call. |
| `notification_listener.rs`: `CreateEventW`, `SetEvent`, `MsgWaitForMultipleObjectsEx`, `PeekMessageW`, `TranslateMessage`, `DispatchMessageW`, `CloseHandle` | Wait receives one HANDLE by slice, and WM functions use a Win32-sized stack `MSG`. The waiter retains its `Arc` throughout the wait and pump. `CloseHandle` is issued only by the final owner. |
| `notification_listener.rs`: `RoInitialize`, `RoUninitialize`, and WIC `CoCreateInstance` | The STA is balanced on successful initialization, with COM values scoped to its worker. WIC returns a typed COM interface. The icon wrapper caps the encoded input and binds the read slice length to the returned WinRT buffer length. It does not hand a raw output buffer to WIC. |
| `notifications.rs`: `InvalidateRect`, `GetForegroundWindow`, `SetForegroundWindow`, `SetFocus`, `IsWindow` | Runs on the UI thread. Invalidation passes a null optional rect. The saved foreground HWND is checked before restore, though validity alone cannot rule out HWND reuse. There is no user-memory pointer or write. |
| `notifications.rs`: `SHQueryUserNotificationState` | The generated binding supplies an enum-sized output. No local struct layout or cast is involved. |
| `notifications.rs`: `GetModuleHandleW`, `GetProcAddress`, function-pointer `transmute` and `NtQueryWnfStateData` invocation | Reads a two-`u32` state name and supplies live four-byte stamp, level and capacity variables. Capacity starts at four and the result requires a four-byte payload. The function pointer lives inside loaded ntdll. The ABI is undocumented, so these local buffer checks are not a platform guarantee. This new block cannot run on the crashing main build. |
| `notifications.rs`: `SetTimer`, `KillTimer`, `GetKeyState` | The UI dispatcher owns the timer, with no callback pointer passed. Key-state query takes a virtual key and has no output buffer. |
| `notifications.rs`: `ShellExecuteW`, `CoCreateInstance` for `IApplicationActivationManager`, `ActivateApplication` | Static URI and verb storage live for the shell call. The app ID is a locally owned UTF-16 vector with a terminator and no interior NUL, retained through the synchronous activation call. The COM interface is typed and released in the UI call scope. |
| `notifications.rs`: both `IAccPropServices` creations, `ClearHwndProps`, `SetHwndPropStr`, `NotifyWinEvent` | Accessibility property slices use the generated length-aware binding. Name and description are NUL-terminated local vectors alive through the synchronous calls. The event receives only HWND and integer IDs. These blocks serve the open notification panel. |

The branch exposes the existing OS build query for the listener but adds no unsafe instructions to that query. The heap-corruption event alone does not show a write overflow or a double free in any of the branch additions. The proven main defect can operate on a wrong memory layout, which makes a heap error possible without identifying the historical event's cause.

## Notification Station NS4 — Task Manager removal

**Main integration.** Local `main` fast-forwarded to `8f62647`. Release build, workspace tests (413 core and 7 guard passed, 5 ignored), and Clippy with warnings denied passed after the merge. Rebase of Notification Station applied all six commits without conflicts or patch changes. Its three release gates passed (423 core and 7 guard tests passed, 6 ignored). The separate main test commit `2e31d5e` added an unconditionally run native regression for a hidden Composition window. With Liquid enabled, `Some(bounds)` prepares a scene and `None` clears it, with the window staying hidden. The main workspace suite then passed 414 core and 7 guard tests, with 5 ignored. The subsequent rebase carried that test into NS4 and preserved the earlier notification diagnosis.

**NS4.** Removed the Island Task Manager tab, Settings switch, sampling timer, process list, and its gallery fixture. The Dock retains its confirmed **End task** action. `process_end.rs` retains process identification and eligibility checks, reopens the process after confirmation, and verifies creation time plus critical/protected status before requesting termination. The process guard test verifies that the action refuses this process and known protected executable names. No user process was terminated during testing.

**Legacy configuration.** A legacy `task_manager` tab becomes `notifications` at its first position on load. If Notifications is present already, the reader keeps that entry in its original position and removes Task Manager. Other tab entries keep their order. The runtime logs migration once per process. Loading migrates the in-memory configuration. Saving the Island tab list through Settings writes the current keys.

| NS4 check | Result |
|---|---|
| `cargo build --release` | Passed. Local test executable and guard are together under `target/ns4-build/`. |
| `cargo test --release --workspace` | Passed. 426 core and 7 guard tests passed, with 6 core tests ignored. Covers legacy order, an already-enabled Notifications tab, a modern list with Notifications disabled, the Dock process guard, and the hidden Composition preload. |
| `cargo clippy --release --workspace -- -D warnings` | Passed. |
| Native Settings with legacy config on DISPLAY1 and DISPLAY2 | Passed. Notifications was enabled and Task Manager was absent on both displays. A subsequent config reload kept the migration to one log line. The previous Margin process was restored. |
| Offscreen gallery | All 12 Notifications PNGs rendered at 100% and 125% across Dark/Light and Frosted/Liquid/Solid. The gallery uses the default tab strip. Inspected representative sheets and regenerated System tabs at both DPI scales with Quick Controls, Screen Time, and Tools. |

NS5 awaits Ken's approval of the NS4 build. The real-toast matrix, Windows permission prompt and revocation, desktop Liquid behavior, and RAM measurements were deferred to that milestone.

## Notification Station NS5 — Windows QA

**Build under test:** `ca08639` on Windows 11 Pro 25H2 build 26200.9974, with two attached 1920×1080 monitors at 100% and 125%. The release SHA-256 was `DABA05ADF6636E7A9EA41B6E657689A543A01B2208D6A3911376059E27691163`, matching the NS4 build. Chrome 159.0.8154.110 played the generated H.264 fixture. Margin profiles were disposable. The OS notification tests used identifiable synthetic toasts. The prior Margin process and original DND state were restored.

| NS5 | Result | Evidence and limits |
|---|---|---|
| 1. Real-toast regressions | Pass | The card revealed the smart-hidden primary Island, expired back to hidden, and left maximized bounds and focus intact. With a maximized or focused secondary window, the card stayed on the primary. DND showed the card with the default setting and suppressed it when opted out, with a new `dnd_disabled` entry. Windowed playback showed the card. Tab focused **Open app** and added the Ink Red ring. |
| 2. Real fullscreen | Pass for transitions | Chrome completed 18 enter/exit cycles, three per monitor in each of Solid, Frosted and Liquid, with no crash during the transitions. Topbar, Dock and Island hid and restored on the expected displays. A Windows toast sent during primary fullscreen in each material was suppressed with `fullscreen`. A separate shutdown defect and its retest are recorded below. |
| 3. Notifications panel | Partial | The gallery and automated tests cover Loading, Empty, Permission needed, Unavailable, Error and populated states. Live Windows verification covered 12 toasts, scrolling to an older entry, clicking into details, Vietnamese and emoji preservation in a long detail, opening the correct sender, and dismissing one entry from Windows history (12 → 11). Clear all showed confirmation and Cancel preserved the list. Full confirmation was not run because the listener found 21 unrelated notifications alongside the 11 fixture items. The Search-to-Notifications flow opened on the secondary display with panel bounds inside its work area. |
| 4. Windows access | Requires an appropriate Windows session | Windows Settings showed global notification access controls and no identifiable Margin-specific switch. The account was already Allowed. Per-app revoke, the Unspecified prompt and regrant were not verified live. The test left global access intact. Worker tests cover conversion to Permission needed and feed clearing upon revocation. |
| 5. Lifecycle | Partial | Native Settings disable/re-enable measured one worker → zero → one in the same process. A lock/unlock session-message fixture stopped the worker and hid the panel, then restarted the worker. Real Windows locking and interactive unlock were not run. Although the worker shut down, working set stayed above the original baseline. |
| 6. RAM and CPU | Accepted after review | Core + Guard working set rose about 3.7 MiB and private memory about 1 MiB with the tab enabled. Working set stayed about 3.6 MiB above baseline after disable. CPU was 0.0247% of total machine capacity while enabled idle and 0.0989% after the batch. |
| 7. Log privacy | Pass for Notifications logging | QA marker scans found zero synthetic titles or bodies in the Core and Guard logs. The notification skip messages carry reason codes. The sender name was absent in the feed-only run. Opening Calculator produces the existing separate foreground-app diagnostic `active_window: process=CalculatorApp`, so an unscoped name substring check can match that event. No private Windows notification data was exported. |
| 8. Dock and config migration | Pass | An owned test window received the Dock **End task** confirmation. Cancel kept it running, then Yes ended it. A legacy `task_manager` fixture loaded Notifications and emitted one migration line across startup and reload. |
| 9. Gallery and live Liquid | Pass | Twelve PNGs rendered across Dark/Light × Frosted/Liquid/Solid × 100%/125%, including status, list, detail and toast views. Representative sheets were compared with frozen Ink rules and all twelve dimensions were checked. The live secondary Dock screenshot and capture logs record Liquid on the actual desktop. |

### Resources

Values are medians of 15 Core + Guard working-set samples, 400 ms apart, with Settings closed. CPU is the combined process CPU time divided by elapsed wall time and all 20 logical processors. The fixture first warmed Settings with Notifications disabled, then measured the enabled idle state, the same worker after receiving a batch of 12 Windows toasts, and disabled again before opening the notifications panel. Ken accepted the measured working-set and private-memory deltas. Disabling stops the worker and clears the feed and icon cache. The working set does not return to the initial baseline because loaded WinRT and WIC components remain resident in the process.

| State | Working set | Delta | Private memory | CPU of machine | STA threads |
|---|---:|---:|---:|---:|---:|
| Disabled | 104.473 MiB | — | 67.504 MiB | 0.0000% | 0 |
| Enabled, idle | 108.133 MiB | +3.660 MiB | 68.492 MiB | 0.0247% | 1 |
| Enabled, after 12 toasts | 108.113 MiB | +3.641 MiB | 68.426 MiB | 0.0989% | 1 |
| Disabled again | 108.047 MiB | +3.574 MiB | 68.211 MiB | 0.0000% | 0 |

### Separate exit defect and final gates

A post-transition shutdown issue already seen in the clean main comparison reproduced independently of fullscreen. On the NS5 baseline, Solid exited with `0x0000087A` at `KERNELBASE.dll+0xC569A`; Frosted and Liquid exited with `0xC0000409`. WER stacks reached D2D/DXGI or D3D/Composition release from Rust thread-local destructor execution during process detach. This differs from the fullscreen entry access violation fixed by `8f62647`. The small fix in `a5ab946` releases the UI thread's shared Composition and Graphics caches at the end of normal window cleanup while the graphics DLLs are still active. A direct comparison reproduced the baseline error in all three materials. The patched build then exited with status zero in nine runs, three per material, with no corresponding Windows Application Error event.

On `a5ab946`, `cargo build --release`, `cargo test --release --workspace`, and `cargo clippy --release --workspace -- -D warnings` all passed. Workspace tests counted 426 passed and 6 ignored in Core, plus 7 passed in Guard. The final executable SHA-256 was `778CD59CB5C07081F47D5A792F96A2DB18E3D8A423448FE28CA0E2EDEB90B423`. Evidence and both binaries are in `D:/Margin-NS5-QA/`. The older fullscreen evidence stays in `D:/Margin-fullscreen-qa/`.

## Hide Windows banners (2026-12-21)

Opt-in switch `[notifications] hide_windows_banners` (`src-tauri/src/banners.rs`), default off.

- Spike on Windows 11 build 26200, run outside Margin with a generated test sender: `ShowBanner = 0` (DWORD) in the sender's `Notifications\Settings\<AUMID>` key hid the banner on the next toast without a restart, `UserNotificationListener` still returned that toast, and removing the value brought the banner back.
- `cargo build --release --workspace`, `cargo test --release --workspace` (427 core and 7 guard passed, 6 ignored) and `cargo clippy --release --workspace --all-targets -- -D warnings` passed.
- Live run of the new release build with Ken's approval, installed Margin closed, two stacked 1920 wide displays, generated test sender. Switch off: Windows banner and Island card both showed. Switch on: Island card only, no banner on either display, and the six apps then in the feed with banners on were set to 0; apps already off were not recorded. Quit restored every value, and the next start hid them again. Turning the switch off from the Settings tile restored them, emptied the list and the banner came back. Afterwards the `ShowBanner` snapshot matched the one taken before, `config.toml` was restored byte for byte and the installed Margin was running again.
- Not checked: the Island on the secondary display (both the banner and the card appear on one display), Windows session lock, and permission revocation.
- `NotificationsConfig` rejects unknown keys, so an older Margin will not accept a `config.toml` that contains `hide_windows_banners`. Delete the line before going back to an older build.

## Notifications Open app for desktop apps (2026-12-21)

`ActivateApplication` only starts packaged apps, so Open app failed for desktop sources such as Antigravity and Discord. It now resolves the AUMID with `launcher::resolve_app_id` and opens it with `launcher::open`, which raises a running window first. Antigravity, Discord and Claude resolved on Ken's machine; the click itself is for Ken to confirm.
