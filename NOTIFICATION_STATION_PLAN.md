# Plan: Notification Station thay tab Task Manager của Island

Trạng thái: Ken đã chốt luồng preview và yêu cầu thử lại NS0 theo hướng miễn phí, unpackaged, không cert và không admin. Dừng sau NS0 để Ken duyệt kết quả mới. Thử tương tác trên màn phụ.
Nhánh đề xuất: `notification-station` từ `main`. Mô hình: Codex (code), Claude (review theo test plan).

## 1. Mục tiêu và phạm vi
- Tab Island mới **Notifications** hiện các thông báo (toast) của Windows mà người dùng đã bật, kiểu Action Center thu nhỏ: tên app, tiêu đề, nội dung, thời gian tương đối, icon app.
- Thay tab **Task Manager** (bỏ khỏi Island). Dock "End task" giữ nguyên.
- Phải đúng ở cả Ink Dark/Light, Material Glass (Frosted, Liquid) và Solid.
- Ngoài phạm vi: trả lời thông báo, hành động trong toast (nút bấm của app khác), thông báo không phải toast, đồng bộ đa máy, lưu lịch sử ra đĩa.

## 2. Bằng chứng và NS0 unpackaged

Microsoft Learn mô tả listener theo mô hình app có capability và yêu cầu gọi RequestAccessAsync từ UI thread. Tài liệu chưa bảo đảm ứng dụng Win32 unpackaged hoạt động trên mọi cấu hình Windows. [Microsoft Learn](https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/notification-listener)

- Spike tray chạy unpackaged, poll 500 ms với độ trễ 0,1–0,5 giây. Người thử báo đăng ký sự kiện trả 0x80070490. Do Not Disturb chặn banner, còn khi tắt toàn bộ thông báo của app nguồn thì toast không đến. Đây là kết quả trên máy của dự án đó. [Báo cáo stm32-desk-dashboard](https://github.com/egungor/stm32-desk-dashboard/issues/33)
- ElegantNoti ghi nhận dùng poll 1,5 giây cho app unpackaged và hướng dẫn cấp quyền trong Windows Settings. [ElegantNoti](https://github.com/ChungNguyenVr912/elegant-noti)
- Walistener ghi nhận Windows có thể từ chối trên một số cấu hình. Notchfy xác nhận 0x8001010E trong trường hợp của họ là RPC_E_WRONG_THREAD và sửa để thread đọc tự tạo listener. Issue đó vẫn chờ xác nhận lại trên Windows. [Walistener](https://github.com/apepsiii/walistener-desktop) · [Notchfy #10](https://github.com/maxtryhard/Notchfy-Hard/issues/10)

### Đối chứng lịch sử · 2026-12-20

Spike sparse package trước thay đổi yêu cầu đã đăng ký và đọc được toast trên Windows 11 25H2 build 26200.9974. Với cửa sổ Win32 hiển thị, một callback Added khớp ID toast thử. Quyền đã là Allowed trước RequestAccessAsync. Package và cert thử đã được gỡ. Kết quả thuộc đường có package identity và không dùng để kết luận cho exe portable.

### Kết quả NS0 unpackaged · 2026-12-20

Windows 11 Pro 25H2 build 26200.9974, tài khoản thường, màn phụ `DISPLAY2`. Binary thử được build từ `margin-core` ở baseline `5ec6a01` với nhánh chẩn đoán tạm chạy trước khi khởi tạo shell. Resource nhúng không có `<msix>`. `GetCurrentPackageFullName` trả Win32 `15700` (`APPMODEL_ERROR_NO_PACKAGE`). Kiểm tra runtime xác nhận một STA sở hữu listener và điểm mở cửa sổ nằm trên màn phụ.

| Bước thực tế | Kết quả |
|---|---|
| `RoInitialize` và `UserNotificationListener::Current` | HRESULT `0x00000000` cho cả hai. |
| `GetAccessStatus` trước và sau | HRESULT `0x00000000`, trạng thái `Allowed` cả hai lần. |
| `RequestAccessAsync` | HRESULT `0x00000000`, `Allowed` sau 18 ms. Không quan sát thấy hộp thoại trong lượt đã có quyền. Hộp thoại từ `Unspecified` chưa được thử. |
| `NotificationChanged` | Đăng ký một lần trả `0x80070490` (`ERROR_NOT_FOUND`). |
| `GetNotificationsAsync(Toast)` | HRESULT `0x00000000`; snapshot đầu có 13 mục; tìm đúng 3/3 toast thử với poll 1,5 giây. Độ trễ tính từ CreationTime là 956, 1.457 và 426 ms. Banner chủ động được ẩn trong lượt chuẩn để tránh popup trên màn chính. |
| Do Not Disturb | Windows Settings trên `DISPLAY2` xác nhận DND đã bật sẵn. Gửi hai toast với yêu cầu banner bình thường và đọc được cả hai sau 899 và 1.428 ms. Phép đo xác nhận toast vào feed; không quan sát banner trên màn chính. DND giữ nguyên trạng thái ban đầu. |
| App nguồn bị tắt thông báo | Dùng một sender Windows có công tắc riêng trong Settings. Khi bật, nhận toast sau 866 ms. Khi tắt, lệnh gửi thành công nhưng không thấy toast thử sau 16 snapshot trong khoảng 22 giây. Sau khi khôi phục công tắc On, nhận toast mới sau 873 ms. |

Kết luận trên cấu hình này: đường unpackaged đọc được toast thật và cần poll. Gỡ phần identity của NS1 khỏi nhánh. Spike chỉ ghi trạng thái, HRESULT, số đếm và độ trễ; dữ liệu toast dùng để đối chiếu trong RAM. Chờ Ken duyệt trước NS2.

Cổng của nhánh sau khi gỡ identity: release build đạt; workspace tests đạt 412 core và 7 guard, 5 test tương tác opt-in được bỏ qua; Clippy với `-D warnings` đạt.

## 3. Kiến trúc (giữ ranh giới hiện có)
- `src-tauri/src/notification_feed.rs` (mới): phần **logic thuần** (không Win32): `Entry{id, app_id, app_name, title, body, created, unread}`, dedupe theo id, sắp mới nhất trước, giới hạn 50, nhóm theo app, định dạng thời gian tương đối ("now", "5m", "2h", "Yesterday"), lọc app bị chặn, cắt độ dài.
- `notification_listener.rs`: **provider Windows** (WinRT), kiểm tra quyền, đọc ban đầu và poll trên thread STA sở hữu listener. Đẩy `Entry` về UI Island qua kênh sẵn có.
- `ui/panels/notifications.rs` (mới): vẽ tab bằng `Painter`/`HitMap` theo mẫu `system.rs`.
- `ui/panel.rs`: thêm `PanelId::Notifications` (key `notifications`, label "Notifications", glyph Segoe Fluent `\u{EA8F}` bell, chiều cao 470 DIP như Tools/Search). Bỏ `TaskManager` khỏi `ALL`.
- Bật tab trong cấu hình cho phép provider hoạt động khi panel đóng để Island nhận toast. Tắt tab trong cấu hình hoặc khóa/chuyển phiên đóng provider và xóa bộ nhớ. Việc đóng panel chỉ kết thúc tương tác của panel.
- Chỉ thêm các feature windows-rs thực sự dùng cho thông báo và AppInfo, gồm UI_Notifications_Management và ApplicationModel.

## 4. Thiết kế giao diện (Ink, Glass, Solid)
Tuân `.claude/DESIGN_FROZEN.md`; không blur/gradient riêng của tab; mọi chất liệu do bề mặt Panel lo.
- Panel 540px, cao 470 DIP, thanh tab icon như hiện nay. Tab Notifications có chấm Ink Red nhỏ trên icon khi có mục chưa đọc (không hiện số).
- Header 28px: "NOTIFICATIONS" (Inter, chữ hoa, tracking 11px, màu muted), bên phải nút "Clear all" (chữ, 28px cao, hover đổi nền `line`).
- Danh sách tối đa 6 hàng nhìn thấy, cuộn bằng bánh xe (thanh cuộn kiểu hiện có). Mỗi hàng 56px: icon app 24px bo 6 (lấy từ `AppInfo.DisplayInfo.GetLogo`, rơi về chữ cái đầu trong ô `line`), dòng 1 tên app (Inter SemiBold 12.5, primary) + thời gian bên phải (JetBrains Mono 11, muted), dòng 2 tiêu đề (Inter Regular 12, primary, ellipsis), dòng 3 nội dung (Inter 11.5, muted, tối đa 1 dòng ellipsis). Mục chưa đọc có vạch Ink Red 2px bên trái. Hover: nền `line`, hiện nút "x" (dismiss) 20px bên phải.
- Màu: dùng `theme.palette` (ink, text_muted, line, accent) giống `system.rs`; không hard-code. Light dùng token Light. Khớp Frosted/Liquid/Solid vì thẻ chỉ tô bằng alpha từ `line`.
- Trạng thái bắt buộc: **Loading** (chưa có kết quả đầu), **Empty** ("No notifications"), **Permission needed** (nút "Allow access", gọi `RequestAccessAsync`; sau Denied đổi thành "Open Windows settings" mở `ms-settings:privacy-notifications`), **Unavailable** (Windows quá cũ hoặc API từ chối/không hỗ trợ, kèm nút mở Settings > About), **Error** (dòng chữ Ink Red inline).
- Hành vi: bấm hàng đánh dấu đã đọc và mở chi tiết trong cùng tab. Chi tiết có lối quay lại danh sách, tên app, thời gian, tiêu đề và toàn bộ nội dung được Windows cung cấp trong giới hạn bộ nhớ của feed. Nội dung dài cuộn được. Nút **Mở ứng dụng** (`Open app` trong UI tiếng Anh) kích hoạt app nguồn nếu có AUMID qua `IApplicationActivationManager`. Nếu không mở được, giữ chi tiết và hiện lỗi inline. Quay lại khôi phục focus và vị trí cuộn của hàng. "x" = `RemoveNotification(id)` (xóa cả trong Action Center). "Clear all" hỏi xác nhận inline một lần ("Clear all Windows notifications?"), rồi `ClearNotifications()` (xóa của mọi app).
- Island: khi có toast mới, tab được bật và `[notifications] island_toast = true` (mặc định true), Island hiện icon app hoặc chữ cái đầu, tên app ngắn và đoạn nội dung một dòng có ellipsis. Hover mở rộng cùng bề mặt như thẻ Music, với thanh tab, icon, app, thời gian, tiêu đề và tối đa ba dòng nội dung. Thẻ giữ mở khi con trỏ ở trong. Bấm toast thu gọn hoặc thẻ hover mở Notifications và đưa đúng hàng vào vùng nhìn thấy và focus, chưa đánh dấu đã đọc. Bấm hàng mới mở chi tiết. Dùng chuyển động và chế độ giảm chuyển động của Island, giữ quy tắc fullscreen hiện có. Phát hiện toast bằng poll 1,5 giây trên thread sở hữu listener, chỉ khi tab được bật.
- Khi smart-hide đã trượt Island đi, toast mới tạm hiện Island trên màn chủ và nhả giữ khi hết hạn để áp lại điều kiện che/maximize. Fullscreen ở màn chủ và trạng thái busy/presentation của Windows vẫn chặn toast. Mặc định **Show during Do Not Disturb** bật. Nếu tắt, tín hiệu Quiet Hours, Windows Shell hoặc Focus được dùng để chặn. Muốn ẩn banner Windows, bật DND hoặc tắt banner theo app trong Windows Settings → System → Notifications. Windows loại toast mới từ app đã tắt thông báo.
- Log bỏ card chỉ ghi mã `fullscreen`, `dnd_disabled`, `tab_off`, `island_hidden_unrecoverable`, `blocked_app` hoặc `setting_off`. Nút Open app có nền Ink Line, bo 8 DIP, đặt dưới nội dung chi tiết, hover sáng hơn và có focus ring Ink Red.
- Phím: Tab chuyển focus, Enter mở mục hoặc kích hoạt nút, Esc từ chi tiết trở về đúng hàng và Esc từ danh sách đóng panel. Dùng cùng hành vi đóng ngoài cửa sổ như các tab khác.

## 5. Cấu hình và Settings
- `[island] tabs`: thay `task_manager` bằng `notifications` trong mặc định. Khi nạp cấu hình cũ, thay `task_manager` bằng `notifications` đúng vị trí. Nếu đã có `notifications`, chỉ bỏ `task_manager`. Ghi một dòng log trong phiên đầu tiên gặp mục cũ. Không báo lỗi cấu hình vì mục này.
- `[notifications]`: `island_toast = true`, `island_toast_in_dnd = true`, `blocked_apps = []` (danh sách AUMID bị ẩn), `max_entries = 50` (không lộ ra UI).
- Settings > Desktop (phần Island tabs) đổi nhãn "Task Manager" thành "Notifications" (`settings.rs` dòng ~331). Thêm hàng trạng thái "Windows notification access: Allowed/Denied/Not available" với nút mở Windows settings. Không thêm trang mới.

## 6. Đường chạy portable

- Ưu tiên bắt buộc là miễn phí, không cert, không quyền admin. Dùng exe Win32 unpackaged. Một thread STA chuyên dụng có message pump và UI sở hữu listener trong toàn bộ phiên. Current, RequestAccessAsync, GetAccessStatus, đọc snapshot, dismiss và clear đều chạy trên thread sở hữu. UI Island nhận dữ liệu thuần và gửi lệnh qua kênh. Chỉ xin quyền sau thao tác rõ ràng của người dùng.
- Thử đăng ký NotificationChanged một lần trong NS0 để ghi HRESULT. Thiết kế mặc định dùng poll 1,5 giây khi tab được bật. So sánh cặp Id + CreationTime trước khi dựng lại feed. Tab tắt, phiên khóa/chuyển người dùng, hoặc thoát thì hủy chờ, dừng thread và xóa dữ liệu. Mất quyền thì xóa feed ngay khi phát hiện và chuyển sang Permission needed.
- Unavailable chỉ áp dụng cho hệ điều hành dưới Windows 10 1809 hoặc khi API từ chối hay không được hỗ trợ. Thiếu package identity tự nó không phải lý do để hiện Unavailable. Bản zip dùng cùng đường chạy.
- Setup identity thử của NS1 đã được gỡ sau khi phép thử unpackaged thành công. Nếu gặp Windows từ chối ở cấu hình khác, ghi bước, HRESULT và điều kiện để Ken quyết định.

## 7. Mốc và cổng
Mỗi mốc kết thúc bằng: `cargo build --release`, `cargo test --release --workspace`, `cargo clippy --release --workspace -- -D warnings`, ảnh ui-gallery 100% và 125% DPI (khi có UI), cập nhật `DESIGN_FROZEN.md` + `DESIGN.md` cùng commit, `NATIVE_UI_HANDOVER_REPORT.md`, tick `MIGRATION_PLAN.md`, rồi một commit riêng.
- **NS0 Unpackaged** thử exe Margin có chế độ đo tạm từ baseline không có manifest MSIX. Trên cùng thread UI STA, gọi Current, RequestAccessAsync, GetAccessStatus, đọc toast và thử NotificationChanged một lần. Đo độ trễ poll 1,5 giây, thử Do Not Disturb và app nguồn bị tắt thông báo, ghi Windows build, trạng thái quyền, hộp thoại và HRESULT vào mục 2. Dừng sau NS0 để Ken duyệt.
- **NS1 Identity** đã bỏ vì NS0 unpackaged đọc được toast. Manifest và kiểm tra identity của triển khai trước được gỡ. Installer giữ quy trình có sẵn.
- **NS2 Feed core:** `notification_feed.rs` thuần + unit test (mục 9), provider Windows, theo dõi chỉ khi tab bật.
- **NS3 UI:** `panels/notifications.rs`, `PanelId::Notifications`, toast Island, đủ các trạng thái, Settings, ảnh gallery cho Dark/Light × Frosted/Liquid/Solid. Phần A sửa smart-hide, thêm công tắc DND và chỉnh nút Open app. Dừng để Ken thử bản sửa trước NS4.
- **NS4 Gỡ Task Manager:** bỏ `PanelId::TaskManager`, `TIMER` lấy mẫu CPU, `paint_tasks`, phần panel trong `system.rs`; giữ `identify`/`endable`/`end` cho Dock trong module nhỏ (đổi tên `process_end.rs`). Migration config cũ. Cập nhật DESIGN (dòng 120, 130), README (dòng 72), `MIGRATION_PLAN.md` (ghi rõ đảo quyết định bỏ Notifications ở dòng 42).
- **NS5 QA** chạy mục 9 và đo RAM. Chỉ tương tác UI trên màn phụ theo yêu cầu của Ken. Các bước ảnh hưởng cả phiên Windows hoặc cần màn chính chờ Ken mở lại phạm vi.

## 8. Quyết định còn mở (cần Ken)

1. **Cert** thuộc đối chứng lịch sử. Hướng triển khai unpackaged không cần cert, không đăng ký MSIX, không thay đổi installer và không đổi license.
2. **Nếu NS0 bị từ chối** thì dừng và báo Ken. Không tự thử sparse package, import cert hoặc đọc wpndatabase.db.
3. Ken đã chốt gỡ hẳn tab Task Manager ở NS4. Dock giữ End task.

## 9. Test plan

Codex chạy NS5 trên máy Windows theo yêu cầu của Ken. Các ca đã xác minh và các ca cần môi trường Windows khác nằm trong [báo cáo NS5](NATIVE_UI_HANDOVER_REPORT.md#notification-station-ns5--windows-qa).
**Unit test (không Win32), bắt buộc:**
- Dedupe: cùng `id` không tăng số lượng, cập nhật nội dung.
- Sắp xếp mới nhất trước; giới hạn 50 loại mục cũ nhất; không giữ mục đã bị Windows xóa.
- Thời gian tương đối: 0s→"now", 59s, 5m, 2h, hôm qua, tuần trước; chạy với đồng hồ giả (tiêm `now`).
- Chặn app: `blocked_apps` lọc đúng theo AUMID, không phân biệt hoa thường.
- Cắt chuỗi: tiêu đề/nội dung rất dài, rỗng, có xuống dòng, Unicode tiếng Việt, emoji (không cắt giữa cặp surrogate).
- Cờ chưa đọc: mới = chưa đọc, bấm = đã đọc, tab mở không tự đánh dấu hết.
- Config: file cũ có `task_manager` → thay bằng `notifications`, giữ thứ tự, log một lần; `[notifications]` thiếu key → mặc định; giá trị sai → báo lỗi cấu hình theo cơ chế hiện có.
- Thread ownership: fake provider ghi thread ID khi tạo và chạy mọi lệnh. Kiểm tra đọc, xin quyền, dismiss, clear và đóng không rời thread sở hữu.
- Quyền: ánh xạ Allowed/Denied/Unspecified/API bị từ chối sang trạng thái UI tương ứng. Khi mất quyền lúc poll, xóa danh sách và chuyển sang Permission needed.

**Kiểm tra tay trên máy Ken (checklist):**
1. Bật tab trong Settings, cấp quyền trong hộp thoại Windows → danh sách hiện thông báo thật (gửi từ Teams/Chrome/PowerShell `New-BurntToastNotification` hoặc Settings > Notifications > "Send test"). Thêm bớt tab không cần khởi động lại.
2. Thông báo mới xuất hiện trong ≤2 giây khi panel mở. Lúc đóng panel, kiểm tra toast thu gọn cắt một dòng, hover mở rộng tối đa ba dòng, giữ khi con trỏ ở trong, và bấm từ cả hai trạng thái đưa đúng hàng vào focus mà chưa đánh dấu đã đọc. Kiểm tra toast hiện trên Island màn chính khi smart-hide đang ẩn, trả lại trạng thái bị che sau khi hết hạn, và vẫn bị chặn khi fullscreen.
3. Dismiss "x" xóa cả trong Action Center. Clear all hỏi xác nhận. Bấm hàng đánh dấu đã đọc và mở đủ nội dung, quay lại phục hồi hàng và vị trí cuộn. Nút Mở ứng dụng mở đúng app; trường hợp mở lỗi giữ lại nội dung chi tiết.
4. Từ chối quyền → trạng thái Permission needed → mở Windows settings; bật lại → danh sách trở lại không cần khởi động lại Margin.
5. Tắt tab phải hủy poll 1,5 giây, kết thúc thread chuyên dụng và giải phóng cache. Kiểm tra bằng fake provider, log chẩn đoán và Process Explorer.
6. Bản zip unpackaged đọc toast khi được phép trên Windows hỗ trợ. Windows dưới 1809 hoặc API từ chối hiện Unavailable; app không crash hoặc đòi quyền admin.
7. Mất quyền đang chạy thì feed rỗng và UI chuyển Permission needed. Khi không đổi Id + CreationTime, poll không dựng lại hàng hay icon. Đo CPU nhàn rỗi.
8. **Ma trận hiển thị:** Dark/Light × Frosted/Liquid/Solid × DPI 100%/125%. Ảnh ui-gallery gồm Loading, Empty, Permission needed, Unavailable, Error, danh sách có mục chưa đọc và hàng dài, chi tiết, toast thu gọn và thẻ hover. Chữ đọc được trên nền sáng/tối, vạch Ink Red thấy rõ, không có nền đặc đè lên Glass, Liquid không lỗi khi smart-hide.
9. **Hai màn hình:** mở panel trên màn phụ, toast Island đúng màn hình, panel không tràn work area.
10. Không ghi nội dung thông báo vào log hoặc đĩa (grep log sau phiên thử; `app_name` cũng không log ở mức info).
11. Khóa máy/chuyển người dùng: danh sách xóa khỏi bộ nhớ và không vẽ nội dung.
12. Truy cập bàn phím và đọc màn hình: Tab/Enter/Esc cho hàng, nút quay lại, Mở ứng dụng và việc trả focus về hàng. Độ tương phản chữ muted đạt mức hiện dùng của dự án.
13. Gửi toast thật với Do Not Disturb bật. Kiểm tra card Island hiện với công tắc mặc định và im lặng khi tắt **Show during Do Not Disturb**. Kiểm tra riêng danh sách, banner Windows và trường hợp toàn bộ thông báo của app nguồn bị tắt. Khôi phục thiết lập sau khi thử.

**Mức tài nguyên chấp nhận sau NS5:** working set của Core + Guard tăng khoảng 3,7 MiB khi bật Notifications, còn private memory tăng khoảng 1 MiB. Tắt tab dừng worker và xóa feed cùng cache icon, nhưng working set vẫn cao hơn mức nền ban đầu khoảng 3,6 MiB vì Windows giữ các thành phần WinRT/WIC đã nạp trong tiến trình. Đây là mức chấp nhận được trên máy thử. Poll giữ chu kỳ 1,5 giây và bỏ dựng lại khi cặp Id + CreationTime giữ nguyên.

**Cổng chất lượng:** toàn bộ unit test xanh, clippy `-D warnings`, không còn tham chiếu `TaskManager` ngoài Dock, DESIGN và README đã cập nhật, không có code chết (`TIMER` 0x4e18 đã gỡ khỏi `app.rs`).

## Ẩn banner Windows (2026-12-21)

Công tắc **Hide Windows banners** trong Settings (mặc định tắt). Spike trên Windows 11 25H2 build 26200: `ShowBanner` (DWORD 0) trong `HKCU\Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\<AUMID>` tắt riêng banner, có hiệu lực ngay, listener vẫn đọc được toast; xóa giá trị thì banner trở lại.

1. `banners.rs`: ghi giá trị cũ vào `HKCU\Software\Margin\HiddenBanners` trước khi ghi `ShowBanner`; chỉ trả lại khi giá trị vẫn là 0; không đụng app người dùng đã tự tắt.
2. Áp dụng khi công tắc bật, tab Notifications và Island toast bật, quyền không bị từ chối. Trả lại khi tắt công tắc, tắt tab/toast, mất quyền, app vào `blocked_apps`, hoặc Margin thoát.
3. Không dùng DLL injection, COM không công bố hay CloudStore.

## 10. Rủi ro
- NS0 thất bại hoặc `NotificationChanged` không hoạt động (nặng nhất; có cổng).
- API có thể từ chối exe unpackaged hoặc trả lỗi WinRT trên một số cấu hình Windows. Ghi điều kiện, mã lỗi và trạng thái quyền trước khi quyết định.
- Quyền riêng tư: nội dung thông báo nhạy cảm; chỉ giữ trong bộ nhớ, không log, xóa khi tắt tab/khóa máy.
- `ClearNotifications` xóa của mọi app, nên bắt buộc xác nhận.
- DND và quyền thông báo của app nguồn do Windows quyết định. Phân biệt banner bị ẩn với toast bị Windows loại khỏi feed.
