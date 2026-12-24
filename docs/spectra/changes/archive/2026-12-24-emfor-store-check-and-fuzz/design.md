## Context

`emfor` 在啟動時透過 `crates/emfor-daemon/src/store_pages.rs`（`check_file`）與 `crates/emfor-daemon/src/store.rs`（`verify_existing`）檢查既有的 LMDB state store。目前已有六個 fuzz target（`plugins`、`peers`、`metrics`、`plugin_line`、`config`、`dns`），但缺乏針對 daemon 側 LMDB 頁面結構解析（`store_pages`）的 fuzz target；維運端也沒有不啟動 daemon 的唯讀健檢指令。

`store_pages` 目前為 `emfor-daemon` 的私有模組。`check_file` 的規則是：page size 只看 page 0；兩個 meta page 中只要有一個 magic 與版本正確就採用（取 `txnid` 較新者）；讀不到、太短、不是 LMDB、版本或 page size 不支援時一律回 `Ok(())`，留給驗證子行程中的 LMDB 判斷。

LMDB 自己（`mdb.c` 的 `mdb_env_read_header`）會讀兩個 meta page，用 page 0 記的 page size 找 page 1，任一頁不合格就拒絕開檔：
- 沒有 `P_META` 旗標或 magic 不對 → `MDB_INVALID`，`store.rs` 的 `is_damage_error` 視為損壞，store 會被移開。
- 版本不對 → `MDB_VERSION_MISMATCH`，不算損壞，store 留在原處、啟動失敗。

所以「單一 meta page 壞掉」若直接併入 `check_file` 的損壞判定，版本不同的那種 store 就會從「留在原處」變成「被移開」。本設計因此讓 `check_file` 保持原樣。

`docs/threat-model.md` 目前列出的 known gap 是針對 **`libemfor` client**（client 不檢查頁面結構），本次提案**不改變** client 端缺口，而是另外新增一列記錄 daemon 側 `store_pages` 檢查與 fuzz target。

## Goals / Non-Goals

**Goals:**

- 新增唯讀、無副作用、不啟動 async runtime 或 plugins 的 `emfor store-check` 子命令，兩個 meta page 都有效、且所有可達頁面都正常才回 0。
- 讓頁面檢查能吃記憶體中的 bytes，並新增 `store_pages` fuzz target，同時涵蓋 `store-check` 與 daemon 啟動檢查兩套規則。
- 以 `CheckOutcome` 區分 `Valid`、`Damaged`、`Unrecognized` 與 `IoError`。
- 同步更新中英文手冊第 3、12 章、`CHANGELOG.md`、`docs/compatibility.md`、`docs/deploy/daemon.md` 與 `docs/threat-model.md`。

**Non-Goals:**

- 不改變 daemon 啟動檢查（`check_file`）的任何判定：哪些 store 會保留、移開或拒絕，都和現在一樣。
- 不實作 `emfor store-check --deep`（fork + `open_env` 深度檢查）。
- 不修改 client 端 `libemfor` 的開啟或查詢路徑，也不將 `store_pages` 下沉到 `emfor-format`（client 的已知缺口留在 `docs/threat-model.md`）。
- 不處理 `SA_NOCLDWAIT`（Linux 與 macOS 實測、FreeBSD 讀原始碼，確認無法跨過 `exec`）。

## Decisions

### Keep the start check rules and add a strict inspection beside them

`crates/emfor-daemon/src/store_pages.rs` 有兩個入口，只共用解析 meta page 欄位、`truncated_store` 與走訪兩棵樹（`walk`）：

| | daemon 啟動：`check_file` | `store-check`：`inspect_open_file` |
| --- | --- | --- |
| page size | 只看 page 0 | 先看 page 0；在該處找不到 page 1 時逐一探測 |
| meta page | 一頁 magic 與版本正確即可 | 兩頁都要有效，且 page size 相同 |
| 不足兩頁 | `Ok(())` | page 0 有效時 `Damaged`，否則 `Unrecognized` |
| 非 EOF 讀取錯誤 | `Ok(())` | `IoError` |

- `pub enum CheckOutcome { Valid, Damaged(String), Unrecognized(String), IoError(String) }`。
- 嚴格檢查的核心接受一個「從某個位移讀滿一段 buffer」的函式與檔案長度，不直接碰 `File`。`pub fn inspect_open_file(file: &File) -> CheckOutcome` 與 `pub fn check_bytes(data: &[u8]) -> CheckOutcome` 都呼叫它；單元測試則傳入在指定頁回傳 `EIO` 的函式。這是測「讀到一半失敗」唯一可行的位置：整合測試無法讓一般檔案在開檔成功後才讀取失敗。
- `check_file` 的規則同樣抽成接受讀取函式的內部函式，讓 fuzz target 也能測到；它的簽章與判定不變。
- 走訪途中的錯誤要分得出「頁面損壞」與「讀取失敗」，兩個入口再各自轉成自己的結果（`check_file` 仍把讀取失敗當成 `Ok(())`）。

不採用「`check_file` 包一層嚴格檢查」：那會把單一 meta page 版本不同的 store 從保留改成移開（見 Context）。

### Validate both meta pages and find meta page 1 without page 0

有效的 meta page：`mp_flags` 有 `P_META`（`0x08`）、magic 與版本正確、記錄的 page size 為 512 到 65536 的 2 的次方。判斷順序：

1. page 0 有效，且在它記錄的 page size 處讀到的 page 1 也有效、記錄相同的 page size → 兩頁都有效。
2. 否則依序在 512、1024 … 65536 這些位移找 page 1。該位移處必須整頁都在檔案內（檔案長度至少為位移的兩倍）、是有效的 meta page，且記錄的 page size 等於位移。找到 → `Damaged`（meta page 0）。page 0 本身有效、但記錄了錯的 page size 時也會走到這裡，才不會誤報成 page 1 損壞或檔案被截斷。
3. 否則，page 0 有效時：檔案不足兩頁 → `Damaged`（截斷）；其餘 → `Damaged`（meta page 1）。
4. 都不是 → `Unrecognized`。

開頭的讀取以檔案實際長度為限，所以空檔與短於一個 meta page 的檔案走到第 4 步，不會被當成 EOF 損壞。兩頁都有效後，取 `txnid` 較新的那頁，檢查檔案長度並走訪兩棵樹；選擇方式與 `check_file` 共用，讓兩邊走訪同一個版本。此後讀頁遇到 `UnexpectedEof` 為 `Damaged`，其餘讀取錯誤為 `IoError`。

一頁有效、另一頁是別的版本 → `Damaged`（LMDB 一定把同一個版本寫進兩頁）；兩頁都是別的版本 → `Unrecognized`。

### Fuzz both rule sets with small generated seeds

`lib.rs` 將 `mod store_pages;` 改為 `pub mod store_pages;`。`store_pages.rs` 新增只在 `cfg(fuzzing)` 存在的 `fuzz_check(data: &[u8])`（與 `metrics::fuzz_request` 等既有入口相同做法）：同一份 bytes 跑嚴格檢查與 daemon 的規則，並斷言「嚴格檢查回 `Valid` 時，daemon 的規則一定回 `Ok`」。`fuzz/fuzz_targets/store_pages.rs` 透過 `emfor_fuzz::on_worker_stack` 呼叫它，無磁碟 IO。

- Seed 由 `fuzz/seeds/store_pages.py` 產生到 `fuzz/seeds/store_pages/`，page size 用 512 bytes（檢查接受的最小值，檔案較小、變異較容易打中結構），合起來至少含一個 branch page、一個 overflow page 與一棵非空的 free list 樹。至少一個含有這三者的 seed 要有 8192 bytes 以上：`check_file` 會先讀開頭 4096 bytes，讀不滿就回 `Ok(())`，太短的 seed 測不到 daemon 的規則。
- 一個單元測試讀取 `fuzz/seeds/store_pages/` 的每個檔案，確認 `check_bytes` 回 `Valid`，並確認上述頁型與長度的要求成立（比照 `peers` 的 seed 測試）。
- 執行參數為 `corpus/store_pages seeds/store_pages -- -len_control=0`，接入 `.github/workflows/fuzz.yml`、`tools/docker-fuzz.sh`（含建立 `corpus/store_pages`）、`RELEASING.md` 與 `fuzz/README.md`（指令、seed 說明與 target 表格）。
- 修正 `tools/docker-fuzz.sh` 的結束碼，讓它符合檔頭「每個 target 都以 `Done N runs` 結束且沒有 artifact 才回 0」的說明。現在的寫法有兩個問題：`ls artifacts` 會把 `cargo fuzz` 留下的空目錄當成 crash，沒有 crash 也回非 0；`cargo fuzz run ... | tail -3` 則會吃掉 target 執行失敗的結束碼。

### Reopen the path on every attempt and let the second check decide

`crates/emfor-daemon/src/store_check.rs` 分成兩層，都能單獨測試：

- **一次嘗試**：`emfor_tls::open_regular(path)` 開檔並取得當時的 metadata → 只從這個 handle 檢查 → 對**路徑**做 `std::fs::metadata`（跟隨 symlink，與開檔一致）→ 比較 `(dev, ino, len, mtime, mtime_nsec)`。不同、或路徑上已經沒有檔案，就是「變動」，丟棄結果。比對路徑而不是 handle，因為同一個 handle 的 dev 與 inode 永遠不變，看不出檔案被 rename 換掉。檢查函式由參數傳入，單元測試可以在讀取途中把另一個檔案 rename 過去。
- **決定結束碼**：只看各次嘗試的結果，嘗試與等待都由參數傳入，單元測試不用真的等。
  - 變動：等 20 ms 後重新開檔再試，整次執行最多重試 3 次；用完仍變動 → 2。
  - 開檔失敗 → 2，不重試。
  - 第一個沒有變動的結果：`Valid` → 0；`Unrecognized`、`IoError` → 2；`Damaged` → 等 200 ms 後複查。
  - 複查也是重新開檔的一次嘗試，本身不算重試；途中變動時使用同一份重試額度。複查的結果就是最後結果：`Valid` → 0，`Damaged` → 1，其餘 → 2。

複查的理由：daemon 先 commit，再把檔案補到 meta page 記錄的長度；檢查剛好落在兩者之間時，檔案沒有變動卻看起來被截斷。這種情況的複查會是 `Valid`，結果就是 0。

20 ms、200 ms 與 3 次是設計選定的值，不是量測結果。最壞情況的等待合計為 260 ms，不含讀檔時間。

### Handle paths, config and output as the other commands do

- 指定 `--path <PATH>` 時完全不讀 `--config`；否則用 `config::load_store` 只讀 `[store]`。
- stdout 使用 `cli::write_stdout`，失敗時的結束碼傳 2：broken pipe 保留原結束碼，其他寫入錯誤印 `cannot write the output` 並回 2。
- 正常訊息明示只通過頁面結構檢查，不保證 daemon 接受該檔案的格式版本或內容。

## Implementation Contract

- **Behavior & Interface**:
  - `store_pages`：`CheckOutcome`、`check_bytes(&[u8]) -> CheckOutcome`、`inspect_open_file(&File) -> CheckOutcome`、`check_file(&Path) -> Result<(), String>`（簽章與判定不變）、`fuzz_check(&[u8])`（僅 `cfg(fuzzing)`）。
  - `emfor store-check [--path <PATH>] [--config <PATH>]`，結束碼：
    - `0`：沒有變動的一次嘗試通過檢查（或複查通過）。
    - `1`：第一次與複查都是 `Damaged`（截斷、單一 meta page 無效、可達頁面損壞）。
    - `2`：參數或設定錯誤、開檔失敗、讀取錯誤、`Unrecognized`、持續變動、或 broken pipe 以外的 stdout 寫入失敗。
- **Scope boundaries**:
  - In scope: `lib.rs`、`store_pages.rs`、`store_check.rs`、`cli.rs`、fuzz target 與 seed 及其四處入口、單元與整合測試、proposal 列出的文件。
  - Out of scope: daemon 啟動檢查的判定、`SA_NOCLDWAIT`、`--deep` 檢查、`libemfor` 修改、`emfor-format` 搬移、peer 協定變更。
- **Acceptance criteria**:
  - `store_pages` 既有的單元測試不改斷言就通過；新增 `check_file` 測試：page 0 或 page 1 其中一頁版本不同 → `Ok(())`、其中一頁 `P_META` 被清除 → `Ok(())`、不足兩頁 → `Ok(())`。這些測試在重構前就要先寫並通過。
  - `store_pages` 新增單元測試涵蓋 spec 範例表「one bad meta page」的每一列、page 0 有效但不足兩頁（截斷，`Damaged`）、空檔與短檔（`Unrecognized`）、注入 `EIO`（開頭讀取、page 1、樹中的頁 → `IoError`）、可達頁面損壞。
  - `store_check` 單元測試涵蓋 spec 範例表「sequence of attempts」的每一列、讀取途中檔案被 rename 換掉（判為變動，下一次檢查新檔）、`IoError` 對應結束碼 2。
  - 整合測試涵蓋 tasks 2.2 所列情境。
  - fuzz target 通過 CI `fuzz-build` 的型別檢查，並實際跑過一輪沒有 crash。

## Risks / Trade-offs

- [在執行中的 daemon 旁，兩次嘗試都剛好落在 commit 與補長之間] → 仍可能誤報 1。複查大幅降低機會，但不宣稱完全消除；手冊說明在 daemon 執行中得到 1 時先再跑一次。
- [store 很大、讀取時間長於 daemon 兩次寫入的間隔] → 每次嘗試都會變動，結果為 2。手冊說明這種情況要停下 daemon 再檢查。
- [兩次寫入落在同一個檔案時間刻度內] → 前後 metadata 可能相同，混到兩個版本的頁面。若因此看起來損壞，由複查處理。
- [`store-check` 比 daemon 啟動檢查嚴格] → 單一 meta page 版本不同時 `store-check` 回 1，但 daemon 不會移開它，而是啟動失敗。手冊第 12 章註明兩者的差異。
- [Docker 測試環境以 root 執行導致權限測試無效] → 不可讀檔案測試在 `geteuid() == 0` 時跳過並於測試輸出註明。
