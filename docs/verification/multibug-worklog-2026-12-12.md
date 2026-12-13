# Nhật ký: benchmark multi-bug và cải thiện fasttest (2026-12-12)

Tóm tắt: sandbox đã chặn được việc agent chép code gốc. Sau đó, với 30 cặp hợp lệ (run 7), fasttest thắng rõ trên hugo (−42% token, thắng cả 10/10 cặp). Trên httpx và immer, hai bên ngang nhau trong mức nhiễu. Tôi đã sửa thêm hai chỗ trong output dựa trên trace của model. Run 8 đang chạy để đo hai chỗ sửa đó. Chưa có gì được commit hay push.

## 1. Kết quả cũ bị nhiễm, đã làm lại phép đo

- Đọc transcript của run 1 và run 2 thì thấy agent không đọc test output mà đi diff với bản gốc: snapshot trong `/tmp/fasttest-wild/snapshots/`, bản httpx trong site-packages của uv tool, sdist tải về. Số trial bị nhiễm: 9/18 bên bare, 5/18 bên fasttest. Vì vậy số liệu run 1/2 **không dùng để so hai arm được** (đã ghi vào `bench.md`).
- Thêm sandbox `bwrap` vào `benches/live/harness.py`:
  - Ẩn `/tmp` và `$HOME`, chỉ chừa một whitelist (`.pi/agent`, `.nvm`, `.local/bin`, interpreter của uv, …). Venv mount chỉ đọc.
  - Cắt mạng: `curl`/`wget` là stub, git chỉ cho `file://`, Go/pip/uv/npm chạy offline. Không dùng biến proxy vì proxy chết làm hỏng chính test của httpx.
  - Mỗi bản ghi có thêm trường `contamination`, đếm số lệnh cố tìm bản code khác.
- Đã kiểm tra live: curl bị chặn, git https bị chặn, npm báo ENOTCACHED, snapshot không còn nhìn thấy, pytest và pi vẫn chạy được.
- Bỏ run 5 (proxy chết + venv hỏng) và run 6 (chạy dở, binary cũ).

## 2. Sửa harness (chỉ phần đo, không đụng sản phẩm)

- `--max-turns` và `--timeout` chỉnh được; từ run 7 không còn giới hạn 25 turn nữa (để 100 turn, 900 s).
- Chạy song song 2–4 worker, mỗi worker một port httpx riêng, có load guard.
- Sửa hai lỗi đếm sai:
  - `cat vitest.config.ts` bị tính là chạy test thô (raw_fb). Đã thêm `(?!\.)` vào regex.
  - Đường dẫn trial `/tmp/fasttest-wild/...` có chữ "fasttest" nên mọi lệnh `cd <trial> && ...` đều bị tính là gọi fasttest. Giờ chỉ tính khi `fasttest` là tên lệnh.

## 3. Sửa và cải thiện fasttest (ADR-036)

Đều có test và đã ghi trong `docs/decisions/ADR.md`.

| Thay đổi | Lý do (lấy từ trace) |
|---|---|
| Gom lỗi theo nguyên nhân, liệt kê mọi nguyên nhân dưới `more causes:` | Model không thấy hết các bug khi có hàng chục nhóm lỗi |
| quicktest của Go: ghép `got:` / `want:` với giá trị, bỏ `stack:` | Trên hugo trước đây giá trị mong đợi bị cắt mất |
| `fasttest detail` in thân lỗi và dòng `args:` | Xem chi tiết một nhóm không phải đọc raw |
| Giới hạn độ dài tên test trong `fasttest failures` | Tên test dài làm mỗi trang chỉ hiện được 2 nhóm |
| **Bug fix:** `fasttest rerun` với vitest 3 / jest trả về `no_tests` | Pattern `-t` chỉ khớp cách ghép tên của vitest 5. Đã sửa, kiểm tra trên vitest 3.2.6: khớp 2/2 |
| **Mới:** dòng `from:` khi `src:` trỏ vào hàm chỉ để throw | Trên immer, `src:` trỏ vào `die()` trong `errors.ts`, nên model đi đọc file không liên quan. Giờ có thêm `from: src/core/immerClass.ts:135 \| } else die(1, base)` |
| **Mới:** dòng `test:` kèm code của test, gồm cả `with pytest.raises(...)` | Trên httpx, model mất hơn 13 turn vì không biết test đang chờ `UnsupportedProtocol` |

`scripts/verify.sh`: **pass, 450 test** (chạy sau tất cả các thay đổi trên, có chạy `igl fmt`).

## 4. Kết quả run 7 (sandbox, 10 rep mỗi task, 30 cặp, cả 60 trial đều pass)

| task | arm | turns (median) | tokens (median) |
|---|---|---:|---:|
| httpx | bare | 26.0 | 628k |
| httpx | fasttest | 23.5 | 585k |
| hugo | bare | 13.0 | 241k |
| hugo | fasttest | **11.0** | **140k** |
| immer | bare | 17.0 | 500k |
| immer | fasttest | 19.0 | 568k |
| tất cả | bare | 17.0 | 421k |
| tất cả | fasttest | 15.5 | 310k |

- Tính trên 30 cặp: tokens −74k nhưng p = 0.48, nên **chưa có ý nghĩa thống kê**.
- Số cặp fasttest tốn ít token hơn: hugo 10/10, httpx 5/10, immer 4/10.

## 5. Vì sao chưa "mạnh hơn rất nhiều lần"

- Riêng phần output test thì fasttest đã nhỏ hơn bare 2–7 lần (ký tự mỗi trial):

  | task | bare | fasttest |
  |---|---:|---:|
  | httpx | 22k | 11k |
  | hugo | 29k | 4k |
  | immer | 34k | 15k |

- Nhưng phần lớn token đến từ việc model tự `cat`/`sed` source (khoảng 100k ký tự mỗi trial trên httpx và immer). Thêm vào đó, mỗi turn gửi lại toàn bộ context. Vì vậy tổng token đi theo số turn, còn số turn phụ thuộc việc model tìm ra bug khó nhanh hay chậm: `is()` trong immer, `is_absolute_url` trong httpx. Cả hai arm đều mất 5–20 turn ở đó.
- Đã thử fault localization dựa trên coverage (SBFL, Ochiai, chạy offline trên httpx), kết quả không đạt nên bỏ:

  | bug | dòng lỗi thật đứng thứ |
  |---|---|
  | `"True"` | #1 (vốn đã rõ từ message) |
  | `unquote` | #27–72 |
  | `is_absolute_url` | #226 |

## 6. Đang chạy và còn lại

- **Run 8** (binary mới có `from:`/`test:`, 60 trial): log ở `/tmp/readme-img/run8.log`, kết quả ở `benches/perf/results/2026-12-12/multibug/mb8_live.jsonl`. Chạy xong sẽ phân tích cặp, trace lại và ghi vào `bench.md`.
- README và `.github/assets/multibug.svg` vẫn đang dùng run 1/2 bị nhiễm. Cần vẽ lại từ run 7 và run 8, rồi **cho bạn xem trước** khi commit.
- Disk còn khoảng 9 GB. Đã xoá thư mục trial của run 7 và các bản copy để kiểm tra.
- **Chưa commit, chưa push.** Chờ bạn duyệt.

## File đã đổi (chưa commit, nhánh `perf/ab-funnel`)

- Sản phẩm:
  - `crates/fasttest/src/service/{render.rs,read.rs,excerpt.rs}`
  - `crates/fasttest/src/adapters/{vitest.rs,jest.rs}`
  - `crates/fasttest/tests/cli_contract/main.rs`
- Tài liệu:
  - `docs/decisions/ADR.md` (ADR-036)
  - `docs/verification/bench.md`
  - `docs/integrations/AGENTS.snippet.md`
  - file này
- Benchmark:
  - `benches/live/{harness.py,preflight.py,tasks_multibug.json}`
  - `benches/perf/results/2026-12-12/multibug/`
- README:
  - `README.md`
  - `.github/assets/{gold,live,multibug}.svg` (multibug cần vẽ lại)

## 2026-12-13: runs 12 and 12c, where the tokens go, and an SBFL probe

- Run 12 (hugo, immer) and the clean click rerun (`mb12c`) are recorded in `bench.md`. click is at parity: 0.93×, 4/10 pairs.
- Tool-result characters per trial (median, runs 12 and 12c). In the fasttest arm the test output is now small, and reading source is 75–93% of what the agent reads, so test output is no longer what limits savings:

| task | bare test output | fasttest test output | bare source reads | fasttest source reads |
|---|---:|---:|---:|---:|
| click | 15.8k | 3.8k | 42k | 58k |
| hugo | 20.3k | 3.8k | 50k | 39k |
| immer | 33.9k | 9.3k | 114k | 97k |

- Probe: spectrum-based fault localization (Ochiai over coverage.py per-test contexts) on mutated click. It took 1.5 s versus 0.9 s without coverage. Two of the three mutated lines rank in the top 13 lines (types.py:605 at #6, formatting.py:74 at #13). The third (shell_completion.py:499) is outside the top 25, because passing tests also run it. Nothing in fasttest uses this yet; it would need an ADR and a coverage tool in the user's environment.

## Why "several times fewer total tokens than bare" is out of reach for hugo

The oracle arm (`2026-12-12/oracle/`) tells the agent the exact file, line and nature of every bug. No test tool can give more information without giving the fix. On hugo, the 4 oracle trials used 88k, 106k, 115k and 123k tokens over 8–10 turns. Bare used 210–248k (median per run, runs 9–12). Taking the cheapest oracle trial, the best ratio any tool could reach on hugo is 248k / 88k ≈ 2.8×; on medians it is about 2×. fasttest is at 1.7–1.8× (122–149k). Most of the remaining cost is fixed: reading the files, editing, and running the tests again, which the oracle agent pays too. immer (oracle 39–162k, bare 655–768k) and httpx (oracle 19–49k) have more headroom. Runs 9–13 found no information fasttest can add that moves the click or hugo agents closer to the oracle.

## 2026-12-13: click and httpx removed

The click and httpx results were deleted at the maintainer's request. Their numbers above have no data behind them any more. `bench.md` covers hugo and immer only.
