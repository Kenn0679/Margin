# Margin — Checklist Canvas Dashboard

Nhánh `dashboard-canvas` trong `D:/Margin-glass`, từ `glass-blur-all@b495647`. Phần UI dựa trên kế hoạch 5 bước và mockup Dashboard trong cuộc trao đổi. Dashboard là preset để thử. Canvas hiện tại tiếp tục là mặc định.

## Cách tiếp tục

1. Đọc `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md`, `DESKTOP_THEME_IMPLEMENTATION_PLAN.md` và checklist này. Kiểm tra nhánh, worktree và diff trước khi sửa.
2. Làm lần lượt từng mục. Tick `[x]` khi xong và ghi ngay dưới mục file, hàm đã sửa và hash commit triển khai. Mục dở giữ `[ ]` và ghi `IN PROGRESS: đã làm gì, còn lại gì, lưu ý`. Nếu gặp quyết định còn mở cho mục đang làm, dừng và hỏi.
3. Mỗi thay đổi UI hoặc config đi cùng `.claude/DESIGN_FROZEN.md` ở trạng thái frozen và mirror `DESIGN.md` trong cùng commit. Bảo toàn thay đổi ngoài phạm vi và không push.
4. Viết unit test và chuẩn bị ca gallery theo từng bước. Chờ toàn bộ mục triển khai ở bước 1–5 được tick mới chạy build, test, Clippy hoặc ui-gallery. Cổng xác minh ở cuối file ghi kết quả sau khi chạy.

## Bước 1 — Chốt bố cục và hình học

- [x] **D1.1** — Chốt một mặt Ink cho Canvas. Weather là điểm nhìn chính, Notes nằm ở cột phải, System và Power nằm ở dải dưới. Dùng chung viền ngoài, đường chia 1 px, typography Ink và đồ họa chấm cho dữ liệu. Đã ghi kích thước, tỉ lệ và quy tắc kẹp trong frozen spec và mirror.
  - `.claude/DESIGN_FROZEN.md`, `DESIGN.md`. Commit `20145e2`.
- [x] **D1.2** — Bổ sung hình học thuần cho frame, vùng bấm, đường chia và vùng Notes, dùng chung cho Canvas và popup. Viết test cỡ tối thiểu, vùng làm việc nhỏ, phần bị tắt và mở rộng/thu gọn.
  - `ui/dashboard.rs` (`View::fit`, `layout`), `ui/mod.rs`. Commit `b4ab2fd`.

## Bước 2 — Tách nội dung khỏi khung và chọn surface

- [x] **D2.1** — Tách phần vẽ nội dung Weather, System, Power và Notes khỏi viền thẻ. Thêm painter của Dashboard dùng chung payload và số liệu hiện có. Đường routing Notes được nối trong D2.3.
  - `ui/dashboard.rs` (`paint`), `ui/widgets.rs` và `ui/notes_card.rs` (painter nội dung), spec và mirror. Commit `5f2394d`.
- [x] **D2.2** — Tạo surface dùng chung qua `SurfaceWindow::create_for_material` cho Glass/Solid và fallback. Dùng clip/bounds của Dashboard, với window mode do Canvas hoặc Zen Rail cung cấp.
  - `ui/dashboard.rs` (`Surface::create`, `Handler::paint`), spec và mirror. Commit `4968435`.
- [x] **D2.3** — Dùng lại popup Win32 EDIT và các action Notes. Đồng bộ vị trí theo hình học, bounds và DPI; thu hồi khi rời vùng Notes, đóng surface hoặc vào Edit Mode. Viết test vùng Notes theo chế độ và bounds.
  - `ui/dashboard.rs` (`State::sync_notes`, `Surface::set_bounds`, handler Notes). Commit `bb11bea`.

## Bước 3 — Preset Canvas, Edit Mode và Desktop Themes

- [x] **D3.1** — Thêm lựa chọn Dashboard native để bật thử. Canvas ghim Dashboard khi bật, giữ mặc định và bố trí widget rời. Có trường riêng cho màn hình, vị trí và kích thước. Edit Mode ghi trường này ở D3.2.
  - `config.rs::DashboardConfig`, `ui/settings.rs`, `ui/dashboard.rs::refresh_canvas`, `widgets.rs::active_mask_for_config`. Commit `bd84f3f`.
- [x] **D3.2** — Trong Edit Mode, di chuyển và resize Dashboard như một khối. Tái sử dụng snap 8 DIP, vùng làm việc và quy tắc tránh Dock/Topbar. Lưu ID hoặc tên màn hình theo quy ước đang dùng, cùng offset và kích thước theo DIP. Viết test DPI hỗn hợp, vùng làm việc thay đổi, màn hình tách/rút và khôi phục đặt chỗ đã lưu.
  - `ui/dashboard.rs::drag_frame/canvas_placement`, `config.rs::save_dashboard_placement`, `app.rs`, `edit_mode.rs`. Commit `debf675`.
- [x] **D3.3** — Định nghĩa phần Dashboard trong biểu diễn layout của `desktop-themes.json`. Preset cũ thiếu trường mới đọc được qua Serde default. Áp dụng qua transaction hiện có cho **Apply all** và **Widget layout only**. **Wallpaper only** giữ nguyên Dashboard, còn layout Apply giữ Pure/master switch. Ghi rõ quy tắc preset thiếu trường, monitor mất và stale draft. Viết test đọc preset cũ, round trip, cả ba phạm vi và thao tác lặp.
  - `desktop_themes.rs::Layout`, `config.rs::patch_desktop_theme/set_dashboard_placement`. Commit `6ebd6e8`.

## Bước 4 — Nối dashboard với Zen Rail

- [x] **D4.1** — Giữ chip, thứ tự và số liệu gọn của Zen Rail. Khi tính năng Dashboard được áp dụng theo phạm vi đã duyệt, bấm Weather/System/Power mở một popup dùng chung ở đúng phần tương ứng. Bấm chip khác chuyển phần trong cùng popup. **Mở rộng** hiện toàn bộ Dashboard, gồm Notes.
  - `rail.rs::toggle_dashboard/toggle_dashboard_expanded`, `bar.rs`, `ui/dashboard.rs::Handler`. Commit `3bd93ce`.
- [x] **D4.2** — Đặt popup theo cạnh và màn hình của chip, clamp vào vùng làm việc và reflow khi thiếu chỗ. Bấm lại chip đang mở, Esc, bấm ngoài hoặc trigger biến mất sẽ đóng popup. Edit popup của Notes thuộc vùng tương tác bên trong và được thu hồi khi đóng. Viết unit test anchor bốn cạnh, nhiều màn hình, đổi chip và quy tắc đóng.
  - `rail.rs::place_dashboard_in/refresh_dashboard_anchor`, `bar.rs::dashboard_anchors`, `ui/notes_card.rs::set_composing`. Commit `bb8c2db`; xác minh sửa quyền truy cập helper test trong `fef9935`.

## Bước 5 — Pure, vòng đời provider và chuẩn bị xác minh

- [x] **D5.1** — Pure ẩn Dashboard và đóng popup cùng ô Notes. Rời Pure khôi phục layout Canvas đã chọn. Cập nhật khi đổi Material, DPI, màn hình và fullscreen theo hành vi hiện có.
  - `ui/dashboard.rs::refresh_canvas/Surface::set_editing`, `rail.rs::apply_config/on_bar_hidden`, `widgets.rs::request_dashboard_refresh`. Commit `ea4754e`.
- [x] **D5.2** — Tổng hợp subscriber theo từng provider và bề mặt từ Canvas, popup và chip. Mỗi provider dùng một đường cập nhật. Đóng, đổi chip hoặc thu popup giải phóng subscriber tương ứng. Chỉ dừng cập nhật khi không còn subscriber cần dữ liệu. Viết test chip còn dùng khi popup đóng, popup cần phần vừa mở, Pure, fullscreen theo màn hình và tránh đăng ký trùng.
  - `widgets.rs::provider_subscribers/sync_sampler_activity`, `ui/dashboard.rs::Sections::provider_mask`, `rail.rs`, `bar.rs`. Commit `bb3b65a`.
- [x] **D5.3** — Chuẩn bị ca gallery cho Canvas và popup Zen Rail ở Dark/Light, Glass/Solid, với phần thu gọn và mở rộng. Tập hợp thay đổi và đối chiếu lại frozen spec, mirror, compatibility của Gallery Local và danh sách kiểm tra tay. Chờ cổng xác minh để chạy.
  - `ui/gallery.rs::draw_dashboard_gallery/offscreen_gallery_writes_dashboard_at_100_and_125_dpi`, `ui/dashboard.rs::Readings`. Commit `ff18706`.

## Quyết định còn mở

Các quyết định của Ken ngày 15/12/2026.

1. **ĐÃ CHỐT — Hình học (D1.1).** Mặc định 848 × 400 DIP, tối thiểu 640 × 320 DIP khi đủ chỗ. Cột Weather và dải System/Power khoảng 80 DIP ở đáy chiếm 62%, Notes 38%. Nếu vùng làm việc nhỏ hơn cỡ tối thiểu, kẹp kích thước theo vùng làm việc và giữ bố cục hai cột.
2. **ĐÃ CHỐT — Phạm vi bật thử (D3.1, D4.1).** Một lựa chọn Dashboard dùng chung. Khi bật, Canvas ghim Dashboard và Zen Rail mở popup Dashboard từ chip. Khi tắt, cả hai dùng giao diện hiện tại. Clock, Now Playing và Focus Timer tiếp tục là thẻ Canvas độc lập nếu đang bật. Canvas hiện tại vẫn là mặc định.
3. **ĐÃ CHỐT — Màn hình và preset (D3.2, D3.3).** Dashboard ghim lần đầu nằm trên màn hình chính. Lưu màn hình đích, offset và kích thước theo DIP. Khi mất màn hình đích, Dashboard tạm hiển thị trên màn hình chính. Vị trí đã lưu vẫn được dùng để quay về khi màn hình kết nối lại. Popup luôn theo chip. Preset cũ thiếu trường Dashboard giữ lựa chọn và vị trí Dashboard hiện tại khi Apply.

## Cổng xác minh và việc thử tay

Sau khi mọi mục D1.1–D5.3 được tick, đặt `CARGO_TARGET_DIR=D:\Margin\target-glass-verify` và chạy `cargo build --release --workspace`, `cargo test --release --workspace`, `cargo clippy --release --workspace --all-targets -- -D warnings` và gallery 100%/125% DPI. Ghi kết quả từng lệnh và sửa lỗi phát sinh. Cập nhật `NATIVE_UI_HANDOVER_REPORT.md` với triển khai, kiểm tra và điểm còn treo.

| Kiểm tra | Kết quả 15/12/2026 |
| --- | --- |
| `cargo build --release --workspace` | Đạt trong `D:/Margin/target-glass-verify`. |
| `cargo test --release --workspace` | Margin Core 377 đạt, 5 bỏ qua. Margin Guard 7 đạt. |
| `cargo clippy --release --workspace --all-targets -- -D warnings` | Đạt. |
| Gallery Dashboard 100% và 125% DPI | Test chạy riêng đạt. Đã xem [100%](target/ui-gallery/dashboard-100.png) và [125%](target/ui-gallery/dashboard-125.png). |
| GDI Static | Test chạy riêng đạt 1/1. |

Thử bằng một instance Margin. Kiểm tra Pure ẩn Dashboard và đóng popup. Thử chip mở đúng phần, đổi chip, Mở rộng, Esc và bấm ngoài. Dùng UniKey trong Notes ghim và Notes trong popup. Kiểm tra Topbar ở bốn cạnh, kéo và resize qua hai màn hình, rút/cắm lại màn hình đã lưu, vào và ra fullscreen, restart, rồi Apply preset cũ và mới.

## Handoff log

- **15/12/2026** — Đã tạo nhánh từ `glass-blur-all@b495647` trong worktree `D:/Margin-glass`, đọc tài liệu bắt buộc và ghi checklist từ kế hoạch 5 bước trong cuộc trao đổi cùng các bổ sung mới. Mục tiếp theo là D1.1. Còn treo hình học, phạm vi bật thử, màn hình đích và quy tắc Apply preset cũ. Chưa sửa mã và chưa chạy cổng xác minh.
- **15/12/2026** — Đã sửa nguồn nhánh và ghi ba quyết định của Ken. Tiếp theo D1.1, đồng bộ hình học vào spec. Hiện chưa có mục triển khai hoàn tất và chưa chạy xác minh.
- **15/12/2026** — Đã hoàn tất D1.1–D5.3, build, test, Clippy và xem gallery ở cả hai DPI. Tiếp theo là thử tay trên instance Margin theo danh sách trên. Các thao tác live và UniKey vẫn chờ xác nhận.
- **15/12/2026 (S8)** — Đã hoàn tất dọn legacy S8 trên nhánh `desktop-cleanup`: gỡ bỏ Desktop Themes (`desktop_themes.rs`, trang `Themes`, `Gallery Local`, rollback Apply Theme), công tắc `Pure`, và luồng widget rời độc lập (`NATIVE_WIDGETS`, worker thread `margin-widgets`, `LayoutMode` UI, `patch_widget_position_toml`/`save_widget_layout`). Giữ nguyên trình đọc migrate config legacy (ghi log `Ignoring removed config keys`), toàn bộ trang và renderer Wallpaper độc lập, và ba chế độ `Dashboard / Zen Rail / Off`. Sửa lỗi cắt ô `Zen Rail / Expanded` trong `ui-gallery` (tăng chiều cao hàng lên 904 DIP). Cổng release đạt: Clippy 0 cảnh báo, 366 core + 7 guard test đạt, gallery 100% và 125% DPI đạt.
