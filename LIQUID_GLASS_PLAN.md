# Liquid Glass tùy chọn

## Nhánh và cấu hình

- [x] Tạo nhánh feat/liquid-glass từ main và lưu kế hoạch trong một commit riêng.
- [ ] Appearance → Material → Glass cho phép chọn Frosted hoặc Liquid Glass. Dùng [appearance] glass_effect = "frosted" | "liquid". Frosted là Glass hiện tại và là mặc định cho cấu hình cũ. Chuyển qua Solid rồi về Glass sẽ khôi phục lựa chọn đã lưu.

## Mốc 1 — Island và Dock

- [ ] Dùng renderer D3D11 chung cho Island, Island Panel và Dock. Dùng wallpaper khi thực sự là nền. Với các cửa sổ nằm dưới kính, dùng Windows Graphics Capture theo từng cửa sổ, ghép theo thứ tự lớp và bỏ qua overlay của Margin trong cảnh nội bộ. Vẽ chữ và icon trên lớp riêng. Xác nhận Margin vẫn hiện khi chụp và chia sẻ màn hình.
- [ ] Bắt đầu yêu cầu capture bất đồng bộ khi con trỏ chạm vùng kích hoạt mép. Giữ thời gian chờ ở mép dùng chung và chỉ xử lý frame khi bề mặt bắt đầu hiện. Hiện Frosted ngay, rồi chuyển dần sang Liquid Glass sau frame nền hợp lệ. Chuyển tức thì nếu Windows tắt Animation effects. Độ trễ đến frame đầu ở p95 tăng tối đa một chu kỳ làm tươi so với Frosted.
- [ ] Khi Smart hide ẩn xong bề mặt, hủy yêu cầu, dừng capture và giải phóng texture. Chỉ giữ nguồn dùng chung khi có bề mặt hiện còn cần. Bỏ qua frame đến muộn sau khi ẩn hoặc đổi màn hình.
- [ ] Khi Transparency effects tắt, dừng capture và dùng nền đậm hiện tại. Khi khóa máy hoặc đổi phiên, đóng capture và giải phóng texture. Chỉ khởi động lại khi phiên hoạt động, bề mặt hiện và Transparency effects bật.
- [ ] Khi DXGI_ERROR_DEVICE_REMOVED hoặc DXGI_ERROR_DEVICE_RESET, về Frosted ngay, bỏ tài nguyên GPU và frame cũ, rồi tạo lại renderer bất đồng bộ. Chỉ trở lại Liquid Glass sau frame hợp lệ. Nếu lần tạo lại thất bại, giữ Frosted đến khi người dùng bật lại Liquid Glass hoặc cấu hình màn hình đổi. Kiểm tra cả phục hồi thành công và thất bại.
- [ ] Với video DRM trả nền đen hoặc cửa sổ elevated không capture được, dùng Frosted ở vùng lỗi nếu khoanh được. Bỏ cửa sổ đã thu nhỏ và frame cũ. Dùng Frosted nếu Windows yêu cầu viền capture hoặc nếu thiếu hay sai thứ tự lớp của menu/popup ứng dụng khác. Khi chưa khoanh được vùng lỗi, dùng Frosted cho cả bề mặt.
- [ ] Qua mọi gate của mốc 1 trên cả hai màn hình. Cập nhật hai bản đặc tả Ink và commit riêng trước khi bắt đầu mốc 2.

## Mốc 2 — Các bề mặt Glass còn lại

- [ ] Tích hợp Topbar, Dashboard, Zen Rail, tooltip, Dock menu, Dock Preview, System Tray drawer, Audio popover và Explorer preview. Kiểm tra riêng Dock Preview dùng Acrylic và thumbnail DWM. Giữ thumbnail trực tiếp và ô nhập Win32 trên lớp nội dung riêng.
- [ ] Qua mọi gate của mốc 2 trên cả hai màn hình. Cập nhật hai bản đặc tả Ink và commit riêng.

## Gate cho từng mốc

| Ngưỡng tăng so với Frosted | Mốc 1 | Mốc 2 |
|---|---:|---:|
| RAM đỉnh, tổng working set các tiến trình Margin | ≤ 50 MB | ≤ 50 MB |
| VRAM đỉnh | ≤ 64 MiB | ≤ 96 MiB |
| Tải GPU p95, desktop tĩnh | ≤ 1 điểm % | ≤ 2 điểm % |
| Tải GPU p95, nền chuyển động | ≤ 5 điểm % | ≤ 8 điểm % |

- [ ] Dùng Windows GPU counters để đo tải GPU và VRAM, PresentMon để đối chiếu thời điểm present và độ trễ hiện bề mặt. Mỗi lượt Frosted và Liquid Glass chạy ít nhất 60 giây sau khi ổn định, với cùng bố cục, độ phân giải và tần số quét. Lưu kết quả desktop tĩnh, video và cửa sổ di chuyển/chồng nhau. Ở mốc 2, đo thêm khi nhiều bề mặt hiện đồng thời trên hai màn hình.
- [ ] Chạy cargo clippy --release --workspace --all-targets -- -D warnings và cargo test --release --workspace. Xuất và xem gallery Dark/Light ở 100% và 125% DPI.
- [ ] Live test trên cả hai màn hình. Kiểm tra Smart hide, mép chung, fullscreen, đổi màn hình, khóa máy hoặc đổi phiên, Transparency effects, GPU reset, ảnh chụp và chia sẻ toàn màn hình. Xác nhận Frosted và Solid không giữ capture hoặc texture Liquid Glass.
- [ ] Cập nhật .claude/DESIGN_FROZEN.md và DESIGN.md trong cùng commit triển khai, theo hành vi đã qua gate.

## Xác minh cuối và merge

- [ ] Chạy lại Clippy, test workspace và cargo build --release --workspace. Mở bản release vừa build để kiểm tra bật/tắt Liquid Glass, Smart hide và fallback trên cả hai màn hình.
- [ ] Khi mọi gate đạt và bản release chạy ổn, merge vào main cục bộ, ưu tiên fast-forward. Nếu main đã đổi, tích hợp thay đổi đó rồi xác minh cuối lại. Dừng ở nhánh triển khai nếu còn lỗi hoặc vượt ngân sách. Không push.

Mọi quyết định về phạm vi và cấu hình đã được chốt.

## Nhật ký xác minh mốc 1

Đã đo sơ bộ renderer trên hai màn hình thật bằng Windows GPU counters. Mỗi chế độ có 61 mẫu trong hơn 61 giây. Nguồn là hai cửa sổ mẫu dựng bằng Win32. Bài nền chuyển động đổi hình ở khoảng 30 FPS. Các mức dưới đây là phần tăng của tiến trình thử Liquid Glass so với Frosted.

| Ca thử | RAM đỉnh | VRAM đỉnh | GPU p95 |
|---|---:|---:|---:|
| Nền tĩnh | +6,30 MB | +6,14 MiB | +0,00 điểm % |
| Nền chuyển động | +18,67 MB | +40,41 MiB | +0,41 điểm % |

Nhật ký và CSV nằm trong target/liquid-validation/m1-counters/. Kết quả này chỉ áp dụng cho cửa sổ mẫu. Phép đo video, độ trễ hiện bề mặt và kiểm tra chụp/chia sẻ với bản Margin đầy đủ còn thuộc gate mốc 1.

PresentMon 2.6.1 trả Access denied khi mở phiên ETW bằng tài khoản hiện tại. Phiên đo bằng Windows GPU counters vẫn thu dữ liệu được. Mốc 1 chưa qua đầy đủ gate. Phần triển khai vẫn ở nhánh feat/liquid-glass trong khi chờ hoàn tất kiểm chứng.

Kiểm tra release workspace đã qua 410 test, 5 test bị bỏ qua theo thiết lập sẵn. Fixture WGC chạy trên hai màn hình thật đã nhận frame và vẽ kính. Fixture cũng kiểm tra việc giải phóng tài nguyên khi ẩn/đổi phiên, tạo lại renderer sau lỗi DXGI giả lập và tiếp tục hiển thị Frosted nếu lần tạo lại thất bại. Gallery Settings đã được xem ở 100% và 125% DPI.

Bản dựng release và Clippy release với -D warnings đã qua. Bản dựng nằm trong target/liquid-validation/release/. Bản Margin chạy thường ngày dùng executable ở thư mục target/release/ riêng.
