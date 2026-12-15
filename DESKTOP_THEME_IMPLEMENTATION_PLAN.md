# Margin — Checklist triển khai Desktop Themes

**Trạng thái 14/12/2026:** Đã rà soát kho mã tại `main@d3f1690`. Phạm vi Pure đã chốt trong tài liệu, đang chờ duyệt triển khai. Làm việc trong `D:/Margin`.

## Cách tiếp tục từ phiên bất kỳ

1. Đọc mục **Bàn giao** cuối file. Kiểm tra `git status --short --branch` và `git log -8 --oneline`. Bảo toàn thay đổi đã có.
2. Đọc `AGENTS.md`, `CLAUDE.md`, [spec Ink](.claude/DESIGN_FROZEN.md) và [hiện trạng kho mã](MARGIN_CURRENT_CONTEXT.md). Đối chiếu tài liệu với mã nguồn. [MIGRATION_PLAN.md](MIGRATION_PLAN.md) là hồ sơ migration N12–N17.
3. Chỉ làm mốc hiện đang được duyệt. Khi kết thúc phiên, cập nhật checklist và **Bàn giao** với commit hoặc diff, kết quả kiểm tra, việc còn mở và mục tiếp theo. Đánh dấu `[x]` khi có bằng chứng hoàn thành.

Giữ wallpaper làm chủ thể. Dùng lại Settings native, Ink, config, provider và renderer hiện tại. Mọi mốc dùng chung [cổng xác minh](#xác-minh-và-bàn-giao-khi-ship).

## Mốc 1 — Pure

**Quyết định:** Pure là tên của một preset trong Settings. Khi nhìn từ mã và cấu hình, Pure dùng đúng một toggle hiện có, `[widgets].enabled`. Khi tắt master switch, Pure ẩn **Canvas, Zen Rail và Audio Visualizer**. Bật lại master switch để rời Pure và khôi phục các widget đã bật theo layout cũ. Wallpaper, Dock, Topbar và cấu hình từng widget được giữ nguyên.

**Giá trị mới:** Người dùng có một mục được đặt tên để chọn desktop chỉ tập trung vào wallpaper. Đây là preset đầu tiên có thể demo. Trạng thái hiển thị lấy từ cùng master switch, kể cả khi người dùng đổi qua đường Settings đã có.

- [x] **M1.1** — Thay công tắc cũ bằng Pure trong Settings native, đọc và ghi trạng thái đảo qua master switch hiện có. Không thêm key, snapshot, migration hay cơ chế khôi phục riêng.
  - `settings.rs` (`ctl_state`, `pure_edit`, `click_edit`, `layout_with_sections` và phần vẽ toggle), `.claude/DESIGN_FROZEN.md`, `DESIGN.md`. Commit `8a724f7`.
- [x] **M1.2** — Viết unit test cho ánh xạ Pure ⇄ `widgets.enabled` (bật, tắt, lặp cùng trạng thái), và dùng action Settings trong test patch hiện có để kiểm tra comment cùng các section khác. Chờ cổng xác minh chung để chạy.
  - `settings.rs` (`pure_state_and_edits_invert_widgets_enabled`), `config.rs` (`widgets_enabled_patch_preserves_comments_and_creates_missing_section`). Commit `8a724f7`.
- [ ] **M1.3** — Live check bổ sung: Alt+E khi đang Pure (xác minh Edit Mode xử lý thế nào khi master switch tắt, hiện chưa kiểm); popup Zen Rail đang mở lúc bật Pure phải đóng; timer/provider của System, Batteries, Weather và visualizer dừng thật (`sync_sampler_activity`); Now Playing và Island vẫn hoạt động.
  - IN PROGRESS: Đã đọc `edit_mode::set`, `rail::apply_config`, `widgets::sync_sampler_activity` và `visualizer::refresh`. Với binary trước Pure, watcher đưa active mask của Canvas từ `0b1001111` về `0b0000` khi tắt `[widgets].enabled`; gửi thông điệp Alt+E đến cửa sổ hotkey của Margin không mở Edit Widgets. Đã khôi phục config gốc theo từng byte. Còn lại: kiểm tra qua công tắc Pure, gồm popup Zen Rail, hoạt động thực tế của sampler/capture và luồng Now Playing của Island. Cần binary có Pure.
- [ ] **M1.4** — Demo trên wallpaper hiện tại hoặc Neon Harbor local. Bật Pure, xác nhận cả ba bề mặt bị ẩn theo chế độ tương ứng. Tắt Pure, xác nhận các widget đã bật quay lại đúng vị trí, kích thước và layout trước đó. Kiểm tra trạng thái Pure sau khi đổi `[widgets].enabled` qua config và khi mở lại Settings sau restart.

## Mốc 2 — Apply theo phạm vi

**Điều kiện:** Mốc 1 hoàn thành. Duyệt riêng phạm vi áp dụng trước khi code.

**Định nghĩa phạm vi (đề xuất, chờ duyệt):**
- **Layout** gồm: enable từng widget, vị trí, kích thước, chọn Canvas/Zen Rail. **Không gồm master switch**, nên "Widget layout only" không thể tắt hết widget của người dùng. Pure vẫn là mốc 1 độc lập.
- **Vị trí widget** lưu theo tên màn hình. Preset built-in không viết cứng vị trí theo máy: chỉ áp lên màn hình chính, dùng vị trí tương đối theo vùng làm việc, và bỏ qua mục không phân giải được.
- **Đường ghi:** hiện chưa có hàm nào ghi cùng lúc `[wallpaper]` và `[widgets]`. `save_wallpaper` dùng draft/expected, `save_widget_layout` ghi trực tiếp một vị trí. Mốc 2 thêm **một hàm apply mới** dưới `config_io_lock`, kiểm tra candidate trước, patch các trường trong phạm vi, ghi nguyên tử một lần, dùng watcher hiện có. Nếu wallpaper mở lỗi bất đồng bộ sau commit thì chỉ rollback khi config vẫn khớp bản vừa áp dụng.

- [ ] Dùng một preset demo gồm hai phần từ kiểu cấu hình hiện có, một wallpaper được hỗ trợ và layout từ các widget hiện tại. Cung cấp ba lựa chọn trong Settings: **Apply all**, **Wallpaper only**, **Widget layout only**. Dùng layout và wallpaper hiện có để demo, không cần schema Local, kiểu widget mới hay shader mới.
- [ ] Áp dụng đúng các trường theo lựa chọn. Wallpaper giữ phạm vi display đã chọn. Layout giữ phạm vi widget, vị trí và kích thước được preset mô tả. Kiểm tra asset và config trước khi ghi. Dùng đường patch có khóa, ghi nguyên tử và watcher hiện tại. Từ chối draft cũ để tránh ghi đè chỉnh sửa mới.
- [ ] Demo lần lượt cả ba lựa chọn với một wallpaper và một layout đang khác preset. Xác nhận lựa chọn một phần giữ phần còn lại, thao tác lặp lại ổn định và asset bị thiếu hoặc draft cũ giữ config trước đó. Phần code dự kiến ở `config.rs` và `settings.rs`.

## Mốc 3 — Gallery Local

**Điều kiện:** Mốc 2 hoàn thành. Duyệt riêng cách lưu preset và phạm vi Gallery trước khi code.

**Khuyến nghị lưu trữ (chờ duyệt):** `MarginConfig` dùng `deny_unknown_fields`, nên bản Margin cũ từ chối key lạ. Lưu preset Local ở file riêng trong thư mục dữ liệu của Margin, không ghi vào `config.toml`. Quay lại binary cũ khi đó chỉ không thấy Gallery, config vẫn đọc được.

- [ ] Thêm Gallery Local trong Settings native. Cho phép lưu desktop hiện tại thành preset có tên, liệt kê preset đã lưu, chọn và áp dụng lại qua các lựa chọn của mốc 2. Dùng thumbnail tĩnh từ đường preview hiện có khi có dữ liệu.
- [ ] Dùng biểu diễn khai báo có phiên bản tối thiểu, tái sử dụng kiểu wallpaper và layout đã có. Lưu tham chiếu asset local. Báo asset bị mất và giữ config hiện tại khi không áp dụng được. Gallery chỉ phục vụ theme trên máy. Import/export gói, Discover và tải catalog nằm trong backlog.
- [ ] Demo lưu khi đang dùng preset A, đổi sang cấu hình B, mở lại Settings và áp dụng A từ Gallery. Kiểm tra lưu qua lần khởi động lại, trường hợp đường dẫn bị mất và thao tác áp dụng theo từng phạm vi. Phần code dự kiến ở `settings.rs`, lớp lưu preset Local và đường apply của mốc 2.

## Xác minh và bàn giao khi ship

- Chạy release build, workspace tests và Clippy với `-D warnings`. Dùng `target/verify` nếu exe đang chạy khóa `target/release`. Kiểm tra gallery 100%/125% cho UI thay đổi và demo theo tiêu chí của mốc.
- Cập nhật frozen spec, `DESIGN.md` và handover theo thay đổi thực tế. Ghi test live chưa chạy và kết quả từng lệnh. Điểm tiếp tục nằm trong mục Bàn giao.
- **GDI Static — theo dõi riêng.** Lệnh tái hiện trên phiên Windows tương tác là `cargo test --release -p margin-core wallpaper::tests::static_wallpaper_paints_the_bitmap_with_gdi -- --exact`. Dùng target riêng nếu cần. Ghi kết quả tách khỏi xác minh tương tác Pure. Khi suite đỏ, ghi rõ số test và test nào fail. Điều tra lỗi trước khi thay đổi đường vẽ Static. Giá trị đo (235, 16085011) tương ứng `0x0000EB` và `0xF57013`: màu lệch phi tuyến, không phải hoán đổi kênh RGB/BGR, nghi do quản lý màu hoặc resample của DC tương thích màn hình (chưa kiểm chứng). Việc cần làm: so một wallpaper online đã cache với ảnh gốc trên màn hình. Nếu màu lệch thì đây là bug sản phẩm, nếu không thì test mong manh cần sửa. Không chặn Pure.

## Quyết định còn mở

- [x] **Pure so với master switch trong Settings.** Ken chốt phương án B ngày 15/12/2026. Pure thay công tắc cũ ở đúng vị trí. Nhãn **Pure**, mô tả “Hide Canvas widgets, Zen Rail, and the Audio Visualizer.”, trạng thái **On / Off**. **On** tương ứng `[widgets].enabled = false`.
- [ ] Mốc 2: duyệt định nghĩa layout (không gồm master switch) và quy tắc vị trí widget nêu ở trên.
- [ ] Mốc 3: duyệt vị trí lưu preset (khuyến nghị file riêng, ngoài `config.toml`).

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
- **Việc kế tiếp:** Kiểm tra live **M1.3**, sau đó demo **M1.4** trước khi đưa Mốc 2 ra duyệt. Xem Handoff log.

## Handoff log

- **15/12/2026** — Đã xong: đọc tài liệu và xác định mục đầu tiên của Mốc 1. Mục tiếp theo: nối Pure vào master switch trong Settings native. Còn treo: chờ Ken chọn giữ hay thay công tắc cũ và chốt câu chữ UI. Chưa bắt đầu sửa mã hoặc chạy xác minh.
- **15/12/2026** — Đã xong: M1.1 và M1.2 (`8a724f7`), chốt phương án B và đồng bộ frozen spec. Mục tiếp theo: kiểm tra live M1.3 rồi demo M1.4. Còn treo: cần binary có Pure cho hai mục này, trong khi lệnh build bị hoãn đến khi cả ba mốc được tick. Unit test đã viết và đang chờ chạy cùng cổng xác minh chung.
- **15/12/2026** — Đã xác minh một phần M1.3 trên binary sẵn có: watcher tắt các widget Canvas khi master switch tắt và thông điệp Alt+E không mở Edit Widgets. Chưa tick thêm mục nào. Mục tiếp theo: hoàn tất M1.3 trên binary có Pure. Còn treo: cần binary mới cho M1.3–M1.4, chưa được chạy build theo cổng xác minh. Đã khôi phục config gốc.
