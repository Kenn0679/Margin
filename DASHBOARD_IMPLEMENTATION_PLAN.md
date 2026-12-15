# Margin — Checklist Canvas Dashboard

Nhánh `dashboard-canvas` trong `D:/Margin-glass`, từ `main@b495647`. Phần UI dựa trên kế hoạch 5 bước và mockup Dashboard trong cuộc trao đổi. Dashboard là preset để thử. Canvas hiện tại tiếp tục là mặc định.

## Cách tiếp tục

1. Đọc `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md`, `DESKTOP_THEME_IMPLEMENTATION_PLAN.md` và checklist này. Kiểm tra nhánh, worktree và diff trước khi sửa.
2. Làm lần lượt từng mục. Tick `[x]` khi xong và ghi ngay dưới mục file, hàm đã sửa và hash commit triển khai. Mục dở giữ `[ ]` và ghi `IN PROGRESS: đã làm gì, còn lại gì, lưu ý`. Nếu gặp quyết định còn mở cho mục đang làm, dừng và hỏi.
3. Mỗi thay đổi UI hoặc config đi cùng `.claude/DESIGN_FROZEN.md` ở trạng thái frozen và mirror `DESIGN.md` trong cùng commit. Bảo toàn thay đổi ngoài phạm vi và không push.
4. Viết unit test và chuẩn bị ca gallery theo từng bước. Chờ toàn bộ mục triển khai ở bước 1–5 được tick mới chạy build, test, Clippy hoặc ui-gallery. Cổng xác minh ở cuối file ghi kết quả sau khi chạy.

## Bước 1 — Chốt bố cục và hình học

- [ ] **D1.1** — Chốt một mặt Ink cho Canvas. Weather là điểm nhìn chính, Notes nằm ở cột phải, System và Power nằm ở dải dưới. Dùng chung viền ngoài, đường chia 1 px, typography Ink và đồ họa chấm cho dữ liệu. Chốt kích thước mặc định, kích thước tối thiểu, tỉ lệ cột và quy tắc reflow trước khi vẽ.
  - IN PROGRESS: Đã ghi bố cục đã bàn và đề xuất số liệu trong mục Quyết định còn mở. Còn lại: chốt kích thước, tỉ lệ và hành vi khi vùng làm việc dưới mức tối thiểu. Chưa sửa mã.
- [ ] **D1.2** — Tạo hàm layout thuần cho bounds, đường chia, vùng bấm và ô Notes. Dùng cùng phép tính cho các lần di chuyển, đổi cỡ và đổi DPI. Viết test cho kích thước tối thiểu, vùng làm việc nhỏ, phần bị tắt và bố cục mở rộng/thu gọn.

## Bước 2 — Tách nội dung khỏi khung và chọn surface

- [ ] **D2.1** — Tái sử dụng payload, painter nội dung và action hiện có của Weather, System, Power, Notes. Dashboard tự vẽ nền và đường chia; các thẻ widget rời giữ cách vẽ hiện có.
- [ ] **D2.2** — Dùng đường tạo surface native hiện có. Canvas Dashboard và popup Zen Rail dùng `CompositionWindow` khi Glass và `LayeredWindow` khi Solid. Kế thừa fallback và Windows Transparency effects theo spec Ink. Giữ clip, hit testing, z-order và đóng tài nguyên theo lifecycle của surface.
- [ ] **D2.3** — Dùng lại popup Win32 EDIT của Notes. Neo ô nhập vào vùng Notes trong tọa độ của cùng layout và cập nhật vị trí khi Dashboard/popup di chuyển, resize, đổi DPI hoặc chuyển màn hình. Đóng hoặc ẩn ô nhập khi Notes rời vùng hiển thị, mặt chứa đóng hoặc bước vào Edit Mode. Viết test routing và tính bounds cho cả Canvas và popup.

## Bước 3 — Preset Canvas, Edit Mode và Desktop Themes

- [ ] **D3.1** — Thêm lựa chọn Dashboard native để bật thử. Giữ mặc định hiện có và lưu riêng lựa chọn thử, vị trí cùng kích thước Dashboard. Giữ nguyên dữ liệu bố trí của từng widget rời.
- [ ] **D3.2** — Trong Edit Mode, di chuyển và resize Dashboard như một khối. Tái sử dụng snap 8 DIP, vùng làm việc và quy tắc tránh Dock/Topbar. Lưu ID hoặc tên màn hình theo quy ước đang dùng, cùng offset và kích thước theo DIP. Viết test DPI hỗn hợp, vùng làm việc thay đổi, màn hình tách/rút và khôi phục đặt chỗ đã lưu.
- [ ] **D3.3** — Định nghĩa phần Dashboard trong biểu diễn layout của `desktop-themes.json`. Preset cũ thiếu trường mới đọc được qua Serde default. Áp dụng qua transaction hiện có cho **Apply all** và **Widget layout only**. **Wallpaper only** giữ nguyên Dashboard, còn layout Apply giữ Pure/master switch. Ghi rõ quy tắc preset thiếu trường, monitor mất và stale draft. Viết test đọc preset cũ, round trip, cả ba phạm vi và thao tác lặp.

## Bước 4 — Nối dashboard với Zen Rail

- [ ] **D4.1** — Giữ chip, thứ tự và số liệu gọn của Zen Rail. Khi tính năng Dashboard được áp dụng theo phạm vi đã duyệt, bấm Weather/System/Power mở một popup dùng chung ở đúng phần tương ứng. Bấm chip khác chuyển phần trong cùng popup. **Mở rộng** hiện toàn bộ Dashboard, gồm Notes.
- [ ] **D4.2** — Đặt popup theo cạnh và màn hình của chip, clamp vào vùng làm việc và reflow khi thiếu chỗ. Bấm lại chip đang mở, Esc, bấm ngoài hoặc trigger biến mất sẽ đóng popup. Edit popup của Notes thuộc vùng tương tác bên trong và được thu hồi khi đóng. Viết unit test anchor bốn cạnh, nhiều màn hình, đổi chip và quy tắc đóng.

## Bước 5 — Pure, vòng đời provider và chuẩn bị xác minh

- [ ] **D5.1** — Pure ẩn Dashboard và đóng popup cùng ô Notes. Rời Pure khôi phục layout Canvas đã chọn. Cập nhật khi đổi Material, DPI, màn hình và fullscreen theo hành vi hiện có.
- [ ] **D5.2** — Tổng hợp subscriber theo từng provider và bề mặt từ Canvas, popup và chip. Mỗi provider dùng một đường cập nhật. Đóng, đổi chip hoặc thu popup giải phóng subscriber tương ứng. Chỉ dừng cập nhật khi không còn subscriber cần dữ liệu. Viết test chip còn dùng khi popup đóng, popup cần phần vừa mở, Pure, fullscreen theo màn hình và tránh đăng ký trùng.
- [ ] **D5.3** — Chuẩn bị ca gallery cho Canvas và popup Zen Rail ở Dark/Light, Glass/Solid, với phần thu gọn và mở rộng. Tập hợp thay đổi và đối chiếu lại frozen spec, mirror, compatibility của Gallery Local và danh sách kiểm tra tay. Chờ cổng xác minh để chạy.

## Quyết định còn mở

Các lựa chọn sau là đề xuất để duyệt trước khi viết mã.

1. **Hình học (D1.1).** Mặc định 848 × 400 DIP, tối thiểu 640 × 320 DIP khi đủ chỗ. Cột Weather và dải telemetry chiếm 62%, Notes 38%. Dải System/Power lấy khoảng 80 DIP ở đáy cột trái. Khi vùng làm việc nhỏ hơn cỡ tối thiểu, dùng bố cục một cột có cuộn nội bộ, với ô nhập Notes luôn ở trong vùng nhìn thấy.
2. **Phạm vi bật thử (D3.1, D4.1).** Đề xuất một lựa chọn Dashboard dùng chung cho cả hai chế độ. Canvas dùng layout ghim khi bật. Zen Rail dùng popup Dashboard khi bật và popup từng thẻ hiện có khi tính năng tắt. Dashboard chứa bốn widget đã chốt; Clock, Now Playing và Focus Timer tiếp tục là thẻ Canvas độc lập nếu đang bật.
3. **Màn hình và preset (D3.2, D3.3).** Đề xuất một Dashboard ghim, lần đầu nằm trên primary. Lưu màn hình đích, offset và kích thước theo DIP sau khi kéo hoặc resize. Khi màn hình mất, hiển thị tạm trên primary và giữ vị trí đã lưu để khôi phục khi màn hình trở lại. Popup luôn theo chip. Preset mới ghi rõ lựa chọn Dashboard và hình học; preset cũ thiếu trường giữ lựa chọn và hình học hiện tại khi Apply.

## Cổng xác minh và việc thử tay

Sau khi mọi mục D1.1–D5.3 được tick, đặt `CARGO_TARGET_DIR=D:\Margin\target-glass-verify` và chạy `cargo build --release --workspace`, `cargo test --release --workspace`, `cargo clippy --release --workspace --all-targets -- -D warnings` và gallery 100%/125% DPI. Ghi kết quả từng lệnh và sửa lỗi phát sinh. Cập nhật `NATIVE_UI_HANDOVER_REPORT.md` với triển khai, kiểm tra và điểm còn treo.

Dùng chính instance Margin của người dùng để thử tay. Pure ẩn Dashboard và đóng popup. Các chip mở đúng phần. Esc hoặc bấm ngoài đóng. UniKey hoạt động trong Notes ghim và Notes trong popup. Kiểm tra bốn cạnh Topbar, hai màn hình, fullscreen và restart. Giữ nguyên instance đang chạy khi thực hiện cổng xác minh.

## Handoff log

- **15/12/2026** — Đã tạo nhánh từ `main@b495647` trong worktree `D:/Margin-glass`, đọc tài liệu bắt buộc và ghi checklist từ kế hoạch 5 bước trong cuộc trao đổi cùng các bổ sung mới. Mục tiếp theo là D1.1. Còn treo hình học, phạm vi bật thử, màn hình đích và quy tắc Apply preset cũ. Chưa sửa mã và chưa chạy cổng xác minh.
