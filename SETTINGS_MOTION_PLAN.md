# Margin — Checklist cải thiện Settings và Motion

Cập nhật 2026-12-16. Base đã kiểm tra là `main@33a134d` tại `D:/Margin`. Mốc 0–2 đã được Ken duyệt và triển khai.

## Cách tiếp tục

1. Đọc `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md` và phần bàn giao cuối checklist. Xác minh branch, HEAD và cây làm việc bằng `git log -1`, `git status --short --branch` và `git worktree list`.
2. Lấy checklist từ nhánh `docs/settings-motion-plan` nếu main chưa có bản commit. Làm mỗi mốc trên nhánh và worktree riêng. Sau khi merge, xác minh commit đã nằm trên nhánh đích và worktree sạch rồi mới dọn checkout tạm.
3. Đợi Ken duyệt triển khai. Làm Mốc 0 trước các thay đổi Settings. Nếu gặp mục **Quyết định còn mở**, dừng phần phụ thuộc và hỏi Ken. Tiếp tục phần độc lập đã được duyệt.
4. `[x]` cần có file, hàm hoặc nội dung liên quan, commit hash và kết quả xác minh phù hợp. Ghi **IN PROGRESS** bên cạnh mục đã làm một phần, kèm việc còn lại. Bản plan này được đối chiếu với mã nguồn bằng đọc tĩnh.
5. Giữ sáu trang Settings, phong cách Ink, control Win32 native và ô nhập Win32 EDIT hỗ trợ UniKey. Với thay đổi UI hoặc config, cập nhật `.claude/DESIGN_FROZEN.md` và `DESIGN.md` cùng commit. Mọi push cần Ken yêu cầu riêng.

## Mốc 0 — Hai bug cần xử lý trước Settings

- [x] **M0.1 Island — crash khi chuyển DPI giữa hai màn hình (`e600a05`).** `src-tauri/src/island.rs` → `set_smart_hide_shown()`, `hide_island_if_slid_out()`, `destroy()`. Báo cáo ghi `RefCell already mutably borrowed` tại `src-tauri/src/island.rs:2485` trong `on_pointer()`, khi Island chuyển giữa DISPLAY2 (120 DPI) và DISPLAY1 (96 DPI). Đã chốt state và kết thúc borrow trước `cancel_hover()`, `SetWindowPos`, `UpdateLayeredWindow` và các thao tác ẩn cửa sổ có thể gọi ngược vào window procedure.
- [x] **M0.1 hồi quy (`e600a05`).** `src-tauri/src/island.rs` → `smart_hide_cancels_native_hover_after_releasing_state_at_each_dpi()` tái hiện callback đồng bộ quay vào pointer handler ở 120 và 96 DPI. Kiểm tra live cả hai chiều DISPLAY1 ↔ DISPLAY2 (hoàn tất cùng lượt M1, ghi trong `NATIVE_UI_HANDOVER_REPORT.md`), không panic.
- [x] **M0.2 fullscreen — cửa sổ maximize không caption (`e600a05`).** `src-tauri/src/appbar.rs` → `has_maximized_frame()`, `is_ordinary_maximized()`. `33a134d` đã xử lý cửa sổ có caption và resize frame tràn khung, kể cả khi thiếu cờ maximize. Mở rộng phân loại tổ hợp `WS_MAXIMIZE | WS_THICKFRAME` thiếu `WS_CAPTION` (như ChatGPT `Chrome_WidgetWin_1`, style `0x15070000`) là maximized trước nhánh kiểm kích thước, vẫn giữ quy tắc ẩn fullscreen với popup borderless thật thiếu `WS_THICKFRAME`.
- [x] **M0.2 hồi quy (`e600a05`).** `src-tauri/src/appbar.rs` → `captioned_and_resizable_maximized_windows_are_ordinary()` kiểm tra geometry/style của ChatGPT, popup fullscreen borderless và ca captioned ở `33a134d`. Live trên DISPLAY1 và DISPLAY2 xác nhận edge reveal cho cửa sổ maximize có resize frame và giữ quy tắc ẩn cho fullscreen thật.

## Mốc 1 — Appearance, Smart hide và Settings animations

**Điều kiện:** Mốc 0 đạt tiêu chí và mục tên key đã được Ken xác nhận.

- [x] **ĐÃ CÓ nền tảng reduced motion của Windows.** `src-tauri/src/ui/mod.rs` → `system_animations_enabled()` (`e15f391`). `src-tauri/src/settings.rs` → `sync_wallpaper_loader_timer()` áp dụng vào loader Wallpaper (`a561a08`).
- [x] **S1.1 Appearance (`7f7fa1a`).** `src-tauri/src/settings.rs` → `layout_with_sections()`, `paint_clarity_slider()`: nhóm **Look** (Theme, Material, Glass clarity, Clock digits), **Topbar** (Display, Position) và **Motion**; giữ Glass clarity đọc được ở chiều rộng tối thiểu và hiển thị disabled khi Material là Solid.
- [x] **S1.2 Smart hide (`7f7fa1a`).** `src-tauri/src/settings.rs` → `layout_with_sections()`, `row_label()`, `paint_backdrop()`: trong Dock → Placement and visibility, dành đủ chiều rộng cho **Topbar, Dock & Island visibility** (**Always show / Smart hide**) và mô tả edge-reveal bên dưới.
- [x] **S1.3 Switch (`7f7fa1a`).** `src-tauri/src/settings.rs` → `Ctl::SettingsAnimations`, `layout_with_sections()`, `paint_backdrop()`: thêm **Settings animations** trong Appearance → Motion với mô tả `Animate controls only in the Settings window.` và dòng trạng thái `Animation effects are off in Windows.` khi Windows tắt hiệu ứng; cập nhật `.claude/DESIGN_FROZEN.md` và `DESIGN.md`.
- [x] **S1.4 Config (`7f7fa1a`).** `src-tauri/src/config.rs` → `SettingsConfig` (`[settings] animations = true`), `settings_animations_defaults_on_and_round_trips_without_touching_other_settings()`; `src-tauri/src/settings.rs` → `settings_animation_switch_writes_only_its_setting()`.
- [x] **S1.5 Motion (`7f7fa1a`).** `src-tauri/src/settings.rs` → `ControlMotion::position()`, `paint_control_motion()`, `sync_control_motion()`, `tick_control_motion()`, `control_motion_reaches_its_target_and_can_reverse_in_place()`: nội suy núm switch, màu track và chevron xoay 120 ms, snap và hủy timer khi tắt motion hoặc đóng cửa sổ.
- [x] **Demo S1 trên hai màn hình (`7f7fa1a`).** Chuyển cửa sổ Settings giữa DISPLAY1 (96 DPI) và DISPLAY2 (120 DPI), kích hoạt switch native Off rồi On và xác minh cả tên trợ năng và TOML sau khi reload. Chụp và xem gallery 100% và 125% (Appearance, Dock, Desktop).
- [ ] **Kiểm tra thủ công bổ sung.** Đã kiểm tra live tự động trên `main@1cc053e` (DISPLAY1 96 DPI + DISPLAY2 120 DPI): cây UIA/Narrator giữ đủ ký tự `&` (`Topbar, Dock & Island visibility`, `Shortcuts & Location`, `Show Dock & Topbar shortcut`) và cập nhật trạng thái `Animation effects are off in Windows.`; ô Weather city nhận Unicode `WM_CHAR` (`Hà Nội`), lọc không dấu (`sao` → `São Paulo`) và thoát sạch bằng `Esc`; bật/tắt `SPI_SETCLIENTAREAANIMATION` ngay giữa fade chuyển trang và giữa chuyển động switch không còn panic (`1cc053e` đã sửa crash `RefCell already mutably borrowed` tại `dashboard.rs` khi đổi Animation effects giữa chừng). Giữ `[ ]` để Ken tự nghe đọc trực tiếp bằng Narrator và gõ Telex bằng UniKey thật nếu muốn.

## Mốc 2 — Bản nháp Wallpaper và chuyển trang

**Điều kiện đã đạt:** Ken duyệt tiếp Mốc 2 sau demo và kiểm tra Dock trên hai màn hình.

- [x] **ĐÃ CÓ Desktop mode và preview ở đầu trang (`f361259`).** `src-tauri/src/settings.rs` → `layout_with_sections()`, `paint_desktop_preview()`. Đã xác nhận đủ ba mode Dashboard / Zen Rail / Off, preview riêng cho từng mode ở đầu trang, option lọc theo mode đang chọn và nút **Edit Dashboard** (`Ctl::EditWidgets`) nằm trong nhóm Dashboard.
- [x] **ĐÃ CÓ fix rò control video giữa Wallpaper và Desktop (`9bdc1fd`).** `src-tauri/src/settings.rs` → `native_page_walk_hides_other_pages_controls_and_isolates_previews()`. Giữ coverage khi chỉnh luồng trang.
- [x] **S2.1 Bản nháp giữa các trang (`c5cf5d8`).** `src-tauri/src/settings.rs` → `on_click()`, `WallpaperDraft::has_edits()`, `WallpaperDraft::dirty()`, `wallpaper_draft_survives_page_changes_and_failed_apply_keeps_its_target()`, `selecting_all_with_mixed_wallpapers_does_not_by_itself_create_an_edit()`. Live đã mở Desktop rồi quay về và Apply riêng cho DISPLAY2.
- [x] **S2.2 Đổi màn hình đích hoặc đóng cửa sổ (`c5cf5d8`).** `src-tauri/src/settings.rs` → `choose_wallpaper_display()`, `resolve_wallpaper_exit()`, `finish_wallpaper_exit()`, `apply_wallpaper()`, `wallpaper_applied()`, nhánh `WM_CLOSE` trong `wnd_proc()`: dùng hộp xác nhận native TaskDialog **Apply / Discard / Cancel** khi còn draft.
- [x] **S2.3 Chuyển trang (`c5cf5d8`).** `src-tauri/src/settings.rs` → `page_fade_alpha()`, `paint_window()`, `draw_item()`, `page_fade_is_nonblocking_and_finishes_at_the_motion_deadline()`: fade-in nội dung 120 ms với sidebar đứng yên, dùng điều kiện motion của S1; focus, hit testing và Tab theo trang mới ngay.
- [x] **Demo S2 (`c5cf5d8`).** Live trên DISPLAY2 giữ draft qua Desktop. Cancel giữ target, Discard chuyển sang All displays, Apply lưu rồi mới đóng. Mở lại trên DISPLAY1, Apply với video chưa sẵn sàng giữ cửa sổ và draft, sau đó Discard đóng được. Test hồi quy mô phỏng lỗi lưu và callback cũ.

## Cổng xác minh và bàn giao

- [x] Khi từng mốc đã có thay đổi sản phẩm, chạy test hồi quy liên quan, `cargo build --release --workspace`, `cargo test --release --workspace` và `cargo clippy --release --workspace --all-targets -- -D warnings`. Tái tạo và xem UI gallery ở DPI 100% và 125%. Ghi riêng kết quả test GDI Static đã lỗi từ trước. (`e600a05`: 381 core + 7 guard, 5 ignored; `7f7fa1a`: 384 core + 7 guard, 5 ignored; `c5cf5d8`: 387 core + 7 guard, 5 ignored; Clippy `-D warnings` và Static GDI đều đạt cả 3 mốc; đã xem gallery 100% và 125%.)
- [x] Chạy live cả DISPLAY1 (96 DPI) và DISPLAY2 (120 DPI). Ghi commit, kết quả từng lệnh và từng ca live trong checklist và `NATIVE_UI_HANDOVER_REPORT.md`. Với thay đổi hành vi UI hoặc config, cập nhật hai spec Ink trong cùng commit sản phẩm. (`.claude/DESIGN_FROZEN.md` và `DESIGN.md` đã đồng bộ tại `e600a05`, `7f7fa1a`, `c5cf5d8`; bản release mới nhất từ `c5cf5d8` đã build tại `D:\Margin\target\release\margin-core.exe` lúc 2026-12-16 15:48:24 và chạy live cùng `margin-guard.exe` trên DISPLAY1/DISPLAY2; các mục kiểm tra thủ công ở M1 vẫn để `[ ]` cho Ken tự thử.)

## Quyết định còn mở

- [x] **Tên key duyệt ngày 2026-12-16.** Ken xác nhận `[settings] animations = true`, mặc định On, chỉ cửa sổ Settings. Đặc tả tại `SETTINGS_MOTION_PLAN.md` (bản gốc `e3491ef`).
- [x] **Duyệt Mốc 0 + Mốc 1.** Ken duyệt ngày 2026-12-16. Phạm vi trong `SETTINGS_MOTION_PLAN.md` (`e3491ef`).
- [x] **Duyệt Mốc 2.** Ken đã duyệt tiếp sau demo Mốc 1 và kiểm tra Dock.

## Bàn giao hiện tại

M0.1 đã kết thúc borrow trạng thái trước khi gọi `cancel_hover()` và các thao tác ẩn cửa sổ trong `island.rs` (`set_smart_hide_shown()`, `hide_island_if_slid_out()`). M0.2 mở rộng `appbar.rs` → `is_ordinary_maximized()` cho cửa sổ maximize có resize frame. Hai lỗi được kiểm tra trong commit Mốc 0. Clippy release với warnings denied đạt. Workspace release có 381 test core và 7 test guard đạt, 5 test được bỏ qua. Test GDI Static đạt trong lượt này. Đã xem PNG Island ở 100% và 125%. Live trên DISPLAY1 và DISPLAY2 xác nhận edge reveal cho cửa sổ maximize có resize frame, tiếp tục ẩn với fullscreen borderless thật và Island Search chuyển được tới tọa độ theo DPI của từng màn hình. Không có panic trong lần chạy hai màn hình. Lần kiểm tra đầu Search ở DISPLAY2 mất focus sớm sau khi đã định vị. Lần lặp kiểm theo vị trí thực và log của ứng dụng.

Mốc 1 đã triển khai. Release build và Clippy với `-D warnings` đạt. Workspace release đạt 384 test core và 7 test guard, gồm Static GDI trong lượt này, với 5 test bỏ qua. Mốc 2 đã xong. Clippy release với warnings denied và release build đạt. Workspace release đạt 387 test core và 7 test guard, 5 test bỏ qua. Đã xem Wallpaper gallery ở 100% và 125% và chạy hai màn hình bằng cấu hình QA riêng. Không thay đổi cấu hình wallpaper cá nhân.

Lượt chạy kiểm tra live phần còn mở của checklist phát hiện và đã sửa 2 lỗi trong `1cc053e`: (1) `src-tauri/src/ui/dashboard.rs` → `reconcile_canvas()` panic `RefCell already mutably borrowed` khi `WM_SETTINGCHANGE` (`SPI_SETCLIENTAREAANIMATION`) quay ngược lại trong lúc cập nhật Dashboard — đã tách borrow và chống re-entrancy qua `run_canvas_reconcile()` kèm test `reconcile_canvas_coalesces_reentrant_calls_without_refcell_panic`; (2) `src-tauri/src/settings.rs` → `escape_button_ampersands()` / `button_window_text()` giữ nguyên ký tự `&` trong tên UIA/Narrator của các `BUTTON` owner-draw. Clippy release `-D warnings`, 388 core + 7 guard test (5 ignored, gồm Static GDI và gallery 100/125) và lượt kiểm tra live DISPLAY1/DISPLAY2 đều đạt; bản release mới nhất đang chạy tại `D:\Margin\target\release\margin-core.exe` (build 2026-12-16 16:26:10, PID 24120) cùng `margin-guard.exe` (PID 27104).
