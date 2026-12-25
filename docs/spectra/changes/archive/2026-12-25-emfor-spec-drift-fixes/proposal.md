## Why

近期針對已生效 spec 與程式碼的對照審閱發現了幾個尚未修正的小問題（在 `6d9eb50` 仍存在）：啟動前 store 檢查期間收到 `SIGHUP`/`SIGTERM` 會直接結束、檢查被跳過（無法建立副本或拿不到 writer lock）時沒有警告、`http` 檢查的 `ca_file` 錯誤訊息多了一段前綴、靜默成員離線時 log 誤報「又開始送結果」，以及中英文手冊第 11、18 章與 `state-store` spec 文字尚未同步。一次收斂這批問題後即可乾淨地準備下一個 patch release。

## What Changes

- **啟動檢查訊號與警告（`store.rs` / `cli.rs`）**：
  - 在 `verify_store_before_start` 執行期間暫時忽略或延後 `SIGHUP`，避免 systemd 將啟動檢查期間的 `SIGHUP` 當成正常結束而不重啟。
  - `exercise_on_copy` 無法建立副本（例如磁碟滿、無權限）或 `verify_existing` 無法取得 writer lock 時，改以明確的 `Skipped` 結果記錄並在 `Store::open` 取得 logger 後輸出警告（不再默默當作 `Intact`）。
  - 補齊 CPU 上限計算（`10s + size / 20 MiB`）與牆鐘等待上限（`3 × limit`）的單元測試。
- **`http` 檢查 `ca_file` 錯誤前綴（`checker/http.rs`）**：
  - 當 `reqwest::Client::builder()` 或 CA 載入回傳的原因已以 `ca_file: ` 開頭時，`build_failure` 不再前置 `cannot build http client: `，使其符合 `network-checks` / `http` 規格要求。
- **Peer 靜默成員離線／離開 log（`quorum.rs`）**：
  - `update_silent` 移除不再追蹤的 `(service, member)` 時，若該成員是因為離線（不在 live 集合）或不再被指派而離開，不再印出 `member <m> sends results for service <s> again`，改為明確區分「恢復送結果」與「成員離線／不再追蹤」。
- **文件與既有 spec 文字同步**：
  - 更新 `docs/manual/18-config-reference.md` 與 `docs/manual.zh_TW/18-config-reference.md`：在 `[metrics]` 表格補上 `allow`（註明需重新啟動），並同步「哪些設定要重啟」段落。
  - 更新 `docs/manual/11-peer-groups.md` 與 `docs/manual.zh_TW/11-peer-groups.md`：「本機時鐘不對」條件補上「全部偏同一方向」。
  - 更新 `docs/spectra/specs/state-store/spec.md` 中損壞store的三個情境敘述，明確指出是「可達頁面／用得到的頁」而非任意一頁。

## Capabilities

### New Capabilities

(none)

### Modified Capabilities

- `state-store`: 明確區分啟動檢查因無法建立副本／未取得鎖而略過時的警告行為，並修正三個損壞情境的頁面範圍描述。
- `peer-group`: 明確區分靜默成員「恢復送結果」與「離線或不再被追蹤」時的 log 訊息。

## Impact

- `crates/emfor-daemon/src/store.rs` 與 `crates/emfor-daemon/src/cli.rs`
- `crates/emfor-daemon/src/checker/http.rs`
- `crates/emfor-daemon/src/quorum.rs`
- `docs/manual/18-config-reference.md`、`docs/manual.zh_TW/18-config-reference.md`
- `docs/manual/11-peer-groups.md`、`docs/manual.zh_TW/11-peer-groups.md`
- `docs/spectra/specs/state-store/spec.md`、`docs/spectra/specs/peer-group/spec.md`
