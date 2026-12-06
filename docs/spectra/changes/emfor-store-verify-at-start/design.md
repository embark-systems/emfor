## Context

daemon 啟動時，store 裡的壞 data page 在 LMDB 不回報錯誤的情況下會讓 daemon 被 SIGSEGV 或 SIGBUS 殺掉（實驗數字見 proposal.md）。現有的「LMDB 回報損壞」流程（`Store::open` 內的 `is_damage` 判斷與 `set_aside`）接不到這種崩潰。

啟動順序（已讀原始碼確認）：

- `main()` 呼叫 `Cli::parse()` 後，在 `Runtime::new()` 之前沒有任何執行緒。
- `Runtime::new()` 之後才有 tokio 執行緒；`start()` 之後 `load()` 會啟動外掛行程。
- `Store::open` 在 `run()` 裡，晚於 `Runtime::new()`，也晚於外掛啟動。它先取 writer lock（`<path>.writer`），再 `open_env`；`open_env` 已經走過每個 key 並檢查檔案長度。

所以「在開執行緒之前 fork」在目前的啟動順序下是做得到的，但 `Store::open` 的位置不行。

## Goals / Non-Goals

**Goals:**

- 啟動時已存在的 data page 損壞，不再殺掉 daemon；改成走「LMDB 回報損壞」同一條路（warning、移到 `.corrupt`、刪 lock、新 store）。
- 正常 store 的啟動時間增加量被量出來並記錄。

**Non-Goals:**

- client 端驗證（libemfor 在 Go、Python 等環境不能安全 fork）。
- 執行中才發生的損壞。
- 改 store 格式、改 `docs/compatibility.md` 的穩定介面。
- 新增子命令或設定項；新的執行時相依或外部服務。
- 偵測「舊內容但看起來合法」的 page。

## Decisions

### 驗證在 Runtime::new() 之前 fork

驗證子行程在 `main()` 裡、`Runtime::new()` 之前 fork，此時行程是單執行緒，fork 之後子行程可以安全使用 LMDB（不繼承別的執行緒持有的鎖）。

替代方案：在 `Store::open` 裡 fork。否決：那時 tokio 與外掛已經在跑，多執行緒行程 fork 後只能安全呼叫 async-signal-safe 函式，LMDB 與 Rust allocator 都不在其中（推論，沒有實驗）。

替代方案：`exec` 自己的執行檔當子行程（`std::process::Command`）。這能避開 fork 後的安全問題，但需要內部子命令或環境變數，違反「不加新子命令」的範圍限制。除非 fork 路徑實作時證明不可行，才停下來問使用者。

### 判定結果在 Store::open 取得 writer lock 之後才套用

子行程只讀、不改檔。父行程在 `Store::open` 取得 writer lock 之後，才依判定結果呼叫 `set_aside`。這樣另一個 daemon 正在用的 store 不會被移開（維持現有情境「Another daemon's store is not replaced」）。

驗證本身要在 `main()` 做（fork 時機），但判定的套用要在 `Store::open`。判定結果存在 `store.rs` 內以路徑為鍵的行程內表（`PRE_START_DAMAGE`），`main()` 記入、`Store::open` 取用；`Store::open` 在測試裡直接被呼叫，不經 `main()`，所以不用參數傳遞。

替代方案：驗證時就取 writer lock。否決：會把鎖的持有範圍拉到整個 runtime 啟動前，且 lock 取得失敗的錯誤要另外處理。

### 子行程做的事

驗證分兩段。第一段在父行程（沒有 fork，因為只讀檔案、不經 LMDB，不會被 signal 殺掉）：直接從檔案讀頁面，從較新的 meta 頁走兩棵樹（free list 與唯一的資料庫），檢查每個走得到的頁面：頁號等於檔案位置、類型是 branch 或 leaf、`lower`/`upper` 合理、每個節點指標落在節點區、節點首尾相接直到頁尾、子頁與 overflow 頁都在檔案內、沒有頁被走到兩次。沒人走到的頁（已釋放的舊頁）不看，值不解讀。第二段在 fork 的子行程：呼叫與 daemon 相同的 `open_env`（走過全部 key），再在檔案的複本上做幾輪寫入 commit：每個 key 前綴一次 commit 刪掉再放回（如 daemon 啟動時對 `svc/` 做的），重複三輪，再做 40 次小 commit（像 heartbeat）。複本是 `<path>.verify`，結束就刪，原檔不動。

原因（實驗發現，每一步都是前一步擋不住的實例）：只做 `open_env` 擋不住頁首損壞；在原檔上做一次放棄的交易擋不住只有 daemon 的 commit 才碰到的頁；一次刪光全部 key 與只刪 `svc/` 範圍移動的位元組不同；而改壞的 free list 節點指標只有分配頁面時才被讀到，是否碰到取決於 commit 的時機，exercise 重現不了，所以改用直接檢查檔案頁面的結構。結果：結構檢查不通過、被 signal 終止、逾時、或 LMDB 回報損壞（含寫入交易回傳 `MDB_INCOMPATIBLE`、`MDB_BAD_VALSIZE` 等，只有 map／交易太小或 reader 太多這類環境錯誤除外）都視為損壞；其餘結束碼 0 視為通過。父行程等待子行程，逾時就殺掉並視為損壞。

### fork 失敗與設定讀取失敗不阻擋啟動

fork 失敗、讀不到 `[store]` 設定、store 檔不存在、檔案讀不開（權限、檔案數上限、磁碟 I/O 錯誤），都跳過驗證並照原流程啟動，由 `Store::open` 照舊回報（第一次啟動沒有檔案；設定錯誤由原本的設定檢查回報）。

## Implementation Contract

- **Behavior**：daemon 啟動時，如果 `[store] path` 的檔案存在，先用子行程驗證；損壞（signal、非 0 結束碼、逾時）則 log 一行 warning（含 store 路徑與子行程結果），把檔案改名為 `<path>.corrupt`（取代同名檔）、刪 `<path>-lock`、建立新 store。
- **Interface**：不新增子命令、設定項、環境變數；`--check-config` 與 `emfor status` 行為不變。
- **Failure modes**：fork 失敗或沒有 store 檔時略過驗證，行為與現況相同。子行程逾時視為損壞。writer lock 被另一個 daemon 持有時，維持 exit 1 與現有訊息，不移開檔案。
- **Acceptance**：release 建置上，整頁亂數、整頁全零、頁首改 byte 三種實驗各 72 次，崩潰 0 次；正常 store 的啟動時間增加量有量測值；`tools/docker-test.sh` 完整跑過。
- **Scope boundaries**：in scope = daemon 啟動時對既有 store 的驗證與移開；out of scope = 上列 Non-Goals。

## Risks / Trade-offs

- 這是隔離，不是修復：只涵蓋啟動時已存在的損壞；執行中才發生的損壞仍會殺掉 daemon。
- 啟動時間會增加（子行程多走一遍 store）；增加量**尚未量測**，要在不同大小的 store 上量（含約 8000 個後端），結果寫入 docs/deploy/daemon.md。
- 舊內容但看起來合法的 page、其他平台、systemd 重啟是否進同一個崩潰，都**未驗證**，文件要標明。
- 子行程逾時值是估計，沒有實測依據；要用最大 store 的驗證時間量出來後再定。

## Open Questions

- 已決定（task 1.1）：`config::load_store` 是同步函式，只讀並驗證主設定檔的 `[store]`，不啟動外掛，所以可以在 `Runtime::new()` 之前呼叫（`emfor status`、`emfor lookup` 本來就這樣用）。`main()` 在 `Some(Command::Server)` 分支、`Runtime::new()` 之前用它讀 `[store]`；讀不到就略過驗證，由原本的設定檢查回報錯誤。
- 已決定（task 1.1）：子行程直接呼叫與 daemon 相同的 `open_env`（同一份開檔旗標與走過全部 key 的檢查），驗證的就是 daemon 會做的事。`open_env` 本來就在 `Store::open` 裡走過每個 key，所以崩潰就發生在那一步；子行程只是把它搬到可拋棄的行程裡先做一次。
- 已決定（task 1.1）：子行程只在 LMDB 回報損壞（`is_damage` 為真）時以專用結束碼回報；其他開檔錯誤（例如權限）結束碼 0，留給正式的 `Store::open` 照原樣回報，避免因為權限問題移開一個好的 store。被 signal 殺掉或逾時一律視為損壞。
- 已決定（task 1.2）：子行程用一般開檔（與 daemon 相同的 `open_env`），不用 NO_LOCK。理由：NO_LOCK 不登記 reader，對正在寫入的另一個 daemon 沒有保護，而驗證本來就要做和 daemon 一樣的事；改用 NO_LOCK 也不會省掉 `<path>-lock`（正式開檔仍會建立）。手動在 macOS debug 建置上重複啟動，沒有看到 `<path>-lock` 影響之後的 daemon 啟動；沒有在 release 建置上另外量 NO_LOCK 的差別，因為這個選項已不採用。
- 已決定（task 3.2）：逾時 10 秒，再依檔案大小每 20 MiB 加 1 秒（review 指出固定值在大 store 或慢磁碟上會把好的 store 誤判成損壞）。8000 個後端的 store 檢查只多幾毫秒（量測見 docs/deploy/daemon.md），10 秒給慢磁碟與壞頁造成的迴圈留足餘地，又不會讓一個卡住的子行程拖住啟動太久。
