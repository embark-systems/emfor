## Context

`emfor` 在 `6d9eb50` 已完成 `emfor-store-check-and-fuzz` 並歸檔，但先前針對已生效 spec 的審閱仍有數個小問題未收斂：啟動檢查期間的 `SIGHUP` 與靜默略過警告、`http` 檢查的 `ca_file` 錯誤前綴、靜默成員離線時的誤導性 log、以及中英文手冊第 11、18 章與 `state-store` spec 的文字落差。

## Goals / Non-Goals

**Goals:**

- 讓啟動檢查在無法建立副本或未取得 writer lock 時明確記錄 `Skipped` 並於開檔後印 warning，且補上 CPU/等待上限計算的單元測試。
- 避免 `verify_store_before_start` 期間收到 `SIGHUP` 直接結束行程。
- 讓 `http` 檢查的 `ca_file` 錯誤維持以 `ca_file: ` 開頭。
- 讓 `quorum.rs` 的 `update_silent` 在成員離線/不再追蹤時不誤報「又開始送結果」。
- 同步中英文手冊第 11、18 章與 `state-store` spec 損壞情境的「可達頁面」描述。

**Non-Goals:**

- 不變更 `libemfor` client 讀取邏輯或新增 client 側 fuzz target。
- 不變更 peer 協定的加密格式、金鑰交換或重放防護規則。
- 不修改 DB/LDAP/Redis 檢查的 `tls` 預設值（留給 `0.9.0` 評估）。
- 不建立發佈簽章或修改 CI release workflow。

## Decisions

### Report skipped start-time verification and guard SIGHUP

在 `crates/emfor-daemon/src/store.rs` 中：
- 將 `exercise_on_copy` 無法複製或無法開啟副本的分支改為回傳明確的跳過原因（例如透過子行程新的 exit code 如 `SKIPPED_EXIT = 4` 或既有的 `Verdict::Skipped`），並由 `Store::open` 在 logger 初始化後輸出 warning；`verify_existing` 拿不到 writer lock 時同樣不靜默回傳 `Intact`。
- 在 `crates/emfor-daemon/src/cli.rs` 的 `verify_store_before_start` 前暫時忽略 `SIGHUP`（待 tokio 訊號處理器安裝後再接手），避免 systemd 把啟動檢查期間的 `SIGHUP` 當成正常結束而不重啟。
- 抽出 `verify_cpu_limit(limit, file_len)` 與 `verify_wait_limit(cpu_limit)` 兩個純函式並補單元測試。

### Preserve `ca_file: ` prefix in HTTP client build failures

在 `crates/emfor-daemon/src/checker/http.rs` 的 `build_failure` 中，若錯誤訊息已以 `ca_file: ` 開頭，直接回傳原訊息而不再前置 `cannot build http client: `。並補單元測試驗證。

### Distinguish silent recovery from offline removal in `quorum::update_silent`

在 `crates/emfor-daemon/src/quorum.rs` 的 `update_silent` 裡，移除舊的 `(service, member)` 時檢查該成員是否仍在 `live` 集合且仍被指派檢查該服務：
- 仍在線且受指派 → 印 `member {member} sends results for service {service} again`。
- 已離線或不再受指派 → 印 `member {member} is no longer tracked as silent for service {service}`（或等價清楚訊息），不誤報恢復送結果。

### Sync manuals ch11, ch18, and reachable-page wording in `state-store`

- `docs/manual/18-config-reference.md` 與 `docs/manual.zh_TW/18-config-reference.md`：在 `[metrics]` 表格新增 `allow`（需重新啟動），並同步「哪些設定要重啟」段落。
- `docs/manual/11-peer-groups.md` 與 `docs/manual.zh_TW/11-peer-groups.md`：「本機時鐘不對」條件補上「全部偏同一方向」。
- `docs/spectra/specs/state-store/spec.md`：將三個損壞情境文字收斂為可達頁面（unreachable freed pages 不在涵蓋範圍內）。

## Implementation Contract

- **Behavior & Interface**:
  - `store.rs`：無法複製 `<path>.verify` 或無法取得 writer lock 時產生 warning；`verify_cpu_limit` 與 `verify_wait_limit` 由單元測試驗證。
  - `cli.rs`：`verify_store_before_start` 期間 `SIGHUP` 不會提前終止行程。
  - `checker/http.rs`：`ca_file` 相關錯誤訊息維持以 `ca_file: ` 開頭。
  - `quorum.rs`：靜默成員離線時不再輸出 `sends results for service ... again`。
  - 文件：中英文手冊第 11、18 章與 `state-store/spec.md` 描述與程式一致。
- **Scope boundaries**:
  - In scope: `store.rs`、`cli.rs`、`checker/http.rs`、`quorum.rs`、對應單元測試、中英文手冊第 11 & 18 章、`state-store/spec.md`。
  - Out of scope: `libemfor`、發佈簽章/SBOM、peer 協定加密、DB `tls` 預設值。
- **Acceptance criteria**:
  - `tools/docker-test.sh` 全套（fmt、clippy、全部測試、doc test）通過。
  - 新增單元測試覆蓋 `exercise_on_copy` 跳過原因、`verify_cpu_limit` / `verify_wait_limit`、`ca_file: ` 前綴保留、靜默成員離線 log。

## Risks / Trade-offs

- [忽略 `SIGHUP` 期間收到重載請求] → 僅覆蓋啟動檢查那幾十毫秒，tokio runtime 接手前本來就還沒有設定載入可重載；`SIGTERM` 若需同樣保護可在設計實作時確認不影響快速停機。
- [新增 `SKIPPED_EXIT` 子行程結束碼] → 須確認不與 `DAMAGED_EXIT = 3` 或一般錯誤碼衝突，並保留 `judge` 的對應單元測試。
