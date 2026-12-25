## 1. 全 Checker 推廣既有 mTLS

- [x] 1.1 實作 Extract shared mTLS option helper from `diameter.rs` 與 Client certificate mTLS across TLS-capable checks：抽出 `tls_cert_file` / `tls_key_file` 成對驗證與解析至 `crates/emfor-check/src/options.rs`（保留 `diameter.rs` 錯誤訊息相容），接線至 `net.rs`、`grpc.rs`、`quic.rs` 與所有 TLS 外掛，以及 `checker/tcp.rs` 與 `checker/http.rs`（`http.rs` 將兩個檔案納入 `file_version`）；新增單元與整合測試（含缺一報錯與 TCP/HTTPS mTLS 握手）。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-check -p emfor-daemon --lib -- checker::'` 通過。

## 2. `meta/peers` 格式欄位與 Peer `Kind::Leave`

- [x] 2.1 實作 Expose negotiated `format` in `meta/peers` member entries 與 Negotiated peer format in meta/peers：在 `SummaryMember` 加入選用 `format`（`EMP1`～`EMP4`）並由 `PeerState` 提供，不加入 `last_seen_ms`；新增測試確認 `meta/peers` 輸出正確格式且不增加穩態寫入。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-daemon --lib -- quorum::tests::'` 通過。
- [x] 2.2 [after: 2.1] 實作 Add `Kind::Leave` with rolling-upgrade compatibility 與 Graceful peer leave message：在 `peers/wire.rs`、`group.rs`、`task.rs` 加入 `Kind::Leave`（正常關閉時 best-effort 發送一次、接收端驗證通過後立即將 sender 標為 not live）；新增整合測試。驗證：`tools/docker-test.sh 'cargo test --locked -p emfor-daemon --test peers'` 通過。

## 3. 文件與最終驗證

- [x] 3.1 [after: 1.1, 2.2] 同步更新中英文手冊與 `CHANGELOG.md`，並執行不帶參數的 `tools/docker-test.sh`。驗證：結束碼為 0。
