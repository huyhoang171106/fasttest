# Form đăng ký SEAPP năm 2026

Email: 24520554@gm.uit.edu.vn

Tên sản phẩm (dự kiến): fasttest

Thể loại: Desktop app (Windows, MacOS, Linux, …) (hoặc chọn Other: CLI / MCP Developer Tool)

Nền tảng (Platform): Desktop app (Linux / Ubuntu) (có thể mở rộng đa nền tảng qua CLI)

## Mô tả ngắn gọn về mục tiêu của ứng dụng (giúp ai? làm gì?)

`fasttest` giúp lập trình viên và AI coding agent chạy lệnh test, build và lint (Rust, Go, Python, JS/TS, JVM, .NET) nhanh hơn và đỡ tốn ngữ cảnh hội thoại. Thay vì đẩy hàng chục đến hàng trăm KB log thô vào khung chat, công cụ trả về bản tóm tắt có cấu trúc tối đa 4 KiB, gom nhóm các lỗi trùng lặp và giữ nguyên vị trí `file:line`. Toàn bộ log gốc vẫn được lưu lại để tra cứu khi cần, và hệ thống không báo pass nếu chạy thiếu test.

## Công nghệ sử dụng

- Ngôn ngữ chính: Rust (workspace gồm 4 crate: `fasttest-core`, `fasttest-exec`, `fasttest-store`, `fasttest`, không dùng `unsafe`)
- Giám sát tiến trình và hệ thống: `rustix`, `pidfd`, process group, tùy chọn cách ly `cgroup v2` (`systemd-run`)
- Lưu trữ và chỉ mục: SQLite (WAL mode) kết hợp lưu log thô theo từng phiên chạy (ULID)
- Giao thức tích hợp AI: MCP (Model Context Protocol) qua stdio server và CLI xuất JSON theo schema cố định
- Thành phần tùy chọn: Go sidecar (`fasttest-trim` / `trim-2`) hỗ trợ xếp hạng nhóm lỗi
- Hệ sinh thái adapter: `cargo`, `nextest`, `igl`, `go test`, `pytest`, `vitest`, `jest`, `tsc`, `eslint`, `ruff`, `clippy`, `maven`, `gradle`, `dotnet`, `playwright`

## Mô tả ngắn gọn các tính năng chính của ứng dụng

- Bọc và chạy thống nhất các lệnh test, build, lint đa ngôn ngữ qua CLI và MCP stdio server
- Rút gọn log lỗi dài thành tóm tắt có cấu trúc (tối đa 4 KiB), gom nhóm theo fingerprint và giữ nguyên vị trí `file:line` cùng thông báo lỗi gốc
- Lưu toàn bộ `stdout`/`stderr` vào SQLite WAL và thư mục run để tra cứu chi tiết (`failures`, `detail`, `raw`) khi cần
- Kiểm chứng kết quả theo bảng chân lý V1: chặn báo pass giả khi sót doctest, bỏ qua test hoặc log bị cắt vượt ngưỡng
- Chọn lọc chạy lại phần bị ảnh hưởng (`--affected`) dựa trên hash cây mã nguồn (`git ls-files`) và đồ thị phụ thuộc
- Giám sát tiến trình an toàn: leo thang tín hiệu (`SIGINT` -> `SIGTERM` -> `SIGKILL`), dọn tiến trình mồ côi, giới hạn dung lượng output và cách ly `cgroup v2`
- Tự động che secret và token từ biến môi trường hoặc regex trước khi lưu trữ và hiển thị
- Hỗ trợ `rerun` chỉ chạy lại các test bị lỗi ở lần chạy trước

## Thông tin học phần và nhóm thực hiện

Đồ án/Sản phẩm thuộc môn học nào?: `[Điền tên môn học, VD: SE104 - Nhập môn Công nghệ phần mềm, hoặc "Không có"]`

Giảng viên hướng dẫn (nếu có): `[Điền họ tên GVHD hoặc để trống]`

Danh sách thành viên nhóm (từ 1 - 6 người):
`[Họ và tên] - [Lớp] - 24520554 - [SĐT]`
`[Thêm thành viên nếu có, tối đa 6 người, nhóm trưởng để đầu tiên]`
