# khobot (Rust, Minecraft 1.19.2, offline mode)

## Cách 1 (nhẹ nhất trên điện thoại): build bằng GitHub Actions
Push thư mục này lên repo GitHub -> tab Actions -> tải artifact `khobot-android-armv7`.
Trong Termux (đã chạy `termux-setup-storage`, giải nén artifact trong Download):

    cp ~/storage/downloads/khobot ~/ && chmod +x ~/khobot
    cd ~ && ./khobot config.json

## Cách 2: build ngay trong Termux (tốn thêm dung lượng cho trình biên dịch)

    pkg install rust
    cargo build --release
    cp target/release/khobot ~/
    cargo clean && pkg uninstall rust && apt autoremove

## Lệnh trong bot
.mine .stopmine .stats .sync .rescan .behind <off|fallback|always> .quit
Dòng khác được gửi lên server dưới dạng chat/lệnh.

Chạy nền: `termux-wake-lock` rồi chạy trong `tmux`.

## Cấu hình thêm
Xem `config.example.json`.
- `autoMine.holdDig` (mặc định true): đào nối tiếp, không nghỉ giữa các block.
- `autoMine.extraTargets`, `autoMine.maxTargets` (4), `behindMode`: `always` lấp chỗ trống bằng block phía sau, `fallback` chỉ dùng khi mục tiêu chính đều trống, `off` tắt.
- `stats.dropMultiplier`: hệ số theo khoá, vd `{"diamond": 2}`. Mặc định 1. Chỉ đặt khi số trong `/kho` thấp hơn số đồ thực nhận.
- `stats.chatReport`: vd `"/msg TenAcc {report}"`. Để trống thì không gửi chat.
