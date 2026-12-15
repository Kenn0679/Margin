# Margin — Checklist triển khai Desktop Themes

**Trạng thái 14/12/2026:** Đã rà soát kho mã tại `main@d3f1690`. Phạm vi Pure đã chốt trong tài liệu, đang chờ duyệt triển khai. Làm việc trong `D:/Margin`.

## Cách tiếp tục từ phiên bất kỳ

1. Đọc mục **Bàn giao** cuối file. Kiểm tra `git status --short --branch` và `git log -8 --oneline`. Bảo toàn thay đổi đã có.
2. Đọc `AGENTS.md`, `CLAUDE.md`, [spec Ink](.claude/DESIGN_FROZEN.md) và [hiện trạng kho mã](MARGIN_CURRENT_CONTEXT.md). Đối chiếu tài liệu với mã nguồn. [MIGRATION_PLAN.md](MIGRATION_PLAN.md) là hồ sơ migration N12–N17.
3. Triển khai tuần tự theo mốc. Khi kết thúc phiên, cập nhật checklist và **Bàn giao** với commit hoặc diff, kết quả kiểm tra, việc còn mở và mục tiếp theo. Đánh dấu `[x]` khi có bằng chứng hoàn thành. Theo chỉ đạo ngày 15/12/2026, hoàn tất phần triển khai của cả ba mốc trước build đầu tiên. Các mục live/demo cần binary mới nằm trong cổng xác minh và vẫn để `[ ]` cho đến khi chạy.

Giữ wallpaper làm chủ thể. Dùng lại Settings native, Ink, config, provider và renderer hiện tại. Mọi mốc dùng chung [cổng xác minh](#xác-minh-và-bàn-giao-khi-ship).

## Mốc 1 — Pure

**Quyết định:** Pure là tên của một preset trong Settings. Khi nhìn từ mã và cấu hình, Pure dùng đúng một toggle hiện có, `[widgets].enabled`. Khi tắt master switch, Pure ẩn **Canvas, Zen Rail và Audio Visualizer**. Bật lại master switch để rời Pure và khôi phục các widget đã bật theo layout cũ. Wallpaper, Dock, Topbar và cấu hình từng widget được giữ nguyên.

**Giá trị mới:** Người dùng có một mục được đặt tên để chọn desktop chỉ tập trung vào wallpaper. Đây là preset đầu tiên có thể demo. Trạng thái hiển thị lấy từ cùng master switch, kể cả khi người dùng đổi qua đường Settings đã có.

- [x] **M1.1** — Thay công tắc cũ bằng Pure trong Settings native, đọc và ghi trạng thái đảo qua master switch hiện có. Không thêm key, snapshot, migration hay cơ chế khôi phục riêng.
  - `settings.rs` (`ctl_state`, `pure_edit`, `click_edit`, `layout_with_sections` và phần vẽ toggle), `.claude/DESIGN_FROZEN.md`, `DESIGN.md`. Commit `8a724f7`.
- [x] **M1.2** — Viết unit test cho ánh xạ Pure ⇄ `widgets.enabled` (bật, tắt, lặp cùng trạng thái), và dùng action Settings trong test patch hiện có để kiểm tra comment cùng các section khác. Chờ cổng xác minh chung để chạy.
  - `settings.rs` (`pure_state_and_edits_invert_widgets_enabled`), `config.rs` (`widgets_enabled_patch_preserves_comments_and_creates_missing_section`). Commit `8a724f7`.

## Mốc 2 — Apply theo phạm vi

**Điều kiện:** Hoàn thành phần triển khai Mốc 1. Phạm vi áp dụng dùng mặc định được đề xuất.

**Định nghĩa phạm vi:**
- **Layout** gồm: enable từng widget, vị trí, kích thước, chọn Canvas/Zen Rail. **Không gồm master switch**, nên "Widget layout only" không thể tắt hết widget của người dùng. Pure vẫn là mốc 1 độc lập.
- **Vị trí widget** lưu theo tên màn hình. Preset built-in không viết cứng vị trí theo máy: chỉ áp lên màn hình chính, dùng vị trí tương đối theo vùng làm việc, và bỏ qua mục không phân giải được.
- **Đường ghi:** hiện chưa có hàm nào ghi cùng lúc `[wallpaper]` và `[widgets]`. `save_wallpaper` dùng draft/expected, `save_widget_layout` ghi trực tiếp một vị trí. Mốc 2 thêm **một hàm apply mới** dưới `config_io_lock`, kiểm tra candidate trước, patch các trường trong phạm vi, ghi nguyên tử một lần, dùng watcher hiện có. Nếu wallpaper mở lỗi bất đồng bộ sau commit thì chỉ rollback khi config vẫn khớp bản vừa áp dụng.

- [x] **M2.1** — Thêm Themes và preset Topographic với **Apply all**, **Wallpaper only**, **Widget layout only**.
  - `desktop_themes.rs` (`Preset::topographic`), `settings.rs` (`layout_with_sections`, `apply_theme_preset`), spec và mirror. Commit `b81a85d`.
- [x] **M2.2** — Áp dụng theo display và layout đã chọn. Kiểm tra asset và config, patch có khóa và ghi nguyên tử, giữ watcher. Từ chối draft cũ và rollback lỗi khởi động wallpaper khi file còn khớp. Viết test patch theo phạm vi.
  - `config.rs` (`patch_desktop_theme`, `apply_desktop_theme`, `desktop_theme_wallpaper_finished`), `wallpaper.rs` (`Worker::start`, `run`), `desktop_themes.rs` (`apply`). Commit `b81a85d`.

## Mốc 3 — Gallery Local

**Điều kiện:** Hoàn thành phần triển khai Mốc 2. Cách lưu preset dùng mặc định được đề xuất.

**Lưu trữ:** `MarginConfig` dùng `deny_unknown_fields`. Preset Local lưu ở file riêng trong thư mục dữ liệu của Margin để bản cũ vẫn đọc được `config.toml`.

- [x] **M3.1** — Thêm Gallery Local trong Settings native, lưu desktop qua popup Win32 EDIT, liệt kê và chọn preset, preview tĩnh và dùng chung ba phạm vi Apply.
  - `settings.rs` (`open_theme_gallery`, `choose_theme_preset`, `prompt_theme_name`, `save_theme_name`, `update_theme_preview`), `ui/gallery.rs` (`draw_settings_gallery`), spec và mirror. Commit `84ed016`, sửa ID control tại `8354fe6`.
- [x] **M3.2** — Lưu preset khai báo phiên bản 1 ở `desktop-themes.json`, dùng kiểu wallpaper/layout hiện có và tham chiếu asset. Asset video mất giữ nguyên config. Viết test lưu/đọc, version và asset mất.
  - `desktop_themes.rs` (`PresetFile`, `load_file`, `save_file`, `apply` và các test). Commit `84ed016`.

## Xác minh và bàn giao khi ship

- [x] **M1.3** — Live check xác nhận Alt+E bị chặn khi Pure bật, popup Zen Rail đang mở đóng lại, Visualizer ẩn dù vẫn có âm thanh, và Island giữ phiên media đang Paused. Probe tạm xác nhận bộ hẹn giờ của System, Batteries, Weather bị hủy và Batteries bỏ đăng ký thông báo.
  - `edit_mode::set`, `rail::apply_config`, `visualizer::refresh`, `sync_sampler_activity` và các worker. Binary release và probe từ `8354fe6`.
- [x] **M1.4** — Demo trên nền Windows của profile thử. Canvas Clock và Zen Rail ẩn khi bật Pure. Visualizer ẩn khi âm thanh vẫn phát và hiện trở lại khi tắt Pure. Canvas Clock quay lại với config layout cũ. Pure hiển thị đúng sau khi đổi master switch qua file và restart.
  - Settings native và log `widgets::apply_config`, binary đã xác minh tại `8354fe6`.
- [x] **M2.3** — Demo cả ba phạm vi từ cấu hình khác preset Topographic. Giữ phần ngoài phạm vi, lặp Apply all ổn định từng byte. All displays ghi cho cả hai màn hình thử. Test patch từ chối draft cũ, kiểm tra live asset thiếu giữ config.
  - `settings.rs` và `config.rs` (`desktop_theme_scopes_keep_unrelated_config_and_reject_stale_inputs`), binary đã xác minh tại `8354fe6`.
- [x] **M3.3** — Lưu A qua Win32 EDIT, đổi sang B, restart, chọn A lại và khôi phục theo cả ba phạm vi. Asset video mất báo lỗi và giữ config từng byte.
  - `settings.rs` và `desktop_themes.rs`, binary đã xác minh tại `8354fe6`.
- Chạy release build, workspace tests và Clippy với `-D warnings`. Dùng `target/verify` nếu exe đang chạy khóa `target/release`. Kiểm tra gallery 100%/125% cho UI thay đổi và demo theo tiêu chí của mốc.
- **Kết quả 15/12/2026:** release build và Clippy workspace, all targets đạt. Suite release đạt 358 test core và 7 test guard, 5 test core được đánh dấu bỏ qua. Đã tạo và xem `target/ui-gallery/settings-100.png` và `settings-125.png`. GDI Static chạy riêng đạt 1/1 lần này.
- Cập nhật frozen spec, `DESIGN.md` và handover theo thay đổi thực tế. Ghi test live chưa chạy và kết quả từng lệnh. Điểm tiếp tục nằm trong mục Bàn giao.
- **GDI Static — theo dõi riêng.** Lệnh tái hiện trên phiên Windows tương tác là `cargo test --release -p margin-core wallpaper::tests::static_wallpaper_paints_the_bitmap_with_gdi -- --exact`. Dùng target riêng nếu cần. Ghi kết quả tách khỏi xác minh tương tác Pure. Khi suite đỏ, ghi rõ số test và test nào fail. Điều tra lỗi trước khi thay đổi đường vẽ Static. Giá trị đo (235, 16085011) tương ứng `0x0000EB` và `0xF57013`: màu lệch phi tuyến, không phải hoán đổi kênh RGB/BGR, nghi do quản lý màu hoặc resample của DC tương thích màn hình (chưa kiểm chứng). Việc cần làm: so một wallpaper online đã cache với ảnh gốc trên màn hình. Nếu màu lệch thì đây là bug sản phẩm, nếu không thì test mong manh cần sửa. Không chặn Pure.

## Quyết định còn mở

- [x] **Pure so với master switch trong Settings.** Ken chốt phương án B ngày 15/12/2026. Pure thay công tắc cũ ở đúng vị trí. Nhãn **Pure**, mô tả “Hide Canvas widgets, Zen Rail, and the Audio Visualizer.”, trạng thái **On / Off**. **On** tương ứng `[widgets].enabled = false`.
- [x] Mốc 2: dùng phạm vi đề xuất theo chỉ đạo ngày 15/12/2026. Layout giữ master switch. Vị trí built-in tính theo vùng làm việc của màn hình chính, bỏ qua khi không phân giải được.
- [x] Mốc 3: dùng file riêng ngoài `config.toml` theo mặc định đã đề xuất.

## Vệ sinh repo

- [ ] Commit riêng phần tài liệu (checklist, handover, migration, hiện trạng) trước khi code Pure, để diff Pure sạch. Không commit nếu Ken chưa yêu cầu. `main` đang đi trước `origin/main` 4 commit, chưa push.
- [ ] Cập nhật hoặc đánh dấu lỗi thời `MARGIN_CURRENT_CONTEXT.md` ở các chỗ lệch cũ đã sửa trong handover: Dock đa màn hình/đa cạnh/smart-hide, click và Ctrl+Click, tab chữ so với icon.

## Backlog

- **Widget (C):** Bare và biến thể Ink, chỉnh widget trong Edit Mode, nhiều instance nếu có nhu cầu. Duyệt thiết kế Bare trước khi thay đổi spec.
- **Bố cục và asset:** Bố cục theo tỉ lệ, safe zones, nhập ảnh tĩnh trực tiếp, import/export gói và Discover. Duyệt phạm vi, asset và quyền phân phối theo từng nhánh.
- **Bộ sưu tập (F):** Ink Eclipse và Ink Originals, rồi các bộ wallpaper khác khi có asset phù hợp.
- **Catalog (G):** Calendar, Todo, Agenda và các widget ứng viên, dùng chung provider đang có.
- **Đo hiệu năng trước shader hoặc widget mới.** Dùng `scripts/measure-wallpaper.ps1 -NoSwitch` và `scripts/measure.ps1` cho CPU, memory, GPU/VRAM và handles. So sánh cùng máy và kịch bản. Pure có thể triển khai trước bài đo này.

## Bàn giao

- **Đã xong:** Rà kho mã, tìm thấy Neon Harbor trong config local, rút lộ trình về ba mốc có demo riêng. Pure dùng master switch hiện tại và có thể thoát bằng thao tác bật lại widget.
- **Đã xác minh:** Tại `main@d3f1690`, release build và Clippy đạt. Suite core có 351 đạt, 5 bỏ qua và 1 lỗi GDI Static. Guard đạt 7/7. Đã tái hiện lỗi GDI khi chạy riêng trên máy Windows, cùng session 1 với Explorer và UserInteractive=True. Kết quả pixel là (235, 16085011), mong đợi (255, 16711680). Chưa xác định nguyên nhân.
- **Đánh giá lần 2 (14/12/2026):** đã đưa các phát hiện vào Mốc 1–3, mục Quyết định còn mở và Vệ sinh repo. Chưa build hay test, chỉ sửa tài liệu. `src-tauri/src/dock.rs` đang có thay đổi chưa commit ngoài phạm vi Desktop Themes, giữ nguyên.
- **Việc kế tiếp:** Cả ba mốc và cổng xác minh đã hoàn thành. Xem [handover](NATIVE_UI_HANDOVER_REPORT.md#desktop-themes-2026-12-15) để thử UniKey, wallpaper cá nhân và chuyển fullscreen trên máy dùng thực tế.

## Handoff log

- **15/12/2026** — Đã xong: đọc tài liệu và xác định mục đầu tiên của Mốc 1. Mục tiếp theo: nối Pure vào master switch trong Settings native. Còn treo: chờ Ken chọn giữ hay thay công tắc cũ và chốt câu chữ UI. Chưa bắt đầu sửa mã hoặc chạy xác minh.
- **15/12/2026** — Đã xong: M1.1 và M1.2 (`8a724f7`), chốt phương án B và đồng bộ frozen spec. Mục tiếp theo: kiểm tra live M1.3 rồi demo M1.4. Còn treo: cần binary có Pure cho hai mục này, trong khi lệnh build bị hoãn đến khi cả ba mốc được tick. Unit test đã viết và đang chờ chạy cùng cổng xác minh chung.
- **15/12/2026** — Đã xác minh một phần M1.3 trên binary sẵn có: watcher tắt các widget Canvas khi master switch tắt và thông điệp Alt+E không mở Edit Widgets. Chưa tick thêm mục nào. Mục tiếp theo: hoàn tất M1.3 trên binary có Pure. Còn treo: cần binary mới cho M1.3–M1.4, chưa được chạy build theo cổng xác minh. Đã khôi phục config gốc.
- **15/12/2026** — Đã xong M2.1–M2.2 (`b81a85d`), M3.1–M3.2 (`84ed016`, `8354fe6)) và cổng xác minh M1.3–M1.4, M2.3, M3.3. Tiếp theo: thử UniKey, wallpaper cá nhân và chuyển fullscreen trong phiên dùng thực tế. Chưa cưỡng bức lỗi renderer sau commit. GDI Static đã chạy riêng và đạt trong phiên này.
