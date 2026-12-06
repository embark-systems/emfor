## 1. 先確認前提

- [x] 1.1 讀 `crates/emfor-daemon/src/config.rs` 與 `cli.rs`，確認 `[store]` 設定能在 `Runtime::new()` 之前讀到；結論（可以，或需要改用最小讀取方式）寫回 design.md 的 Open Questions；驗證：design.md 該條改成已決定並附依據。
- [x] 1.2 [after: 1.1] 在 release 建置上量出子行程用 NO_LOCK 與一般開檔的差別（是否留下 `<path>-lock`、是否影響之後的 daemon 啟動）；驗證：量測結果與決定寫進 design.md。

## 2. 啟動驗證

- [x] 2.1 [after: 1.2] 依 design.md「子行程做的事」實作 daemon 啟動時在 `Runtime::new()` 之前 fork 驗證子行程：先在父行程直接檢查檔案頁面結構；子行程走過全部 key，並在檔案複本上做 commit 輪（原檔不寫），結束碼 0 為通過，頁面結構檢查失敗、被 signal 殺掉、回報損壞的結束碼、逾時為損壞；依 design.md「fork 失敗與設定讀取失敗不阻擋啟動」，fork 失敗、讀不到 `[store]` 設定或 store 檔不存在則略過驗證並照原流程啟動；驗證：`crates/emfor-daemon/src/store_pages.rs` 的單元測試涵蓋正常 store 通過與損壞頁被找到，`cli.rs` 的 `missing_store_is_not_checked_or_created` 涵蓋檔案不存在略過，損壞 store 的整體行為由 tests/daemon.rs 的整合測試涵蓋。
- [x] 2.2 [after: 2.1] 依 spec 要求 Damaged store is replaced at start，`Store::open` 取得 writer lock 之後依驗證結果走既有 `set_aside` 流程（warning 含路徑與子行程結果、移到 `<path>.corrupt`、刪 `<path>-lock`、建新 store）；另一個 daemon 持有 writer lock 時維持 exit 1、不移開檔案；驗證：`crates/emfor-daemon/tests/daemon.rs` 新增 spec 裡「Another daemon's store is not replaced」仍通過，並新增整頁亂數、整頁全零、頁首改 byte 三個情境的測試。

## 3. 實驗與量測

- [x] 3.1 [after: 2.2] 把 `daemon_release.py` 改成可重跑的腳本放進 `tools/`，release 建置上三種損壞各跑 72 次，崩潰次數必須為 0；驗證：腳本輸出 0 次崩潰，結果記錄在 docs/threat-model.md（標明 Linux arm64、release 建置）。
- [x] 3.2 [after: 2.2] 在 release 建置上量正常 store 的啟動時間增加量，store 大小至少含 74 頁與約 8000 個後端的兩種；驗證：量測表（有驗證 vs 沒有驗證，各跑多次）寫進 docs/deploy/daemon.md，並依量測值決定子行程逾時值。

## 4. 文件與完整測試

- [x] 4.1 [after: 3.1, 3.2] 更新 docs/threat-model.md、docs/deploy/daemon.md、SECURITY.md、CHANGELOG.md：寫明涵蓋範圍只有啟動時已存在的損壞，並把 systemd 重啟迴圈、舊內容但看起來合法的 page、其他平台標為未驗證；驗證：內容審查，且文件裡的數字與 3.1、3.2 的量測一致。
- [x] 4.2 [after: 4.1] 跑 `tools/docker-test.sh` 完整檢查（含 `cargo fmt --all`）；驗證：fmt、clippy、全部測試通過，結果在回報中寫出。
