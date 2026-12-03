# SnipRust

Windows Snipping Tool gọn nhẹ viết bằng Rust — giao diện sáng giống Snipping Tool Windows 11, bổ sung **ghi chữ tiếng Việt** và **đánh số thứ tự tự động (`1, 2, 3...`)**.

## Tính năng chính

- **Phím tắt toàn cục `PrtScr`**: Chụp vùng màn hình bất cứ lúc nào (chặn trước Snipping Tool mặc định của Windows), hỗ trợ chế độ chạy nền `--background`.
- **Luồng nhanh, không rác ổ đĩa**: `Ctrl+C` copy ảnh đã chú thích vào Clipboard và ẩn về nền; `Esc` bỏ ảnh và ẩn về nền; `Ctrl+S` lưu PNG khi cần.
- **Đầy đủ công cụ chú thích**:
  - `R` Hình chữ nhật, `O` Tròn/Oval, `L` Đường thẳng, `A` Mũi tên (có Fill / Outline / độ dày nét)
  - `P` Bút vẽ, `H` Bút dạ quang
  - `T` Ghi chữ tiếng Việt (có nền mờ dễ đọc, double-click để sửa)
  - `N` Đánh số thứ tự `1, 2, 3...` tự tăng (tự lùi số khi Undo)
  - `Q` Quét chữ (Windows OCR offline), chọn/copy chữ, khoanh vùng quét & dịch đè lên ảnh kiểu Google Lens
  - `V` Chọn / kéo di chuyển / `Del` xóa, `Ctrl+Z` / `Ctrl+Y` hoàn tác, `Ctrl + Cuộn chuột` zoom

## Build & Chạy (Windows)

Yêu cầu: Rust toolchain (`x86_64-pc-windows-gnu` + MinGW/WinLibs, hoặc `x86_64-pc-windows-msvc`).

```powershell
cargo test
cargo build --release
.\target\release\snip_rust.exe
```

## Cấu trúc dự án

- `src/main.rs` — Giao diện `eframe/egui`, overlay chọn vùng và thanh công cụ
- `src/capture.rs` — Chụp màn hình Windows GDI (`BitBlt` + `GetDIBits`, Per-Monitor DPI V2)
- `src/hotkey.rs` — Hook phím `PrtScr` (`WH_KEYBOARD_LL`) và cơ chế 1 tiến trình
- `src/lens.rs` — Nhận diện chữ Windows WinRT OCR (hỗ trợ `TextAngle` & khoanh vùng) và dịch qua WinHTTP
- `src/model.rs` — Mô hình chú thích, hit-test, Undo/Redo, đánh số tự động
- `src/render.rs` — Render ảnh xuất sắc nét bằng `tiny-skia` + `ab_glyph`
- `build.rs` — Tạo và nhúng icon ứng dụng vào file `.exe`
