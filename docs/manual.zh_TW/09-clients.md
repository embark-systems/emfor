# 9. Client 函式庫

[手冊](README.md) · 上一章：[8. 如何選出 backend](08-choosing-a-backend.md) · 下一章：[9.1 C client](09-clients-c.md)

client 函式庫只回答一個問題：「這個服務，現在我該連到哪個 `ip:port`？」它讀本機的 store，照[第 8 章](08-choosing-a-backend.md)的方式挑一個 backend，然後回傳。它不會往網路送任何東西，也不會重試、不會幫你連線、不做連線池：這些都還是你的應用程式要處理。

每個 client 都只有一個函式 `lookup(service, affinity_key)`，錯誤也都是同樣四種。這一章講各語言共通的部分。每個語言另外有自己的一頁，裡面有安裝步驟、完整的程式，以及你可能看到的訊息：

| 語言 | `libemfor` | 包裝函式庫怎麼來 |
| --- | --- | --- |
| [C](09-clients-c.md) | 需要 | 不用：`libemfor` 本身就是 C client |
| [Go](09-clients-go.md) | 需要 | `go get` 對應發行版的版本 |
| [Perl](09-clients-perl.md) | 需要 | 用發行版的原始碼建置 |
| [PHP](09-clients-php.md) 8.1 以上 | 需要 | 用發行版的原始碼建置 |
| [Python](09-clients-python.md) 3.9 以上 | 需要 | 從發行版的 tag `pip install` |
| [Rust](09-clients-rust.md) | 不需要 | 在 Cargo 依賴發行版的 tag |

那幾頁上的程式，都在 arm64 的 Debian 13 容器裡建置過，並且搭配 emfor 0.8.0 daemon 跑過；`libemfor`、daemon 和各語言的包裝函式庫都是用 `v0.8.0` tag 做出來的。這份手冊沒有在 macOS、FreeBSD 或 amd64 上跑過這些程式。

## 範例用到的服務

想自己跑那些程式的話，讓 daemon 設定下面這些服務（用 0.8.0 的 `emfor check-config` 檢查過），再在每個 backend 的位址上開一個 TCP 伺服器，例如 `python3 -m http.server 8080 --bind 127.0.0.1`。port 5999 沒有人在聽，所以 `db.svc.emfor` 是掛掉的。`v6.svc.emfor` 的 backend 用 IPv6；`cache.svc.emfor` 是 `sticky`：同一個 affinity key 會拿到同一個 backend。

```toml
# /etc/emfor/emfor.toml
[services."web.svc.emfor"]
check = "tcp"
backends = ["127.0.0.1:8080", "127.0.0.2:8080"]

[services."v6.svc.emfor"]
check = "tcp"
backends = ["[::1]:8081"]

[services."cache.svc.emfor"]
check = "tcp"
balance = "sticky"
backends = ["127.0.0.1:8080", "127.0.0.2:8080", "127.0.0.3:8080"]

[services."db.svc.emfor"]
check = "tcp"
on_all_down = "closed"
backends = ["127.0.0.1:5999"]
```

## 所有 client 的共通之處

### 答案

IPv4 是 `ip:port`，IPv6 是 `[ip]:port`，可以直接丟給連線函式。affinity key 只有 `balance = "sticky"` 才用得到；不給 key 和給空的 key 效果一樣。

### 錯誤

| 代碼 | 意義 | 訊息範例 |
| --- | --- | --- |
| `UNAVAILABLE` | store 不能用：不存在、讀不到、用的是另一個 LMDB build（client 來自別的發行版）、還沒初始化，或 `EMFOR_MAX_STALENESS` 的值無效。 | `store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` |
| `INCOMPATIBLE` | store 的格式版本不是 1 也不是 2，或有記錄解析不了。 | |
| `NOT_FOUND` | store 裡沒有這個服務。 | `no service named "nope.svc.emfor"` |
| `ALL_DOWN` | 沒有 backend 可以選，而且 `on_all_down = "closed"`（或所有 backend 都被 drain）。 | `service db.svc.emfor: no backend is healthy, and on_all_down is closed` |

錯誤印出來的樣子是 `CODE: message`。各種錯誤的處理方式：

- `ALL_DOWN`：就 emfor 所知，這個服務已經 down 了。讓這個請求失敗，或改走備用方案。
- `NOT_FOUND`：通常是打錯字，或這台主機的設定裡沒有這個服務。
- `UNAVAILABLE`：daemon 沒在跑、你的使用者讀不到 store，或 client 來自別的發行版。這是主機的問題，不是服務的問題。

store 過期不算錯誤：結果由 `on_all_down` 決定（[第 8 章](08-choosing-a-backend.md#層級)）。

### 連線與重試

查詢只給你位址，連線是應用程式自己的事。

- 每開一條新連線就查一次，不要把位址留著重複用。
- 連線要設 timeout。backend 可能在兩次健康檢查之間壞掉。
- 連不上就再查一次，多試幾次。`round-robin` 通常會換一個 backend；`failover`，以及用同一個 key 的 `sticky`，會一直給同一個，要等健康檢查發現它壞了才會換（照[快速上手](02-quick-start.md)的設定，大約六秒）。
- 查詢成功不代表 backend 一定活著：`on_all_down = "open"`（預設值）時，就算服務的 backend 全掛了，還是會回一個答案。
- 如果是查詢本身失敗，馬上再試也沒用：照上面各種錯誤的方式處理。

### 環境

行程第一次查詢時會讀這些變數，`fork` 之後子行程會再讀一次：

| 變數 | 預設值 | 意義 |
| --- | --- | --- |
| `EMFOR_STORE` | `/var/lib/emfor/state.mdb` | store 的位置。`[store] path` 不是預設值時要設（FreeBSD port 用的是 `/var/db/emfor/state.mdb`）。 |
| `EMFOR_MAX_STALENESS` | `3s` | heartbeat 最多可以多舊：正整數加上 `ms` 或 `s`（`1500ms`、`5s`）。值無效的話，每次查詢都會失敗：`UNAVAILABLE: EMFOR_MAX_STALENESS="3" is invalid: use a positive whole number followed by ms or s, such as 3s or 1500ms`。 |
| `EMFOR_LIBRARY` | | 只有 Python 用：`libemfor` 不在標準目錄時，填它的路徑。 |

除此之外沒有別的設定。client 不會去讀 daemon 的設定檔。

### 權限

行程要能讀 store，還要能**寫 store 的 lock 檔**（`<store>-lock`），因為每個讀取者都要在 lock 檔裡登記。如果用預設的權限（0640 和 0660，擁有者是 daemon 的使用者和群組），就把應用程式的使用者加進 daemon 的群組：

```sh
# usermod -aG emfor www-data
```

不在這個群組裡的使用者會看到
`UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied`。
已經在跑的行程不會拿到新群組：`usermod` 之後要重新啟動應用程式（PHP-FPM 也一樣）。
請看[第 12 章](12-operating.md#誰能讀取-store)。

### 執行緒、fork 與被替換的 store

- 多個執行緒可以同時呼叫 `lookup`。round-robin 計數器是每個行程各一份，從隨機的 backend 開始。
- `fork()` 之後的子行程也能用，就算父行程之前查過，或那一刻剛好有其他執行緒在查也沒關係：子行程會重新開啟 store。
- 查詢只在讀取的那段時間占用一個 LMDB reader slot。整台主機的 store 一共有 1024 個 slot。如果行程在查詢途中被砍掉，它的 slot 會一直被占著，等 daemon 來釋放，大約每分鐘一次。
- daemon 替換 store 檔案時（啟動時把損毀的 store 移到旁邊，或檔案被刪掉），執行中的應用程式大約 100 ms 內就會改用新檔案，不用重新啟動。
- store 檔案存在但開不起來時，最多每秒重試一次；store 不存在時，每次查詢都會重試，所以比 daemon 早啟動的應用程式，等 store 一出現就找得到。

不要只刪掉 `<store>-lock`。另外，如果有應用程式是以 root 或 daemon 的使用者身分執行，請先啟動 daemon，再啟動這些應用程式：lock 檔不存在時，第一個開啟 store 的行程會建立 lock 檔，擁有者是這個行程的使用者，之後用另一個使用者執行的 daemon 可能就啟動不了。

### 與 daemon 同一發行版

`libemfor` 裡面就是 daemon 自己用的那個 LMDB build，lock 檔的格式也取決於它：系統的 `liblmdb`、PHP 的 `dba`，或別的 emfor 發行版的 client，都沒辦法可靠地讀這個 store。請從和 daemon 相同的發行版安裝 client，升級時也一起升。版本不合時會回傳 `UNAVAILABLE`，訊息裡會寫出原因。

### 成本

數字取自 [docs/performance.md](../performance.md)（Apple M4 Max、Rust client；不是為了這份手冊量的）：

| | macOS | Linux（容器） |
| --- | --- | --- |
| 行程中的第一次查詢（開啟 store） | 443 µs | 151 µs |
| 查詢，單一執行緒，中位數 | 1.5 µs | 1.1 µs |
| 對 daemon 的 DNS A 查詢，中位數 | 24.8 µs | 4.6 µs |

Go、Python、Perl 和 PHP 還要再加上各自的呼叫開銷。執行緒加到大約四個之前，吞吐量會跟著上升；再多的話，速度就卡在 store 共用的 reader lock 上。一次 `sticky` 查詢，每個候選每一單位的權重都要算一次 MD5。結論是：每個請求都查一次，不要只在啟動時查。把答案快取起來，健康檢查就沒有意義了。

## 不用 client 函式庫

- **DNS**：任何程式都可以透過 daemon 的 DNS server 解析 `web.svc.emfor`（[第 10 章](10-dns.md)）。A 和 AAAA 回答不帶 port。
- **命令列**：`emfor lookup web.svc.emfor` 會印出一個位址並以 0 結束；失敗時印出錯誤，並以 1（`ALL_DOWN`）、2（沒有這個服務）或 3（store 不能用）結束。適合寫 script；但每個請求都跑一次就太慢了。
