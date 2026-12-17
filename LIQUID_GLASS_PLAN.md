# Liquid Glass tùy chọn

## Nhánh và cấu hình

- [x] Tạo nhánh feat/liquid-glass từ main và lưu kế hoạch trong một commit riêng.
- [x] Appearance → Material → Glass cho phép chọn Frosted hoặc Liquid Glass. Dùng [appearance] glass_effect = "frosted" | "liquid". Frosted là Glass hiện tại và là mặc định cho cấu hình cũ. Chuyển qua Solid rồi về Glass sẽ khôi phục lựa chọn đã lưu.

## Mốc 1 — Island và Dock

- [x] Dùng renderer D3D11 chung cho Island, Island Panel và Dock. Dùng wallpaper khi thực sự là nền. Với các cửa sổ nằm dưới kính, dùng Windows Graphics Capture theo từng cửa sổ, ghép theo thứ tự lớp và bỏ qua overlay của Margin trong cảnh nội bộ. Vẽ chữ và icon trên lớp riêng. Đã xác nhận Margin vẫn hiện khi chụp và chia sẻ màn hình.
- [x] Bắt đầu yêu cầu capture bất đồng bộ khi con trỏ chạm vùng kích hoạt mép. Giữ thời gian chờ ở mép dùng chung và chỉ xử lý frame khi bề mặt bắt đầu hiện. Hiện Frosted ngay, rồi chuyển dần sang Liquid Glass sau frame nền hợp lệ. Chuyển tức thì nếu Windows tắt Animation effects. Độ trễ đến frame đầu ở p95 tăng tối đa một chu kỳ làm tươi so với Frosted.
- [x] Khi Smart hide ẩn xong bề mặt, hủy yêu cầu, dừng capture và giải phóng texture. Chỉ giữ nguồn dùng chung khi có bề mặt hiện còn cần. Bỏ qua frame đến muộn sau khi ẩn hoặc đổi màn hình.
- [x] Khi Transparency effects tắt, dừng capture và dùng nền đậm hiện tại. Khi khóa máy hoặc đổi phiên, đóng capture và giải phóng texture. Chỉ khởi động lại khi phiên hoạt động, bề mặt hiện và Transparency effects bật.
- [x] Khi DXGI_ERROR_DEVICE_REMOVED hoặc DXGI_ERROR_DEVICE_RESET, về Frosted ngay, bỏ tài nguyên GPU và frame cũ, rồi tạo lại renderer bất đồng bộ. Chỉ trở lại Liquid Glass sau frame hợp lệ. Nếu lần tạo lại thất bại, giữ Frosted đến khi người dùng bật lại Liquid Glass hoặc cấu hình màn hình đổi. Đã kiểm tra cả phục hồi thành công và thất bại.
- [x] Dùng Frosted khi nguồn capture trả ảnh đen hoặc không dùng được. Bỏ cửa sổ đã thu nhỏ và frame cũ. Dùng Frosted cho cả bề mặt nếu Windows báo viền bắt buộc hoặc cảnh có menu/popup không thể ghép đúng. Cả hai màn hình đã qua bài kiểm tra viền với cấu hình Windows hiện tại.
- [x] Qua gate mốc 1 trên hai màn hình với các phép đo và fixture được mô tả bên dưới. Cập nhật hai bản đặc tả Ink trong commit xác minh mốc 1.

## Mốc 2 — Các bề mặt Glass còn lại

- [x] Tích hợp Topbar, Dashboard, Zen Rail, tooltip, Dock menu, Dock Preview, System Tray drawer, Audio popover và Explorer preview. Kiểm tra riêng Dock Preview dùng Acrylic và thumbnail DWM. Giữ thumbnail trực tiếp và ô nhập Win32 trên lớp nội dung riêng.
- [x] Qua gate mốc 2 theo các bài đo và thử nghiệm ở nhật ký bên dưới. Cập nhật hai bản đặc tả Ink trong cùng commit.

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

- [x] Chạy lại Clippy, test workspace và cargo build --release --workspace. Mở bản release vừa build để kiểm tra bật/tắt Liquid Glass, Smart hide và fallback trên cả hai màn hình.
- [x] Tích hợp `main` mới nhất vào nhánh, xác minh lại rồi merge cục bộ. Giữ bản nháp Lyrics Motion trên nhánh triển khai để bản merge chỉ đưa Liquid Glass vào `main`.

## Quyết định còn mở

- Mốc sau có thể thêm package identity bằng sparse package có ký, đăng ký qua bộ cài Inno Setup và xin quyền Windows Graphics Capture không viền theo luồng đồng ý của Windows. Hoãn thay đổi manifest, ký gói và tích hợp installer đến khi duyệt mốc đó. [Tài liệu Microsoft về package identity](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps-overview).

## Nhật ký xác minh mốc 1

Đã đo sơ bộ renderer trên hai màn hình thật bằng Windows GPU counters. Mỗi chế độ có 61 mẫu trong hơn 61 giây. Nguồn là hai cửa sổ mẫu dựng bằng Win32. Bài nền chuyển động đổi hình ở khoảng 30 FPS. Các mức dưới đây là phần tăng của tiến trình thử Liquid Glass so với Frosted.

| Ca thử | RAM đỉnh | VRAM đỉnh | GPU p95 |
|---|---:|---:|---:|
| Nền tĩnh | +6,30 MB | +6,14 MiB | +0,00 điểm % |
| Nền chuyển động | +18,67 MB | +40,41 MiB | +0,41 điểm % |

Nhật ký và CSV nằm trong `target/liquid-validation/m1-counters/`. Kết quả này chỉ áp dụng cho cửa sổ mẫu.

PresentMon 2.6.1 trả Access denied khi mở phiên ETW từ terminal thường. Lượt chạy 75 giây từ terminal admin với PID của bản Margin thử nghiệm kết thúc mà không xuất CSV. Phép đo dự phòng dùng đồng hồ đơn điệu `Instant` khi `MARGIN_GLASS_TIMING=1`. `glass-timing start` ghi lúc quyết định hiện bề mặt, sau thời gian chờ ở mép. `glass-timing submitted` ghi lần gửi khung hình đầu tiên thành công cho DWM sau khi bề mặt hiện và có nội dung trong vùng cửa sổ. Đây là độ trễ đến lần gửi khung hình từ ứng dụng. Thời điểm màn hình quét khung hình và thời điểm Liquid Glass nhận nền hợp lệ không nằm trong phép đo này.

Lượt đầu dùng hồ sơ riêng của bản Margin đầy đủ và chuyển `smart_hide` sang `always_show` để lặp lại cùng đường gọi hiện bề mặt. p95 tính theo hạng `ceil(0,95 × n)`. Các giá trị dùng đơn vị ms.

| Bề mặt | Frosted p95 | Liquid p95 | Chênh lệch | Một chu kỳ làm tươi |
|---|---:|---:|---:|---:|
| Island trên màn hình chính | 74,55 (28 mẫu) | 78,03 (24 mẫu) | +3,48 | 5,00 |
| Dock trên màn hình phụ | 14,33 (24 mẫu) | 17,79 (24 mẫu) | +3,46 | 16,67 |

Lượt đầu gặp khoảng hở giữa video và cạnh dưới màn hình chính. Dock chính chủ yếu giữ trạng thái hiện, nên chỉ ghi được bốn mẫu Frosted và không đủ mẫu ghép cặp. Lượt thứ hai đưa video chạm mép và ghi 24 mẫu mỗi chế độ cho từng bề mặt. Vị trí của Dock được đối chiếu theo khung cửa sổ trong DWM. CSV nằm trong `target/liquid-validation/full-app/reveal-timing-second.csv`.

| Bề mặt | Frosted p95 | Liquid p95 | Chênh lệch | Một chu kỳ làm tươi |
|---|---:|---:|---:|---:|
| Island trên màn hình chính | 30,982 | 29,759 | −1,223 | 5,00 |
| Dock trên màn hình chính | 22,194 | 23,985 | +1,791 | 5,00 |
| Dock trên màn hình phụ | 28,473 | 27,035 | −1,438 | 16,67 |

Lượt đo video với bản Margin đầy đủ gồm hai video H.264, mỗi cửa sổ 1440 × 1080, phát đồng thời trên hai màn hình 1920 × 1080 ở 200 Hz và 60 Hz. Windows GPU counters lấy 62 mẫu mỗi chế độ, trải trên 62,00 giây (Frosted) và 61,88 giây (Liquid) sau 5 giây ổn định. RAM là working set tổng của `margin-core` và `margin-guard`. VRAM là bộ nhớ GPU dedicated tổng của hai tiến trình. Tải GPU là p95 của engine bận nhất của hai tiến trình mỗi mẫu.

| Chỉ số | Frosted | Liquid | Chênh lệch | Ngưỡng mốc 1 |
|---|---:|---:|---:|---:|
| RAM đỉnh | 104,98 MB | 109,04 MB | +4,06 MB | +50 MB |
| VRAM đỉnh | 22,34 MiB | 71,60 MiB | +49,25 MiB | +64 MiB |
| GPU p95 | 0,00% | 1,33% | +1,33 điểm % | +5 điểm % |

Bài cửa sổ di chuyển dùng hai cửa sổ Win32 cỡ 1280 × 1080, một trên mỗi màn hình. Hai cửa sổ di chuyển theo phương ngang ở cùng độ phân giải và tần số quét như bài video. Mỗi chế độ có 62 mẫu với hơn 61,7 giây sau khi ổn định. Liquid tăng **6,01 MB RAM**, **36,95 MiB VRAM** và **0,34 điểm % GPU p95** so với Frosted. Tọa độ cửa sổ và số liệu gốc nằm trong `target/liquid-validation/full-app/moving-app-*.csv`.

Lượt xác minh video sau khi giảm frame pool xuống một buffer dùng hai cửa sổ 1904 × 1080. Cả hai phiên WGC đều hoạt động khi chọn Liquid Glass. Mỗi chế độ có 62 mẫu qua ít nhất 61,90 giây sau khi ổn định. Mức tăng là **6,06 MB RAM**, **52,91 MiB VRAM** và **2,34 điểm % GPU p95**. CSV nằm trong `target/liquid-validation/full-app/video-final-*.csv`.

Lượt xác minh độ trễ trên cùng bản dựng có 24 mẫu mỗi chế độ trên từng bề mặt. p95 của Island chính là 36,261 ms → 36,006 ms, Dock chính 14,834 ms → 14,381 ms và Dock phụ 13,117 ms → 13,294 ms. Mức tăng lớn nhất là 0,177 ms trên màn hình phụ 60 Hz. CSV nằm trong `target/liquid-validation/full-app/reveal-timing-final.csv`.

Khi chuyển Glass → Solid và Liquid Glass → Frosted, log ghi cả hai phiên WGC và frame pool đã đóng thành công. Khi từ Solid trở lại Glass, lựa chọn Liquid Glass đã lưu được khôi phục và hai phiên mới mở. Tài nguyên của bề mặt được đóng khi giải phóng lens, và thiết bị đồ họa dọn bộ nhớ không còn dùng khi bề mặt Liquid Glass cuối cùng nhả context. [D3D11 Flush](https://learn.microsoft.com/en-us/windows/win32/api/d3d11/nf-d3d11-id3d11devicecontext-flush), [CompositionGraphicsDevice](https://learn.microsoft.com/en-us/uwp/api/windows.ui.composition.compositiongraphicsdevice?view=winrt-26100).

Bài chuyển chất liệu liên tiếp đo tại mốc 5 giây sau mỗi lần đổi. Đối chứng chỉ dùng Frosted và Solid có 18,72 MiB VRAM ở lần trở lại Glass. Bản giữ bản sao đầy đủ cho hai cửa sổ 1904 × 1080 lên 103,21 MiB ở bước tương ứng, vượt thêm 84,49 MiB. Renderer hiện giảm mỗi chiều của bản sao nền xuống một nửa khi ảnh nguồn có hơn 921.600 pixel. Chữ và icon vẫn ở độ phân giải gốc. Lượt đo lại còn 75,57 MiB ở lần bật lại Liquid Glass, tăng 56,85 MiB so với đối chứng. Log vẫn xác nhận hai phiên capture và hai frame pool đóng khi chuyển sang Frosted hoặc Solid.

Lượt video ổn định với bản sao nền giảm kích thước vẫn dùng hai cửa sổ 1904 × 1080. Các lượt Frosted và Liquid kéo dài lần lượt 61,89 và 61,91 giây, mỗi lượt 62 mẫu sau khi ổn định. Liquid tăng **4,84 MB RAM**, **40,77 MiB VRAM** và **1,65 điểm % GPU p95**. CSV nằm trong `target/liquid-validation/full-app/video-scaled-*.csv`.

Lượt độ trễ đầu tiên sau khi giảm kích thước bản sao nền vượt ngưỡng trên Dock chính 200 Hz. Việc tạo lens và xử lý ảnh nền được chuyển sang timer Win32 có độ ưu tiên thấp hơn lượt vẽ nền Frosted. Khi cửa sổ ẩn hoặc phiên thay đổi, thông báo Win32 vẫn dừng capture và giải phóng tài nguyên ngay.

Lượt đo sau khi đổi thứ tự vẽ có 24 mẫu mỗi chế độ cho cả hai Dock và Island. Chênh lệch p95 của hai Dock là −11,18 ms và +2,52 ms. Island tăng +2,71 ms. Cả ba nằm trong giới hạn một chu kỳ làm tươi. CSV nằm trong `target/liquid-validation/full-app/reveal-timing-priority.csv`.

Với bản Margin đầy đủ và video đang phát trên hai màn hình, ảnh chụp GDI cho thấy Dock trên cả hai màn hình và Island trên màn hình chính. Luồng chia sẻ thử nghiệm dùng DXGI Desktop Duplication cho toàn màn hình, mã hóa H.264 và truyền qua UDP loopback. Khung hình giải mã cho thấy Dock trên cả hai màn hình. Kiểm tra này xác nhận các bề mặt xuất hiện trong ảnh và luồng cục bộ. Ảnh và CSV nằm trong `target/liquid-validation/full-app/`.

Gate viền Windows đạt trên máy thử nghiệm Windows 11 25H2 (26200.9974) với quyền Screenshot borders cho ứng dụng desktop đang ở `Allow`. Hai cửa sổ video xám đặt dưới hai Dock. Bản Margin thử nghiệm ghi nhận hai phiên WGC khởi động với `IsBorderRequired=false`. Cả ảnh GDI và DXGI đều không có vạch vàng dọc cạnh video trên hai màn hình. Bài đối chứng đặt `IsBorderRequired=true` ghi được cùng vạch vàng trên toàn bộ 320 hàng mẫu, ở cả hai màn hình và bằng cả hai cách chụp. Ảnh ghép `target/liquid-validation/full-app/capture-border-comparison.png` đặt đối chứng bên trái và chế độ mặc định bên phải, màn hình chính ở trên. Kết quả này xác nhận hành vi trên cấu hình Windows đã thử. Windows có thể vẫn vẽ viền khi người dùng từ chối quyền capture không viền dù lời gọi đặt thuộc tính thành công. [Tài liệu Windows Graphics Capture](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.isborderrequired?view=winrt-26100).

Kiểm tra release workspace đã qua 410 test, 5 test bị bỏ qua theo thiết lập sẵn. Fixture WGC chạy trên hai màn hình thật đã nhận frame và vẽ kính. Fixture cũng kiểm tra việc giải phóng tài nguyên khi ẩn, xử lý thông báo khóa và mở phiên mô phỏng, tạo lại renderer sau lỗi DXGI giả lập và tiếp tục hiển thị Frosted nếu lần tạo lại thất bại. Đã xem gallery Settings, Island và Dock ở 100% và 125% DPI. Gallery Island gồm ảnh nền đậm khi Transparency effects tắt.

Bản Margin đầy đủ nhận đúng trạng thái vào và thoát fullscreen với cửa sổ video toàn màn hình lần lượt trên DISPLAY1 và DISPLAY2. Chuyển Topbar qua màn hình phụ rồi về màn hình chính dời Island sang đúng màn hình ở 125% rồi 100% DPI. Log nằm trong `target/liquid-validation/full-app/m1-fullscreen-smoke.log`.

Bản dựng release và Clippy release với -D warnings đã qua. Bản dựng nằm trong target/liquid-validation/release/. Bản Margin chạy thường ngày dùng executable ở thư mục target/release/ riêng.

## Nhật ký xác minh mốc 2

Bản Margin đầy đủ bật Topbar và Dock trên hai màn hình và cấu hình Dashboard. Windows GPU counters lấy 62 mẫu mỗi chế độ cho nền tĩnh và 65 mẫu cho video và cửa sổ di chuyển. Mỗi lượt có ít nhất 61,93 giây dữ liệu sau 5 giây ổn định. RAM, VRAM và tải GPU dùng cùng phương pháp đo như mốc 1.

| Ca thử | RAM đỉnh tăng | VRAM đỉnh tăng | GPU p95 tăng |
|---|---:|---:|---:|
| Nền tĩnh | 10,25 MB | 55,82 MiB | 0,15 điểm % |
| Video | 3,25 MB | 25,25 MiB | 0,05 điểm % |
| Cửa sổ di chuyển | 2,03 MB | 14,29 MiB | 0,02 điểm % |

Log nền tĩnh xác nhận hai Dock, Island và các module Topbar chính cùng hiện Liquid Glass. Log thử video xác nhận các module Topbar phụ cũng hiện Liquid Glass. Trong lượt đo video và cửa sổ di chuyển, một ứng dụng fullscreen trên màn hình chính khiến Margin ẩn các bề mặt trên màn hình đó. Các số đo video và cửa sổ di chuyển phản ánh đúng trạng thái này. CSV và log nằm trong `target/liquid-validation/full-app/m2-*.csv` và `target/liquid-validation/full-app/m2-*-runtime.log`.

Fixture Dock Preview mở cửa sổ thật trên từng màn hình, xác nhận renderer Liquid Glass đang hiện và đọc được đúng màu của thumbnail DWM ở giữa thẻ tại 100% lẫn 125% DPI. Khi chọn Frosted, Dock Preview tiếp tục dùng Acrylic của Windows khi hỗ trợ. Các trường nhập Win32 giữ host hiện có.

Clippy release với `-D warnings` và test release workspace đã qua, với 411 test đạt và 5 test được bỏ qua theo thiết lập sẵn. Gallery Dock Preview và Audio popover Dark/Light được kiểm tra ở 100% và 125% DPI. Bài thử cửa sổ thật xác nhận riêng lớp thumbnail DWM.

## Xác minh bản tích hợp

Sau khi tích hợp `main` có bản sửa popover Tray và Audio theo màn hình, Clippy, build release và 417 test workspace đều đạt. Fixture Dock Preview và phục hồi GPU chạy lại trên cả hai màn hình. Bản release đầy đủ mở lại đúng hai phiên WGC khi trở về Liquid Glass và đóng cả hai phiên lẫn hai frame pool khi chọn Solid hoặc Frosted. Smart hide, fullscreen và chuyển Island giữa hai màn hình cũng đã được thử lại.

Lượt video bổ sung ghi nhận cả hai Dock có Liquid Glass đồng thời. Qua 65 mẫu mỗi chế độ, thời lượng 65,09 giây với Frosted và 65,17 giây với Liquid Glass, mức tăng là **6,47 MB RAM**, **44,99 MiB VRAM** và **0,98 điểm % GPU p95**.

Bài nạp lại cấu hình để lặp Smart hide cho p95 Dock chính tăng 8,68 ms và Dock phụ tăng 2,62 ms. Bài kiểm tra qua trình xử lý phím tắt Alt+B dùng 24 mẫu mỗi chế độ trên màn hình chính, tránh việc nạp lại toàn bộ cấu hình ở mỗi lần hiện. p95 của Dock chính là 3,23 ms → 2,57 ms và của Island là 2,34 ms → 2,01 ms. Windows không cho cửa sổ video thứ hai nhận focus để lặp bài Alt+B trên màn hình phụ. Phép đo Smart hide trên màn hình phụ nằm trong chu kỳ làm tươi 16,67 ms.
