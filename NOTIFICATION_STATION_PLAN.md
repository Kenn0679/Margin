# Plan: Notification Station thay tab Task Manager của Island

Trạng thái: Ken duyệt plan. NS0 có kết quả spike trên máy thật và đang tạm dừng để Ken xác nhận trước NS1.
Nhánh đề xuất: `notification-station` từ `main`. Mô hình: Codex (code), Claude (review theo test plan).

## 1. Mục tiêu và phạm vi
- Tab Island mới **Notifications** hiện các thông báo (toast) của Windows mà người dùng đã bật, kiểu Action Center thu nhỏ: tên app, tiêu đề, nội dung, thời gian tương đối, icon app.
- Thay tab **Task Manager** (bỏ khỏi Island). Dock "End task" giữ nguyên.
- Phải đúng ở cả Ink Dark/Light, Material Glass (Frosted, Liquid) và Solid.
- Ngoài phạm vi: trả lời thông báo, hành động trong toast (nút bấm của app khác), thông báo không phải toast, đồng bộ đa máy, lưu lịch sử ra đĩa.

## 2. Sự thật đã kiểm chứng và điều chưa chắc (đọc trước khi code)
Nguồn: Microsoft Learn "Notification listener" (cập nhật 2026-07-15) và "Grant identity to non-packaged apps" (2026-10-03).
- Đọc thông báo dùng `Windows.UI.Notifications.Management.UserNotificationListener`. Cần capability **User Notification Listener** trong manifest, và người dùng phải cấp quyền qua `RequestAccessAsync()` (gọi từ UI thread; Denied thì chỉ bật lại được trong Windows Settings; mất quyền thì API trả danh sách rỗng, không báo lỗi).
- API: `GetNotificationsAsync(NotificationKinds.Toast)`, `UserNotification{AppInfo, CreationTime, Id, Notification}`, `RemoveNotification(id)`, `ClearNotifications()` (xóa cả thông báo của app khác), sự kiện `NotificationChanged` (tài liệu gọi là foreground event).
- Margin hiện là exe Win32 không package. Có thể cấp identity bằng **sparse package**: manifest MSIX có `uap10:AllowExternalContent`, `runFullTrust`, `uap10:TrustLevel="mediumIL"`, `uap10:RuntimeBehavior="win32App"`, Windows build tối thiểu 10.0.19041. Exe cần side-by-side manifest có phần tử `<msix ... publisher packageName applicationId>` khớp Identity của package. Đăng ký bằng `PackageManager.AddPackageByUriAsync` với `ExternalLocationUri` (theo người dùng, không cần admin) hoặc `Add-AppxPackage -ExternalLocation`. Package phải **ký bằng cert máy tin cậy**; cert tự ký phải nằm trong Trusted People (cần admin), nếu không lỗi `0x800B0109`.
- **Câu hỏi trước NS0** (hai trang trên không nói): `UserNotificationListener` có hoạt động với app chỉ có sparse package hay không, và `NotificationChanged` có bắn trong app desktop hay không. Đây là rủi ro số một, nên có cổng NS0 bên dưới. Nếu NS0 thất bại, dừng và quay lại Ken (xem mục 8).

### Kết quả NS0 · 2026-12-20

Windows 11 25H2, build 26200.9974. Spike Rust Win32 chạy trong phiên người dùng với sparse package thử.

| Kiểm tra | Kết quả |
|---|---|
| (a) Đăng ký và identity | Đạt. Name, Publisher và Application ID khớp giữa manifest MSIX và resource nhúng của exe. Trước đăng ký, exe báo 15700 (không có package identity). Sau đăng ký, exe xác nhận đúng package identity. |
| (b) Quyền và hộp thoại | Gọi trên UI thread STA. Trạng thái đã là Allowed trước khi gọi và RequestAccessAsync trả Allowed. Chưa xác minh hộp thoại lần đầu từ Unspecified. |
| (c) Đọc toast thật | Đạt. GetNotificationsAsync(Toast) trả 13 mục ở snapshot ban đầu. Lượt kiểm có dấu nhận diện riêng tìm được đúng toast thử do Windows PowerShell gửi qua hệ thống thông báo Windows. |
| (d) NotificationChanged | Đạt trên bản Windows này. Cửa sổ Win32 hiển thị, không giữ foreground lúc bắt đầu lượt kiểm. Trong 35 giây có một callback Added khớp ID của toast thử, giữa hai lần đọc snapshot. |

Spike chỉ xuất trạng thái, mã lỗi và số đếm. ID và dấu nhận diện toast thử được đối chiếu trong RAM. Đã gỡ package, gỡ cert và xác nhận không còn cả hai. Dừng kiểm thử tương tác theo yêu cầu của Ken đang chơi game. Chưa chủ động đặt cửa sổ thử lên màn phụ.

Mục 9 có bằng chứng ở cấp spike cho khớp manifest, đọc toast (một phần mục 1), nhận sự kiện (một phần mục 2) và đầu ra chẩn đoán không chứa dữ liệu toast trong phiên thử (một phần mục 10). Chưa đo ngưỡng ≤2 giây. Cổng release build và Clippy đạt. Workspace tests dừng khi đang biên dịch để tránh ảnh hưởng game.

#### Cách đăng ký spike đã kiểm tra

1. Dựng sparse MSIX bằng Windows SDK với `MakeAppx pack /o /nv /d <thư-mục-manifest> /p <gói.msix>`. Đặt exe đã nhúng phần tử `<msix>` và assets trong thư mục external. Name, Publisher và Application ID phải khớp giữa hai manifest.
2. Ký MSIX với `SignTool sign /fd SHA256 /sha1 <thumbprint> <gói.msix>`. Trên máy thử, đăng ký với cert trong `Cert:\CurrentUser\TrustedPeople` trả `0x800B0109`. Import bản public `.cer` vào `Cert:\LocalMachine\TrustedPeople` từ PowerShell quyền admin theo chấp thuận của Ken cho NS0.
3. Từ PowerShell của tài khoản chạy spike, đăng ký và kiểm tra gói rồi chạy exe trong thư mục external.

   ~~~powershell
   Add-AppxPackage -Path $signedMsix -ExternalLocation $externalDir
   Get-AppxPackage -Name 'Margin.NotificationStation.Spike'
   ~~~

4. Thoát exe, chạy `Get-AppxPackage -Name 'Margin.NotificationStation.Spike' | Remove-AppxPackage` và gỡ đúng thumbprint của cert thử. Dùng quyền admin để gỡ khỏi kho máy. Kiểm tra package và cert đều đã được gỡ.

## 3. Kiến trúc (giữ ranh giới hiện có)
- `src-tauri/src/notification_feed.rs` (mới): phần **logic thuần** (không Win32): `Entry{id, app_id, app_name, title, body, created, unread}`, dedupe theo id, sắp mới nhất trước, giới hạn 50, nhóm theo app, định dạng thời gian tương đối ("now", "5m", "2h", "Yesterday"), lọc app bị chặn, cắt độ dài.
- Cùng file hoặc `notification_listener.rs`: **provider Windows** (WinRT): kiểm tra quyền, đọc ban đầu, theo dõi thay đổi, đẩy `Entry` về UI thread qua kênh sẵn có (giống `reminders.rs`/`clipboard.rs`).
- `ui/panels/notifications.rs` (mới): vẽ tab bằng `Painter`/`HitMap` theo mẫu `system.rs`.
- `ui/panel.rs`: thêm `PanelId::Notifications` (key `notifications`, label "Notifications", glyph Segoe Fluent `\u{EA8F}` bell, chiều cao 470 DIP như Tools/Search). Bỏ `TaskManager` khỏi `ALL`.
- Quy tắc sẵn có của dự án: tính năng nền chỉ chạy khi tab bật; `open`/`close` của tab bắt đầu/dừng theo dõi. Provider thả listener và xóa danh sách trong bộ nhớ khi tab tắt.
- Cần thêm feature windows-rs: `UI_Notifications`, `UI_Notifications_Management`, `ApplicationModel` (và `Management_Deployment` cho đăng ký package). Chỉ thêm những feature thật sự dùng.

## 4. Thiết kế giao diện (Ink, Glass, Solid)
Tuân `.claude/DESIGN_FROZEN.md`; không blur/gradient riêng của tab; mọi chất liệu do bề mặt Panel lo.
- Panel 540px, cao 470 DIP, thanh tab icon như hiện nay. Tab Notifications có chấm Ink Red nhỏ trên icon khi có mục chưa đọc (không hiện số).
- Header 28px: "NOTIFICATIONS" (Inter, chữ hoa, tracking 11px, màu muted), bên phải nút "Clear all" (chữ, 28px cao, hover đổi nền `line`).
- Danh sách tối đa 6 hàng nhìn thấy, cuộn bằng bánh xe (thanh cuộn kiểu hiện có). Mỗi hàng 56px: icon app 24px bo 6 (lấy từ `AppInfo.DisplayInfo.GetLogo`, rơi về chữ cái đầu trong ô `line`), dòng 1 tên app (Inter SemiBold 12.5, primary) + thời gian bên phải (JetBrains Mono 11, muted), dòng 2 tiêu đề (Inter Regular 12, primary, ellipsis), dòng 3 nội dung (Inter 11.5, muted, tối đa 1 dòng ellipsis). Mục chưa đọc có vạch Ink Red 2px bên trái. Hover: nền `line`, hiện nút "x" (dismiss) 20px bên phải.
- Màu: dùng `theme.palette` (ink, text_muted, line, accent) giống `system.rs`; không hard-code. Light dùng token Light. Khớp Frosted/Liquid/Solid vì thẻ chỉ tô bằng alpha từ `line`.
- Trạng thái bắt buộc: **Loading** (chưa có kết quả đầu), **Empty** ("No notifications"), **Permission needed** (nút "Allow access", gọi `RequestAccessAsync`; sau Denied đổi thành "Open Windows settings" mở `ms-settings:privacy-notifications`), **Unavailable** (không có identity/Windows quá cũ: "Notifications need Margin's package identity" kèm nút mở Settings > About, không lỗi chồng lỗi), **Error** (dòng chữ Ink Red inline).
- Hành vi: bấm hàng = đánh dấu đã đọc và kích hoạt app nguồn nếu có AUMID (`IApplicationActivationManager`), thất bại thì chỉ đánh dấu. "x" = `RemoveNotification(id)` (xóa cả trong Action Center). "Clear all" = hỏi xác nhận inline một lần ("Clear all Windows notifications?"), rồi `ClearNotifications()` (xóa của mọi app).
- Island: khi có thông báo mới và tab bật, hiện toast Island ngắn qua `island::show_toast` ("{app}: {title}") nếu `[notifications] island_toast = true` (mặc định true). Không hiện khi toàn màn hình (theo quy tắc hiện có).
- Phím: Esc đóng panel như các tab khác; hàng focus được bằng Tab, Enter kích hoạt (a11y).

## 5. Cấu hình và Settings
- `[island] tabs`: thay `task_manager` bằng `notifications` trong mặc định. File cũ còn `task_manager` thì bỏ qua và log một dòng (không báo lỗi). Nếu người dùng đã bật tab Task Manager, thay bằng Notifications tại đúng vị trí.
- Mới `[notifications]`: `island_toast = true`, `blocked_apps = []` (danh sách AUMID bị ẩn), `max_entries = 50` (không lộ ra UI).
- Settings > Desktop (phần Island tabs) đổi nhãn "Task Manager" thành "Notifications" (`settings.rs` dòng ~331). Thêm hàng trạng thái "Windows notification access: Allowed/Denied/Not available" với nút mở Windows settings. Không thêm trang mới.

## 6. Cấp identity (đây là phần nặng nhất)
- `build.rs`: thêm phần tử `<msix ...>` vào MANIFEST nhúng (publisher, packageName, applicationId cố định, đặt trong hằng số dùng chung với manifest package). Cần kiểm tra không phá Common Controls v6 và DPI.
- `packaging/identity/AppxManifest.xml` + script dựng `.msix` bằng `MakeAppx pack /nv` và ký `signtool`. Package chỉ chứa manifest và icon, không chứa exe.
- Đăng ký lúc chạy: `identity.rs` gọi `PackageManager.AddPackageByUriAsync` với `ExternalLocationUri` = thư mục cài. Chạy một lần, bỏ qua nếu đã đăng ký đúng phiên bản (tránh lỗi `0x80073CF9`). Lỗi thì ghi log, tab hiện trạng thái Unavailable; Margin vẫn chạy bình thường.
- Cert: cần quyết định (mục 8). Bản phát hành CI (`.github/workflows`) ký package; installer Inno (`installer.iss`) import cert vào Trusted People khi cài (admin) và gỡ khi gỡ cài.
- Người dùng bản zip portable: tab hiện Unavailable kèm hướng dẫn, không tự đòi admin.
- Gỡ cài đặt: gỡ đăng ký package (`RemovePackageAsync`).

## 7. Mốc và cổng
Mỗi mốc kết thúc bằng: `cargo build --release`, `cargo test --release --workspace`, `cargo clippy --release --workspace -- -D warnings`, ảnh ui-gallery 100% và 125% DPI (khi có UI), cập nhật `DESIGN_FROZEN.md` + `DESIGN.md` cùng commit, `NATIVE_UI_HANDOVER_REPORT.md`, tick `MIGRATION_PLAN.md`, rồi một commit riêng.
- **NS0 Spike (bỏ đi sau khi xong, không merge):** exe thử + sparse package ký tự ký trên máy Ken. Chứng minh: (a) đăng ký identity thành công, (b) `RequestAccessAsync` hiện hộp thoại và trả Allowed, (c) `GetNotificationsAsync` trả toast thật, (d) `NotificationChanged` bắn trong app Win32 hay phải poll. Ghi kết quả vào plan này. **Không qua NS0 thì dừng, báo Ken.**
- **NS1 Identity:** `build.rs`, manifest package, script ký, `identity.rs`, đăng ký/gỡ trong installer, trạng thái Unavailable. Test: parse manifest, so khớp Identity giữa hai manifest, đăng ký lặp không lỗi.
- **NS2 Feed core:** `notification_feed.rs` thuần + unit test (mục 9), provider Windows, theo dõi chỉ khi tab bật.
- **NS3 UI:** `panels/notifications.rs`, `PanelId::Notifications`, toast Island, đủ các trạng thái, Settings, ảnh gallery cho Dark/Light × Frosted/Liquid/Solid.
- **NS4 Gỡ Task Manager:** bỏ `PanelId::TaskManager`, `TIMER` lấy mẫu CPU, `paint_tasks`, phần panel trong `system.rs`; giữ `identify`/`endable`/`end` cho Dock trong module nhỏ (đổi tên `process_end.rs`). Migration config cũ. Cập nhật DESIGN (dòng 120, 130), README (dòng 72), `MIGRATION_PLAN.md` (ghi rõ đảo quyết định bỏ Notifications ở dòng 42).
- **NS5 QA:** chạy toàn bộ mục 9, hai màn hình, RAM.

## 8. Quyết định còn mở (cần Ken)

- **Chấp thuận cho NS0:** Ken đồng ý ký sparse package thử bằng cert tự ký, tạm import vào Trusted People cho tài khoản hiện tại, rồi gỡ package và cert sau khi thử. Sau khi kho CurrentUser trả 0x800B0109, Ken cũng đồng ý import tạm đúng cert thử vào LocalMachine\TrustedPeople và gỡ sau phép thử. Quyết định phát hành vẫn theo mục 8.1.
1. **Ký số/cert.** Không có cert tin cậy công khai (SignPath không dùng được vì PolyForm Noncommercial). Cách thực tế: cert tự ký, installer import vào Trusted People bằng quyền admin. Đây là thay đổi có rủi ro AV/SmartScreen và đi ngược lựa chọn trước đó "bỏ MSIX". Cần Ken đồng ý rõ.
2. **Nếu NS0 thất bại** (listener không chạy với sparse package): phương án dự phòng là đọc `wpndatabase.db` chỉ-đọc (không tài liệu, nhạy cảm riêng tư) hoặc dừng tính năng. Chọn sau khi có kết quả NS0, không làm trước.
3. Task Manager: xóa hẳn tab (đề xuất) hay giữ tuỳ chọn tắt mặc định.

## 9. Test plan (người kiểm thử = Claude review + Ken chạy tay)
**Unit test (không Win32), bắt buộc:**
- Dedupe: cùng `id` không tăng số lượng, cập nhật nội dung.
- Sắp xếp mới nhất trước; giới hạn 50 loại mục cũ nhất; không giữ mục đã bị Windows xóa.
- Thời gian tương đối: 0s→"now", 59s, 5m, 2h, hôm qua, tuần trước; chạy với đồng hồ giả (tiêm `now`).
- Chặn app: `blocked_apps` lọc đúng theo AUMID, không phân biệt hoa thường.
- Cắt chuỗi: tiêu đề/nội dung rất dài, rỗng, có xuống dòng, Unicode tiếng Việt, emoji (không cắt giữa cặp surrogate).
- Cờ chưa đọc: mới = chưa đọc, bấm = đã đọc, tab mở không tự đánh dấu hết.
- Config: file cũ có `task_manager` → thay bằng `notifications`, giữ thứ tự, log một lần; `[notifications]` thiếu key → mặc định; giá trị sai → báo lỗi cấu hình theo cơ chế hiện có.
- Manifest: Identity (Name, Publisher, ApplicationId) trong `AppxManifest.xml` khớp phần `<msix>` nhúng trong exe.
- Quyền: ánh xạ Allowed/Denied/Unspecified/không có identity sang đúng trạng thái giao diện (hàm thuần).

**Kiểm tra tay trên máy Ken (checklist):**
1. Bật tab trong Settings, cấp quyền trong hộp thoại Windows → danh sách hiện thông báo thật (gửi từ Teams/Chrome/PowerShell `New-BurntToastNotification` hoặc Settings > Notifications > "Send test"). Thêm bớt tab không cần khởi động lại.
2. Thông báo mới xuất hiện trong ≤2 giây khi panel mở; Island toast hiện khi panel đóng; không hiện khi đang toàn màn hình.
3. Dismiss "x" xóa cả trong Action Center; Clear all hỏi xác nhận; bấm hàng mở đúng app.
4. Từ chối quyền → trạng thái Permission needed → mở Windows settings; bật lại → danh sách trở lại không cần khởi động lại Margin.
5. Tắt tab → ngừng theo dõi (kiểm tra bằng log/Process Explorer: không còn handle/luồng mới, RAM về mức nền).
6. Bản zip portable và máy chưa đăng ký package: tab Unavailable, không crash, không đòi admin.
7. Gỡ cài đặt gỡ package và cert; cài lại lần hai không lỗi `0x80073CF9`.
8. **Ma trận hiển thị:** Dark/Light × Frosted/Liquid/Solid × DPI 100%/125% (ảnh ui-gallery cho cả 5 trạng thái: Loading, Empty, Permission needed, Unavailable, danh sách có cả mục chưa đọc và hàng dài). Chữ đọc được trên nền sáng/tối, vạch Ink Red thấy rõ, không có nền đặc đè lên Glass, Liquid không lỗi khi smart-hide.
9. **Hai màn hình:** mở panel trên màn phụ, toast Island đúng màn hình, panel không tràn work area.
10. Không ghi nội dung thông báo vào log hoặc đĩa (grep log sau phiên thử; `app_name` cũng không log ở mức info).
11. Khóa máy/chuyển người dùng: danh sách xóa khỏi bộ nhớ và không vẽ nội dung.
12. Truy cập bàn phím và đọc màn hình: Tab/Enter/Esc, độ tương phản chữ muted đạt mức hiện dùng của dự án.

**Ngân sách tài nguyên:** RAM nền hiện ~23-25 MB; Notifications tab bật không được thêm quá ~3 MB và tắt tab phải trả về mức nền; CPU nhàn rỗi 0% khi không có thông báo (không poll nếu `NotificationChanged` hoạt động; nếu phải poll thì 3 giây, chỉ khi tab bật).

**Cổng chất lượng:** toàn bộ unit test xanh, clippy `-D warnings`, không còn tham chiếu `TaskManager` ngoài Dock, DESIGN và README đã cập nhật, không có code chết (`TIMER` 0x4e18 đã gỡ khỏi `app.rs`).

## 10. Rủi ro
- NS0 thất bại hoặc `NotificationChanged` không hoạt động (nặng nhất; có cổng).
- Cert tự ký và quyền admin → AV/SmartScreen, người dùng portable không dùng được.
- Quyền riêng tư: nội dung thông báo nhạy cảm; chỉ giữ trong bộ nhớ, không log, xóa khi tắt tab/khóa máy.
- `ClearNotifications` xóa của mọi app, nên bắt buộc xác nhận.
- Đảo quyết định cũ "không MSIX" nên phải ghi rõ trong `MIGRATION_PLAN.md`.
