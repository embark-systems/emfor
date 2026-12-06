## Problem

daemon 啟動時，如果 store 檔裡有一個 data page 壞了，而且 LMDB 沒有回報錯誤，daemon 會在讀到那一頁時被 SIGSEGV 或 SIGBUS 殺掉。現有的「LMDB 回報損壞就把檔案移到 `<path>.corrupt` 並重建」流程碰不到這種情況，因為崩潰發生在 LMDB 回傳錯誤之前。

**實驗事實（量到的）**，2026-12-06，Linux arm64 Docker，release 建置，74 個 page 的 store，一次只壞一個 data page，每次跑 3 秒：

| 損壞方式 | 啟動崩潰 | 訊號 |
| --- | --- | --- |
| 整頁亂數 | 22/72 | SIGSEGV 17、SIGBUS 5 |
| 整頁全零 | 36/72 | SIGSEGV 34、SIGBUS 2 |
| 頁首改一個 byte | 13/72 | SIGSEGV 13 |
| 從某頁到檔尾全零 | 0/18 崩潰；18/18 已被現有流程移開 | 無 |

- 三種單頁損壞合計 71/216 次崩潰；另外 debug 建置會在 LMDB 的斷言上 SIGABRT（LMDB 的斷言只在非 `NDEBUG` 時存在，release 沒有，所以 release 直接 SIGSEGV 或 SIGBUS）。
- 實驗腳本：scratchpad 的 `store-corrupt/daemon_release.py`、`daemon_zero.py`、`daemon_exp.py`。

**推論（沒有直接量到）**：

- 「3 秒後仍在跑」的那些，有些可能只是還沒讀到壞 page，不代表安全。所以上表的崩潰率是下限。
- 崩潰發生在 `Store::open` 之後 daemon 用到壞 page 的時候；真正的位置因損壞的欄位而異。

**未驗證**：

- systemd 重啟後是不是又進同一個崩潰（崩潰迴圈）。
- 舊內容但看起來合法的 page（LMDB 與 daemon 都分辨不出來）。
- Linux arm64 以外的平台（FreeBSD、macOS、x86-64）。
- 驗證子行程多花的時間，要在不同大小的 store 上量（例如 8000 個後端）。

## Root Cause

`open_env` 與後續的讀取都在 daemon 行程自己的位址空間裡走 mmap 的 page。LMDB 讀到壞 page 時不一定回傳錯誤：頁首的 `mp_lower`、`mp_upper` 或 node 位移壞掉，會讓它讀到檔案之外或錯誤的記憶體，行程直接被 signal 殺掉。`is_damage` 只認得 LMDB 回報的錯誤碼與檔案長度不足，所以只有「LMDB 自己發現」的損壞走得到 `set_aside`。

## Proposed Solution

在 daemon 開 LMDB 之前，先 fork 一個子行程用同樣的方式打開並走完既有 store。子行程被 signal 殺掉，或回報錯誤，父行程就當作「LMDB 回報損壞」：記一行 warning、把檔案移到 `<path>.corrupt`、刪掉 `<path>-lock`、用新 store 啟動。子行程正常結束就照原樣開 store。

這樣崩潰發生在可拋棄的子行程裡，不會殺掉 daemon，根因（讀壞 page 會殺行程）仍在，但被隔離。這是**隔離**，不是讓 LMDB 能偵測所有損壞，所以只涵蓋「daemon 啟動時已經存在的損壞」。

啟動順序（已讀 `cli.rs`、`store.rs` 確認）：`main()` 在 `Cli::parse()` 與 `Runtime::new()` 之間是單執行緒，tokio runtime 建立後才有執行緒，`Store::open` 在 `run()` 裡，已在 runtime 之後。所以 fork 必須在 `Runtime::new()` 之前做；判定結果在 `Store::open` 取得 writer lock 之後才套用，避免動到另一個 daemon 正在用的 store。

## Non-Goals

- client 端驗證：libemfor 在 Go、Python 等環境不能安全 fork。
- 執行中才發生的損壞。
- 改 store 格式。
- 改 `docs/compatibility.md` 的穩定介面。
- 新增對外命令或選項（不加子命令與設定項）；如果實作時發現非加不可，停下來問。
- 新的執行時相依或外部服務。

## Success Criteria

- 同一組實驗（整頁亂數、整頁全零、頁首改 byte）在 release 建置上，daemon 啟動崩潰次數為 0，壞掉的 store 被移開並重建取代。驗證方式：把 `daemon_release.py` 改成可重跑的測試，三種損壞各跑與原實驗相同的 72 次。
- 正常（沒壞）的 store 啟動時間增加量有量測值，並在不同大小的 store 上量（含約 8000 個後端的 store），寫進文件。
- 有壞 page 的 store 被移開後，`<path>.corrupt` 存在、`<path>-lock` 不存在、daemon 起得來並寫入新 store。
- 另一個 daemon 持有 writer lock 時，不會因為這次驗證而移開它的 store。

## Impact

- Affected specs: state-store
- Affected code:
  - Modified: crates/emfor-daemon/src/cli.rs, crates/emfor-daemon/src/store.rs, docs/threat-model.md, docs/deploy/daemon.md, SECURITY.md, CHANGELOG.md
  - New: 啟動驗證的測試（損壞 store 的 release 建置實驗，放 tests/）
  - Removed: none
