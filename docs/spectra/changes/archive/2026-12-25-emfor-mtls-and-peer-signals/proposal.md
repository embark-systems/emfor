## Why

程式碼盤點發現三個高價值且重用度極高的改進點：

1. `emfor-tls` 已經完整實作 mTLS（`ClientCertificate`、`client_config_with_client` 與熱重載快取），但目前只有 `diameter` 外掛有接線使用，其餘支援 TLS 的 checker 與外掛無法使用客戶端憑證。
2. `meta/peers` 的 `SummaryMember` 目前只有 `{ addr, live, services_off }`，維運人員無法確認每個成員實際談判到的封包格式（`EMP1`～`EMP4`），難以安全決定何時將 `accept_plaintext` 設為 `false`。
3. 聯防群組節點正常關閉時沒有發送離開通知，其他成員會在 `LIVE_WINDOW`（3 秒）內持續把它當成在線並計入 assigned checker，造成短暫的投票空缺或誤報 silent。

## What Changes

- **全 Checker 推廣既有 mTLS（`tls_cert_file` / `tls_key_file`）**：
  - 將 `crates/emfor-check/src/diameter.rs` 的 `client_certificate` 解析邏輯抽到 `crates/emfor-check/src/options.rs`（維持既有錯誤訊息相容）。
  - 讓 `tcp`、`http`、`grpc`、`quic`、`redis`、`mysql`、`pgsql`、`ldap`、`sip`、`smtp`、`amqp`、`mongodb` 皆支援選用的 `tls_cert_file` 與 `tls_key_file`（必須成對設定），並支援檔案輪替熱重載（`http.rs` 將憑證/私鑰納入 `file_version` 檢查）。
- **`meta/peers` 新增成員談判格式欄位**：
  - 在 `SummaryMember` 新增選用 `format` 欄位（`"EMP1"` / `"EMP2"` / `"EMP3"` / `"EMP4"`，僅狀態變化時寫入，絕不放每次心跳都變動的 `last_seen_ms` 以免 LMDB 寫入放大）。
  - `emfor status` 同步顯示成員目前格式（可選簡短標記）。
- **新增 Peer `Kind::Leave` 優雅離開訊息**：
  - 在 `crates/emfor-daemon/src/peers/wire.rs` 的 `Kind` 加入 `Leave`；daemon 正常關閉時送出一次 `Leave` 給所有成員。
  - 收到驗證通過的 `Leave` 後，接收端立即將該成員標記為離線（不再等待 3 秒 `LIVE_WINDOW`）。舊版節點已會把未知 `kind` 視為 `Kind::Unknown`，保持 rolling upgrade 相容。

## Capabilities

### New Capabilities

(none)

### Modified Capabilities

- `network-checks`: 將 `tls_cert_file` / `tls_key_file`（mTLS）擴展至所有支援 TLS 的 checker 與外掛。
- `peer-group`: 新增 `Kind::Leave` 優雅離開訊息與處理規則。
- `state-store`: 在 `meta/peers` 的 `SummaryMember` 中新增選用 `format` 欄位（不變更 `meta/schema_version`）。

## Impact

- `crates/emfor-check/src/options.rs`、`diameter.rs`、`net.rs`、`grpc.rs`、`quic.rs`、`redis.rs`、`mysql.rs`、`pgsql.rs`、`ldap.rs`、`sip.rs`、`smtp.rs`、`amqp.rs`、`mongodb.rs`
- `crates/emfor-daemon/src/checker/tcp.rs`、`crates/emfor-daemon/src/checker/http.rs`
- `crates/emfor-daemon/src/peers/wire.rs`、`group.rs`、`task.rs`、`crates/emfor-daemon/src/quorum.rs`、`status.rs`
- 對應單元與整合測試、中英文手冊與 `CHANGELOG.md`
