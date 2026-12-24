## Why

`emfor` 在啟動 daemon 前已經會以 `store_pages` 檢查既有的 LMDB state store 頁面結構，但目前仍有兩個低風險缺口：

1. 缺乏針對 daemon 的 LMDB 頁面結構解析（`store_pages`）的 fuzz target（`docs/threat-model.md` 目前只列出 `libemfor` client 的已知缺口，並未涵蓋 daemon 側的 `store_pages`）。
2. 維運人員沒有唯讀的離線健檢指令，想檢查備份或 `state.mdb.corrupt` 時只能啟動 daemon。

（原提案包含的 `SA_NOCLDWAIT` 處理已移除：實測確認 Linux 與 macOS 的 `SA_NOCLDWAIT` 皆不會跨過 `exec`，FreeBSD 原始碼同樣清除該旗標。）

## What Changes

- 新增唯讀離線指令 `emfor store-check`（支援 `--path <PATH>` 或讀取 `--config` 的 `[store] path`）：
  - 不取得 writer lock、不修改或搬移任何檔案、不啟動 Tokio runtime 或 plugin。
  - **兩個 meta page 都必須有效**（`P_META` 旗標、magic、版本、page size，且兩頁的 page size 相同），所有可達頁面都正常，才回 exit `0`。
  - meta page 0 壞掉或記錄了錯的 page size 時，逐一嘗試各種 page size 找出 meta page 1；找得到就是損壞（exit `1`），兩頁都認不出才是無法辨識（exit `2`）。
  - 檔案不足兩頁時：meta page 0 有效為截斷（exit `1`），否則為無法辨識（exit `2`）。
  - 每次嘗試都重新開檔（跟隨 symlink、不阻塞 FIFO、拒絕非一般檔案），讀完後與路徑上的檔案比對；檔案變動或被換掉時丟棄結果重試，最多 3 次，仍變動則回 exit `2`。
  - 發現損壞時間隔約 200 ms 複查一次，以複查結果為準：仍損壞回 `1`，正常回 `0`（因 daemon 先 commit 再補長檔案）。
  - broken pipe（如 `| head`）保留原結束碼；其餘 stdout 寫入錯誤回 exit `2`。
  - 正常（exit `0`）訊息明示僅代表頁面結構檢查通過，不保證 daemon 接受該檔案的格式版本或內容。
- 重構 `crates/emfor-daemon/src/store_pages.rs`，讓頁面檢查可接受記憶體中的 bytes，並公開模組供 fuzz target 使用。**daemon 啟動時的檢查規則完全不變**：哪些 store 會保留、移開或拒絕，都和現在一樣；上述較嚴格的規則只用於 `store-check`。
- 新增 `store_pages` fuzz target，同時涵蓋 `store-check` 與 daemon 啟動檢查的規則，搭配由 `fuzz/seeds/store_pages.py` 產生的小型 seed（含 branch、overflow page 與 free list 樹），並接入 `.github/workflows/fuzz.yml`、`tools/docker-fuzz.sh`、`RELEASING.md` 與 `fuzz/README.md`。一併修正 `tools/docker-fuzz.sh` 的結束碼（空的 artifact 目錄會被當成 crash，target 執行失敗則不會反映出來）。
- 補齊單元與整合測試（以 `tools/docker-test.sh` 驗證），並同步更新 `docs/manual/` 與 `docs/manual.zh_TW/` 第 3、12 章、`CHANGELOG.md`、`docs/compatibility.md`、`docs/deploy/daemon.md` 與 `docs/threat-model.md`（為 daemon 側檢查另加一列，保留 `libemfor` client 既有已知缺口）。

## Capabilities

### New Capabilities

(none)

### Modified Capabilities

- `service-config`: 在 `Command line subcommands` 需求與 usage 輸出中加入 `store-check`（完整保留所有既有情境）。
- `state-store`: 新增離線唯讀的 `emfor store-check` 需求，明訂雙 meta page 驗證與判斷順序、短檔、symlink/FIFO 處理、檔案變動時的重試與損壞複查、stdout 寫入失敗規則與三種結束碼；daemon 啟動時的檢查規則不變。

## Impact

- `crates/emfor-daemon/src/lib.rs`（`pub mod store_pages;`）
- `crates/emfor-daemon/src/store_pages.rs`（`CheckOutcome`、`check_bytes`、`inspect_open_file`、`fuzz_check`；`check_file` 的判定不變）
- `crates/emfor-daemon/src/cli.rs` 與新增 `crates/emfor-daemon/src/store_check.rs`
- `crates/emfor-daemon/tests/daemon.rs`（`emfor store-check` 整合測試）
- `fuzz/Cargo.toml`、`fuzz/fuzz_targets/store_pages.rs`、`fuzz/seeds/store_pages.py`、`fuzz/seeds/store_pages/`、`fuzz/README.md`
- `.github/workflows/fuzz.yml`、`tools/docker-fuzz.sh`、`RELEASING.md`
- `docs/spectra/specs/service-config/spec.md`、`docs/spectra/specs/state-store/spec.md`
- `docs/manual/` 與 `docs/manual.zh_TW/`（第 3、12 章）、`CHANGELOG.md`、`docs/compatibility.md`、`docs/deploy/daemon.md`、`docs/threat-model.md`（新增 daemon 檢查列）
