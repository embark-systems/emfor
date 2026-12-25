## Context

`emfor-tls` 已經完整實作 mTLS 憑證檢查與快取，但僅 `diameter.rs` 有接入。同時，聯防群組目前缺少成員談判格式的觀測欄位，也沒有優雅離開訊息（`Kind::Leave`），導致重啟期間有 3 秒的 `LIVE_WINDOW` 盲窗。

## Goals / Non-Goals

**Goals:**

- 把 `emfor-tls` 既有的 mTLS 能力統一推廣到 `tcp`、`http` 與所有支援 TLS 的 `emfor-check` 外掛。
- 在 `meta/peers` 的 `SummaryMember` 暴露選用的 `format`（`EMP1`～`EMP4`），協助維運安全切換 `accept_plaintext = false`。
- 新增 `Kind::Leave` 訊息，讓節點正常關閉時其他成員能立即將其標記離線。

**Non-Goals:**

- 不變更 `meta/schema_version`（維持 2）。
- 不在 `meta/peers` 寫入 `last_seen_ms`（避免每秒觸發 LMDB commit）。
- 不修改 `EMP1`～`EMP4` 的加密算法或重放防護窗口。

## Decisions

### Extract shared mTLS option helper from `diameter.rs`

將 `diameter.rs` 內的 `tls_cert_file` / `tls_key_file` 解析邏輯抽至 `crates/emfor-check/src/options.rs`（保留 `diameter.rs` 既有錯誤訊息），並接線至 `net.rs`、`grpc.rs`、`quic.rs` 與各協定外掛，以及 daemon 內建的 `checker/tcp.rs` 與 `checker/http.rs`。`http.rs` 將兩個檔案納入 `file_version` 檢查，以支援憑證輪替後自動重建 `reqwest::Client`。

### Expose negotiated `format` in `meta/peers` member entries

從 `PeerState` 讀出每個成員的協定格式（`"EMP1"`～`"EMP4"`）並透過 `SummaryMember.format: Option<&str>`（`skip_serializing_if = "Option::is_none"`）寫入 `meta/peers`；由於 `store` 本來就會比對 `meta/peers` 內容有無變化才 commit，只有格式切換時才會寫入 LMDB。

### Add `Kind::Leave` with rolling-upgrade compatibility

在 `crates/emfor-daemon/src/peers/wire.rs` 加入 `Kind::Leave`。正常關閉流程送出一次 `Leave` 給所有其他成員（best effort，短 timeout，不拖慢關閉）。接收端通過標準驗證後立刻將該成員標記為 not live，並同步更新 `Quorum` 的 live 集合。舊版節點既有的未知 `kind` 處理會安全忽略此欄位。

## Implementation Contract

- **Behavior & Interface**:
  - `tls_cert_file` / `tls_key_file`：必須成對出現；適用於 `tcp`（TLS）、`http`（HTTPS）及 `emfor-check` 的所有 TLS 外掛。
  - `meta/peers`：`members[]` 含選用 `"format": "EMP1"|"EMP2"|"EMP3"|"EMP4"`；不新增 per-heartbeat 寫入。
  - `Kind::Leave`：正常關閉時送出；接收端驗證通過後立即將 sender 標為 not live。
- **Scope boundaries**:
  - In scope: `emfor-check`、`checker/tcp.rs`、`checker/http.rs`、`peers/`、`quorum.rs`、`status.rs`、對應測試與手冊。
  - Out of scope: `EMP4` key cache、可設定 quorum 門檻、TLS 憑證到期監控（`min_cert_days`）。
- **Acceptance criteria**:
  - `tools/docker-test.sh` 通過，且新增測試覆蓋 mTLS 缺一報錯、TCP/HTTP mTLS 握手、`meta/peers` 的 `format` 欄位與 `Kind::Leave` 立即離線。
