# Margin — Checklist cải thiện Settings và Motion

Cập nhật 2026-12-16. Base đã kiểm tra là `main@33a134d` tại `D:/Margin`. Mốc 0–2 đã được Ken duyệt và triển khai.

## Cách tiếp tục

1. Đọc `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md` và phần bàn giao cuối checklist. Xác minh branch, HEAD và cây làm việc bằng `git log -1`, `git status --short --branch` và `git worktree list`.
2. Lấy checklist từ nhánh `docs/settings-motion-plan` nếu main chưa có bản commit. Làm mỗi mốc trên nhánh và worktree riêng. Sau khi merge, xác minh commit đã nằm trên nhánh đích và worktree sạch rồi mới dọn checkout tạm.
3. Đợi Ken duyệt triển khai. Làm Mốc 0 trước các thay đổi Settings. Nếu gặp mục **Quyết định còn mở**, dừng phần phụ thuộc và hỏi Ken. Tiếp tục phần độc lập đã được duyệt.
4. `[x]` cần có file, hàm hoặc nội dung liên quan, commit hash và kết quả xác minh phù hợp. Ghi **IN PROGRESS** bên cạnh mục đã làm một phần, kèm việc còn lại. Bản plan này được đối chiếu với mã nguồn bằng đọc tĩnh.
5. Giữ sáu trang Settings, phong cách Ink, control Win32 native và ô nhập Win32 EDIT hỗ trợ UniKey. Với thay đổi UI hoặc config, cập nhật `.claude/DESIGN_FROZEN.md` và `DESIGN.md` cùng commit. Mọi push cần Ken yêu cầu riêng.

## Mốc 0 — Hai bug cần xử lý trước Settings

- [x] **M0.1 Island — crash khi chuyển DPI giữa hai màn hình.** Báo cáo ghi `RefCell already mutably borrowed` tại `src-tauri/src/island.rs:2485` trong `on_pointer()`, khi Island chuyển giữa DISPLAY2 (120 DPI) và DISPLAY1 (96 DPI). Điểm panic là chỗ đọc state trong handler, còn nơi giữ mutable borrow cần xác minh từ stack và đường gọi. Rà toàn bộ `island.rs`, kể cả cập nhật geometry, DPI, bề mặt và redraw. Chốt state rồi kết thúc borrow trước `SetWindowPos`, `UpdateLayeredWindow` hoặc wrapper có thể gọi ngược vào window procedure.
- [x] **M0.1 hồi quy (`e600a05`).** Thêm test tái hiện callback đồng bộ quay vào pointer handler khi đổi DPI, với assertion cho luồng có thể mượn lại state và cập nhật geometry đúng. Kiểm tra live cả hai chiều DISPLAY1 ↔ DISPLAY2, hover và mở Island Panel trong lúc chuyển. Ghi kết quả thực tế vào handover.
- [x] **M0.2 fullscreen — cửa sổ maximize không caption.** `33a134d` đã xử lý cửa sổ có caption và resize frame tràn khung, kể cả khi thiếu cờ maximize. Ca còn mở nằm ở `src-tauri/src/appbar.rs`, `is_ordinary_maximized()` và `window_covers_monitor()`. ChatGPT, class `Chrome_WidgetWin_1`, style `0x15070000`, có `WS_MAXIMIZE | WS_THICKFRAME` và thiếu `WS_CAPTION`, với `rect == bounds == work area`. Phân loại tổ hợp maximize + thick frame là maximized trước nhánh kiểm kích thước. Duy trì phân loại fullscreen với popup borderless thật phủ màn hình và thiếu `WS_THICKFRAME`.
- [x] **M0.2 hồi quy (`e600a05`).** Test geometry và style đúng của ChatGPT, popup fullscreen borderless và ca captioned đã có ở `33a134d`. Live trên cả hai màn hình, cửa sổ maximize cho phép hover mép để hiện các bề mặt, còn fullscreen thật giữ quy tắc ẩn. Ghi riêng kết quả DISPLAY2.

## Mốc 1 — Appearance, Smart hide và Settings animations

**Điều kiện:** Mốc 0 đạt tiêu chí và mục tên key đã được Ken xác nhận.

- [x] **ĐÃ CÓ nền tảng reduced motion của Windows.** `src-tauri/src/ui/mod.rs` → `system_animations_enabled()` (`e15f391`). `src-tauri/src/settings.rs` → `sync_wallpaper_loader_timer()` áp dụng vào loader Wallpaper (`a561a08`).
- [x] **S1.1 Appearance.** Trong `settings.rs` → `layout_with_sections()`, nhóm **Look** (Theme, Material, Glass clarity, Clock digits), **Topbar** (Display, Position) và **Motion**. Giữ Glass clarity đọc được ở chiều rộng tối thiểu và hiển thị trạng thái disabled khi Material là Solid.
- [x] **S1.2 Smart hide.** Trong Dock → Placement and visibility, dành đủ chiều rộng ở kích thước tối thiểu cho nhãn **Topbar, Dock & Island visibility** và hai lựa chọn **Always show / Smart hide**. Mô tả đề xuất của Ken là *Topbar, Dock & Island hide when a window covers or is maximized. Move the pointer to the edge to reveal.* Giải thích thêm khi cần rằng đưa chuột vào mép để hiện và giữ. `[dock] visibility` điều khiển Topbar, Dock và Island theo màn hình. Smart hide ẩn khi cửa sổ che hoặc phóng to sát mép. Đây là cập nhật câu chữ và layout dựa trên hành vi đã xác minh sau Mốc 0.
- [x] **S1.3 Switch.** Thêm **Settings animations** trong Appearance → Motion. Mô tả UI là `Animate controls only in the Settings window.` Ghi trong spec rằng phạm vi là Settings, còn Dock, Topbar và Island tiếp tục theo quy tắc hiệu ứng riêng. Mặc định On. Trạng thái hiệu lực là switch On và Windows Animation effects On. Khi Windows tắt hiệu ứng, hiển thị `Animation effects are off in Windows.`
- [x] **S1.4 Config.** Sau khi Ken xác nhận tên key, khai báo boolean optional theo pattern defaults của `MarginConfig` trong `config.rs`. Đề xuất `[settings] animations = true`. Config cũ thiếu cả bảng hoặc thiếu key phải parse sạch và dùng true. Dùng đường ghi hiện tại của Settings và `update_config_key()`; thay đổi có hiệu lực ngay. Test mặc định và lưu On/Off mà vẫn giữ các mục config khác.
- [x] **S1.5 Motion.** Bắt đầu với núm switch và đổi màu track trong khoảng 100–120 ms, chevron xoay khoảng 120 ms và nội dung nhóm xuất hiện ngay. Tách trạng thái tương tác khỏi nội suy vẽ. Focus và bàn phím phản hồi ngay. Khi một trong hai cờ Off, snap tới trạng thái cuối, giữ chỉ báo tĩnh ở Wallpaper khi đang xử lý và hủy timer. Khi đóng Settings hoặc hoàn tất animation, thu hồi timer. Theo dõi thay đổi hệ thống trong phiên mở.
- [x] **Demo S1 trên hai màn hình.** Chuyển cửa sổ Settings giữa DISPLAY1 (96 DPI) và DISPLAY2 (120 DPI), kích hoạt switch native Off rồi On và xác minh cả tên trợ năng và TOML sau khi reload. Chụp gallery 100% và 125%, xem Appearance, Dock và Desktop. Các mục S1.1–S1.5 cùng kết quả này nằm trong commit có thông điệp `feat(settings): add Settings-only motion and clarify preferences`. Lấy hash từ `git log -1 --grep="^feat(settings): add Settings-only motion and clarify preferences$"`.
- [ ] **Kiểm tra thủ công bổ sung.** Narrator đang chạy, bộ gõ UniKey thật, quan sát frame animation khi Windows Animation effects đổi trạng thái và bật/tắt giữa chuyển động. Test release đã bao phủ nội suy đảo chiều, config mặc định, switch và native page-walk theo chế độ của suite. Kiểm tra live ở trên đọc tên trợ năng Win32 trực tiếp.

## Mốc 2 — Bản nháp Wallpaper và chuyển trang

**Điều kiện đã đạt:** Ken duyệt tiếp Mốc 2 sau demo và kiểm tra Dock trên hai màn hình.

- [x] **ĐÃ CÓ Desktop mode và preview ở đầu trang.** `src-tauri/src/settings.rs` → `layout_with_sections()`, `paint_desktop_preview()` (`f361259`). Ba mode Dashboard / Zen Rail / Off và nhóm điều khiển theo từng mode đã có.
- [x] **ĐÃ CÓ fix rò control video giữa Wallpaper và Desktop.** `src-tauri/src/settings.rs` → `native_page_walk_hides_other_pages_controls_and_isolates_previews()` (`9bdc1fd`). Giữ coverage khi chỉnh luồng trang.
- [x] **S2.1 Bản nháp giữa các trang.** `settings.rs` → `on_click()` giữ `WallpaperDraft`, preview và target khi đổi trang. Live đã mở Desktop rồi quay về và Apply riêng cho DISPLAY2.
- [x] **S2.2 Đổi màn hình đích hoặc đóng cửa sổ.** Dùng cùng một hộp xác nhận native **Apply / Discard / Cancel** khi còn draft. Gắn vào `choose_wallpaper_display()` và nhánh `WM_CLOSE` trong `settings.rs`. **Apply** dùng đường hiện tại, lưu cho target cũ và chỉ tiếp tục đổi màn hình hoặc đóng sau khi thành công. Nếu Apply lỗi hoặc draft chưa sẵn sàng, giữ draft và target để người dùng xử lý. **Discard** bỏ draft rồi tiếp tục. **Cancel** và Esc giữ cửa sổ, draft và target. Khi draft sạch, thao tác tiếp tục trực tiếp.
- [x] **S2.3 Chuyển trang.** Thử fade-in nội dung khoảng 120 ms với sidebar đứng yên. Dùng điều kiện motion của S1. Focus, hit testing và Tab theo trang mới ngay khi đổi. Kiểm tra rapid navigation và page-walk.
- [x] **Demo S2.** Live trên DISPLAY2 giữ draft qua Desktop. Cancel giữ target, Discard chuyển sang All displays, Apply lưu rồi mới đóng. Mở lại trên DISPLAY1, Apply với video chưa sẵn sàng giữ cửa sổ và draft, sau đó Discard đóng được. Test hồi quy mô phỏng lỗi lưu và callback cũ. Các mục S2.1–S2.3 thuộc commit `feat(settings): keep wallpaper drafts and fade page changes`.

## Cổng xác minh và bàn giao

- [ ] Khi từng mốc đã có thay đổi sản phẩm, chạy test hồi quy liên quan, `cargo build --release --workspace`, `cargo test --release --workspace` và `cargo clippy --release --workspace --all-targets -- -D warnings`. Tái tạo và xem UI gallery ở DPI 100% và 125%. Ghi riêng kết quả test GDI Static đã lỗi từ trước.
- [ ] Chạy live cả DISPLAY1 (96 DPI) và DISPLAY2 (120 DPI). Ghi commit, kết quả từng lệnh và từng ca live trong checklist và `NATIVE_UI_HANDOVER_REPORT.md`. Với thay đổi hành vi UI hoặc config, cập nhật hai spec Ink trong cùng commit sản phẩm.

## Quyết định còn mở

- [x] **Tên key duyệt ngày 2026-12-16.** Ken xác nhận `[settings] animations = true`, mặc định On, chỉ cửa sổ Settings. Đặc tả tại `SETTINGS_MOTION_PLAN.md` (bản gốc `e3491ef`).
- [x] **Duyệt Mốc 0 + Mốc 1.** Ken duyệt ngày 2026-12-16. Phạm vi trong `SETTINGS_MOTION_PLAN.md` (`e3491ef`).
- [x] **Duyệt Mốc 2.** Ken đã duyệt tiếp sau demo Mốc 1 và kiểm tra Dock.

## Bàn giao hiện tại

M0.1 đã kết thúc borrow trạng thái trước khi gọi `cancel_hover()` và các thao tác ẩn cửa sổ trong `island.rs` (`set_smart_hide_shown()`, `hide_island_if_slid_out()`). M0.2 mở rộng `appbar.rs` → `is_ordinary_maximized()` cho cửa sổ maximize có resize frame. Hai lỗi được kiểm tra trong commit Mốc 0. Clippy release với warnings denied đạt. Workspace release có 381 test core và 7 test guard đạt, 5 test được bỏ qua. Test GDI Static đạt trong lượt này. Đã xem PNG Island ở 100% và 125%. Live trên DISPLAY1 và DISPLAY2 xác nhận edge reveal cho cửa sổ maximize có resize frame, tiếp tục ẩn với fullscreen borderless thật và Island Search chuyển được tới tọa độ theo DPI của từng màn hình. Không có panic trong lần chạy hai màn hình. Lần kiểm tra đầu Search ở DISPLAY2 mất focus sớm sau khi đã định vị. Lần lặp kiểm theo vị trí thực và log của ứng dụng.

Mốc 1 đã triển khai. Release build và Clippy với `-D warnings` đạt. Workspace release đạt 384 test core và 7 test guard, gồm Static GDI trong lượt này, với 5 test bỏ qua. Mốc 2 đã xong. Clippy release với warnings denied và release build đạt. Workspace release đạt 387 test core và 7 test guard, 5 test bỏ qua. Đã xem Wallpaper gallery ở 100% và 125% và chạy hai màn hình bằng cấu hình QA riêng. Không thay đổi cấu hình wallpaper cá nhân.
