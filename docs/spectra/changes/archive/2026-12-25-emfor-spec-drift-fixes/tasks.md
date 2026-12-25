## 1. 啟動檢查訊號、略過警告與測試

- [x] 1.1 實作 Report skipped start-time verification and guard SIGHUP 與 Skipped start-time store check logs a warning：在 `crates/emfor-daemon/src/store.rs` 讓無法複製 `<path>.verify` 或無法取得 writer lock 的情況記錄明確的 `Skipped` 原因並於 `Store::open` 印出 warning，並抽出 `verify_cpu_limit` 與 `verify_wait_limit` 純函式補單元測試；在 `crates/emfor-daemon/src/cli.rs` 的 `verify_store_before_start` 期間暫時忽略 `SIGHUP` 避免提前終止行程。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-daemon --lib -- store::tests::'` 通過。

## 2. HTTP `ca_file` 錯誤前綴與 Peer 靜默成員 Log

- [x] 2.1 實作 Preserve `ca_file: ` prefix in HTTP client build failures：修改 `crates/emfor-daemon/src/checker/http.rs` 的 `build_failure`，使已以 `ca_file: ` 開頭的錯誤不再前置 `cannot build http client: `，並新增單元測試。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-daemon --lib -- checker::http::'` 通過。
- [x] 2.2 實作 Distinguish silent recovery from offline removal in `quorum::update_silent` 與 Silent checker log distinguishes recovery from going offline：修改 `crates/emfor-daemon/src/quorum.rs` 的 `update_silent`，僅在成員仍在線且仍被指派時記錄 `sends results for service ... again`，離線或不再追蹤時改記清楚的訊息，並補單元測試涵蓋兩種情況。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-daemon --lib -- quorum::tests::'` 通過。

## 3. 手冊與規格文字同步及最終驗證

- [x] 3.1 實作 Sync manuals ch11, ch18, and reachable-page wording in `state-store`：更新 `docs/manual/18-config-reference.md` 與 `docs/manual.zh_TW/18-config-reference.md`（補上 `[metrics] allow` 與重啟說明）、`docs/manual/11-peer-groups.md` 與 `docs/manual.zh_TW/11-peer-groups.md`（「本機時鐘不對」補上「全部偏同一方向」），並更新 `docs/spectra/specs/state-store/spec.md` 的三個損壞情境為可達頁面描述。驗證：逐項內容審閱確認與程式碼及既有測試一致。
- [x] 3.2 [after: 1.1, 2.1, 2.2, 3.1] 執行不帶參數的 `tools/docker-test.sh`（fmt、clippy、全部測試與 doc test）。驗證：結束碼為 0。
