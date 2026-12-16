# Kế hoạch Lyrics Motion theo dòng (Island Music Tab)

> **Trạng thái:** Đang chờ duyệt kế hoạch & chốt các quyết định mở. Chưa viết code triển khai.

## 1. Hiện trạng mã nguồn

- **Fetch & đồng bộ lyric** ([src-tauri/src/lyrics.rs](src-tauri/src/lyrics.rs)):
  - `refresh(media)` chỉ chạy khi `island::tab_active() == Some(PanelId::Music)` và `config.island.lyrics == true` (mặc định tắt). Truy vấn bất đồng bộ trên thread `margin-lyrics` tới `lrclib.net/api/search`, cache tối đa 64 bài theo `(title, artist)` dưới dạng chuỗi LRC thô.
  - `lines_at(synced, position_ms)` hiện parse lại toàn bộ chuỗi `[mm:ss.xx] text` mỗi lần vẽ, dùng `partition_point(|(ts, _)| *ts <= position_ms)` và chỉ trả về `Lyric::Lines(current, next)` (2 chuỗi, không có chỉ số dòng hay dòng trước/sau).
- **Nguồn timing & nhịp vẽ lại** ([src-tauri/src/island.rs](src-tauri/src/island.rs)):
  - `IslandRuntimeState::current_display_position_ms(now_ms)` ngoại suy vị trí phát liên tục theo đồng hồ đơn điệu (`position_synced_at_ms` + `playback_rate`) khi đang `Playing`, đứng yên khi `Paused`.
  - `paint_music_tab(...)` gọi `lyrics::current(position_ms)` rồi truyền vào `music::paint(...)`, đặt one-shot timer `MUSIC_FRAME_TIMER_ID` (`3099`) theo `music::frame_ms(&input)`: `33 ms` khi Windows bật animation và đang phát có `duration_ms > 0` (cho sóng seek / hiệu ứng nhấn nút), `1000 ms` khi tắt animation và đang phát, `None` khi pause/idle.
- **Vẽ lyric & số dòng hiện tại** ([src-tauri/src/ui/panels/music.rs](src-tauri/src/ui/panels/music.rs)):
  - **Island (pill thu gọn 190×28 và hover card 360×160):** hiện **0 dòng** lyric (chỉ hiển thị ảnh bìa, tiêu đề, nghệ sĩ · app, thanh tiến độ và nút điều khiển).
  - **Island Panel → Music tab (540×260 DIP):** hiện **2 dòng** trong vùng cố định `LYRIC_H = 44.0` DIP (`y = times.y + 24.0`, rộng `WIDTH = 508.0`):
    - Dòng hiện tại: `Inter Bold 14px`, màu `pal.ink`, cao `20px`, `single_line()` căn giữa.
    - Dòng kế tiếp: `Inter Regular 12px`, màu `pal.text_muted`, cao `18px`, `single_line()` căn giữa.
  - Khi đổi dòng, text thay tức thì không có chuyển động, không có clip mép trên/dưới, và chưa hỗ trợ wrap dòng dài.

---

## 2. Thiết kế chuyển động lyric

- **Dữ liệu & cache LRC (`src-tauri/src/lyrics.rs`):**
  - Parse LRC **một lần khi lưu cache** thành `Arc<Vec<SyncedLine>>` (gồm `timestamp_ms: u64`, `text: String`) để tránh parse lại ở 30 FPS.
  - Mở rộng `Lyric::Lines` (hoặc struct `LyricWindow`) mang thêm `track_hash`, `index: Option<usize>` và cửa sổ các dòng lân cận (`prev`, `current`, `next`, `after_next`) để vẽ khối cuộn mượt.
- **Bố cục & số dòng:**
  - Giữ tối đa **2 dòng** nếu hiển thị trong Island; trong **Island Panel → Music tab**, mặc định giữ cửa sổ 2 dòng trong băng lyric (hoặc mở rộng hiện thêm dòng trước/sau — xem mục Quyết định còn mở).
  - Đo chiều cao thực tế từng dòng bằng `Painter::measure_text` với `TextOptions { wrap: true, .. }` ở chiều rộng `WIDTH` (508 DIP) để tính đúng khoảng cuộn `delta_y` theo pixel kể cả khi dòng dài wrap nhiều dòng.
- **Chuyển động cuộn & độ sáng/đậm (100% token Ink):**
  - Thời lượng: **`280 ms`** (trong khoảng `250–300 ms`), đường cong **ease-out cubic**: `ease(t) = 1.0 - (1.0 - t)^3`.
  - Cuộn cả khối theo pixel từ `offset_y = +line_step_px` về `0.0` (chuyển động lên mượt).
  - Clip cứng mép trên và mép dưới vùng lyric bằng Direct2D `PushAxisAlignedClip` / `PopAxisAlignedClip` (thêm helper `Painter::with_clip(rect, ...)` trong `src-tauri/src/ui/draw.rs` — nhẹ hơn `PushLayer`).
  - Màu sắc chỉ dùng token Ink (`pal.ink`, `pal.text_muted`, `with_alpha`):
    - Dòng cũ (cuộn thoát mép trên): mờ dần từ `pal.ink` → `with_alpha(pal.text_muted, 0.0)`.
    - Dòng mới (vào vị trí hiện tại): sáng dần từ `pal.text_muted` → `pal.ink` (dùng cùng font metrics khi đang cuộn hoặc chuyển đậm gọn ở đầu pha để tránh nhảy dòng do đổi bề rộng glyph).
    - Dòng kế tiếp (từ dưới lên): hiện dần từ `with_alpha(pal.text_muted, 0.0)` → `pal.text_muted`.
- **Seek, tua nhanh, đổi bài:**
  - `LyricMotionState` theo dõi `(track_id, last_index, last_position_ms, scroll_from_px, started_at_ms)`.
  - **Nhảy thẳng (snap, không cuộn)** khi:
    - Đổi bài (`track_id` khác) hoặc mới nhận lyric lần đầu.
    - Seek ngược (`new_index < last_index`) hoặc nhảy cách nhiều dòng (`new_index > last_index + 1`).
    - Nhảy thời gian đột ngột `|position_ms - last_position_ms| > 1500 ms` (tua nhanh / kéo thanh seek).
    - Windows tắt Animation effects (hoặc chế độ `Default` nếu giữ opt-in).
  - Chỉ kích hoạt cuộn mượt khi tiến tự nhiên đúng 1 dòng (`new_index == last_index + 1`).

---

## 3. Tôn trọng Windows Animation effects & quy tắc Opt-in

- Khi Windows tắt **Animation effects** (`!crate::ui::system_animations_enabled()`): luôn đổi dòng tức thì như hiện tại, không đặt timer chuyển dòng.
- Theo `.claude/DESIGN_FROZEN.md` mục *States and motion*, motion mới mặc định là **opt-in** trong `Settings → Appearance → Motion` (giữ `Default` như hiện tại), trừ khi chủ sở hữu duyệt đổi hành vi `Default`. Xem mục **Quyết định còn mở** bên dưới.

---

## 4. Hiệu năng & quản lý timer

- Parse LRC một lần khi cache xong, không cấp phát/parse lại chuỗi theo từng frame.
- Tái sử dụng nhịp timer hiện có (`MUSIC_FRAME_TIMER_ID` / `AnimationClock`): chỉ yêu cầu frame `33 ms` trong đúng `280 ms` chuyển dòng khi **đủ 4 điều kiện**:
  1. Island Panel đang mở ở tab Music (`tab_active() == Some(PanelId::Music)`).
  2. Lyric đang bật và có lyric đồng bộ.
  3. Island đang hiển thị (không bị ẩn bởi `smart_hide` hay fullscreen).
  4. Transition đang chạy (`elapsed < 280 ms`).
- Dừng timer và reset `LyricMotionState` ngay khi đóng tab (`close_tab`), chuyển tab khác, Island ẩn/`smart_hide`, hoặc chuyển sang `Paused`/`Idle` → **không tăng CPU khi idle**.

---

## 5. Checklist triển khai theo mốc

### Mốc 0 — Kế hoạch & chốt quyết định
- [x] Đọc `AGENTS.md`, `CLAUDE.md`, `.claude/DESIGN_FROZEN.md`, `DESIGN.md` và mã lyric hiện tại.
- [x] Ghi kế hoạch vào `LYRICS_MOTION_PLAN.md` (commit riêng chỉ tài liệu).
- [ ] Chốt 3 quyết định mở với Ken (opt-in vs mặc định, số dòng/chiều cao Panel Music, wrap dòng dài).

### Mốc 1 — Dữ liệu LRC & máy trạng thái chuyển động
- [ ] Tạo nhánh riêng từ `main` (ví dụ `feat/lyrics-motion`).
- [ ] Chuyển cache trong `src-tauri/src/lyrics.rs` sang `Arc<Vec<SyncedLine>>` (parse 1 lần) và trả về cửa sổ dòng kèm `index` + `track_id`.
- [ ] Cài đặt `LyricMotionState` thuần logic (tính `offset_px` theo `ease_out_cubic`, chiều cao dòng thực tế khi wrap, snap khi seek/tua nhanh/đổi bài/tắt animation).
- [ ] Thêm helper `Painter::with_clip` (`PushAxisAlignedClip` / `PopAxisAlignedClip`) trong `src-tauri/src/ui/draw.rs`.

### Mốc 2 — Vẽ lyric cuộn mượt & quản lý timer
- [ ] Cập nhật `src-tauri/src/ui/panels/music.rs` vẽ khối lyric có clip mép trên/dưới, cuộn pixel mượt `280 ms`, nội suy màu/độ mờ hoàn toàn bằng token Ink.
- [ ] Cập nhật `music::frame_ms` và `island.rs` (`close_tab`, ẩn/`smart_hide`) để dừng timer ngay khi hết transition hoặc khi Island ẩn.
- [ ] (Nếu chốt opt-in) Thêm khóa config trong `src-tauri/src/config.rs` và điều khiển tương ứng trong `Settings → Appearance → Motion` (`src-tauri/src/settings.rs`).

### Mốc 3 — Kiểm thử & Gallery
- [ ] Unit test: parse/cache LRC; tính vị trí cuộn pixel cho dòng đơn & dòng wrap; nhảy tức thì khi seek ngược, tua nhanh (`> 1500 ms`), nhảy nhiều dòng, đổi bài, tắt animation; tự dừng sau `280 ms`.
- [ ] Bổ sung trạng thái giữa chuyển dòng (`t = 0.45`, gồm dòng dài wrap) vào `music-tab-100.png` và `music-tab-125.png` trong `src-tauri/src/ui/gallery.rs` (Dark & Light).
- [ ] Kiểm tra ảnh gallery ở 100% và 125% DPI.

### Mốc 4 — Gate phát hành & đồng bộ đặc tả
- [ ] Chạy `cargo clippy --workspace --all-targets -- -D warnings`.
- [ ] Chạy `cargo test --release --workspace`.
- [ ] Live test trên cả hai màn hình (100% và 125% DPI) với bài có lyric đồng bộ: phát liên tục qua nhiều dòng, dòng dài wrap, seek tới/lui, đổi bài, tắt/bật Windows Animation effects, ẩn bằng `smart_hide`, kiểm tra CPU idle.
- [ ] Cập nhật `.claude/DESIGN_FROZEN.md` (giữ `STATUS: FROZEN`) và `DESIGN.md` trong cùng commit triển khai.
- [ ] Merge vào `main` local, `cargo build --release --workspace`, restart Margin bằng `scripts/restart.ps1`, không push, dọn worktree đã tạo.

---

## 6. Quyết định còn mở (cần Ken chốt trước khi code)

1. **Opt-in hay hành vi mặc định mới?**
   - Theo quy tắc `Motion is opt-in` trong `.claude/DESIGN_FROZEN.md`, có cần thêm option trong `Settings → Appearance → Motion` (với `Default` = đổi dòng tức thì như hiện tại), hay Ken duyệt cho lyric cuộn mượt là **hành vi mặc định mới** (vẫn tự đổi tức thì khi Windows tắt Animation effects)?
2. **Số dòng & chiều cao Music tab trong Island Panel:**
   - Giữ nguyên chiều cao Panel Music **`260px`** (cửa sổ lyric 2 dòng, dòng cũ cuộn thoát mép trên), hay cho phép tăng nhẹ chiều cao Panel Music (khoảng `288–296px`) để hiện thêm **dòng trước (mờ)** tạo cảm giác 3 dòng?
3. **Xử lý dòng lyric dài:**
   - Cho phép **wrap tối đa 2 dòng** (đo chiều cao động để cuộn đúng pixel, tránh cắt chữ), hay giữ 1 dòng cắt ellipsis như hiện tại?
