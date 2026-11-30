# 9.5 Python client

[手冊](README.md) · 上一章：[9.4 PHP client](09-clients-php.md) · 下一章：[9.6 Rust client](09-clients-rust.md)

Python 程式用 `emfor` package 查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.1 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- 同一個發行版的 `libemfor`。
- Python 3.9 以上。這個 package 用 `ctypes`，裡面沒有要編譯的東西。

## 安裝

先裝 `libemfor`（需要 Rust 1.85 以上、[cargo-c](https://github.com/lu-zero/cargo-c) 和 C 編譯器）：

```sh
$ git clone --depth 1 --branch v0.8.1 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

再裝 package。這裡裝進 virtual environment，直接從發行版的 tag 抓（需要 `git`，Debian 另外要 `python3-venv`）：

```sh
$ python3 -m venv .venv
$ .venv/bin/pip install "git+https://github.com/embark-systems/emfor@v0.8.1#subdirectory=clients/python"
```

用上面 clone 下來的原始碼，`pip install` 它的 `clients/python` 目錄也一樣。Debian 系統的 `pip` 不讓你裝在 virtual environment 以外的地方（`externally-managed-environment`）。

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`app.py`：

```python
import sys
import emfor

service = sys.argv[1] if len(sys.argv) > 1 else "web.svc.emfor"
key = sys.argv[2] if len(sys.argv) > 2 else None  # 只有 sticky 服務用得到

try:
    addr = emfor.lookup(service, affinity_key=key)
except emfor.AllDownError as e:
    sys.exit(f"no healthy backend: {e.message}")
except emfor.Error as e:
    sys.exit(f"{e.code}: {e.message}")
print(addr)
```

```console
$ .venv/bin/python app.py
127.0.0.1:8080
$ .venv/bin/python app.py nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ .venv/bin/python app.py db.svc.emfor
no healthy backend: service db.svc.emfor: no backend is healthy, and on_all_down is closed
```

`db.svc.emfor` 是一個設了 `on_all_down = "closed"`、而且 backend 掛掉的服務。

## 連到 backend

`socket.create_connection` 要把主機和 port 分開給，IPv6 位址也不能帶中括號。`connect.py` 先處理好這件事，最多試三次：

```python
import socket
import sys
import emfor


def connect(service, attempts=3, timeout=1.0):
    """回傳一個連到服務某個 backend 的 socket。"""
    for attempt in range(1, attempts + 1):
        addr = emfor.lookup(service)  # emfor.Error：再試也沒用
        host, _, port = addr.rpartition(":")
        try:
            return socket.create_connection((host.strip("[]"), int(port)), timeout)
        except OSError:
            if attempt == attempts:
                raise


service = sys.argv[1] if len(sys.argv) > 1 else "web.svc.emfor"
try:
    with connect(service) as sock:
        print("connected to", sock.getpeername())
except (emfor.Error, OSError) as e:
    sys.exit(str(e))
```

```console
$ .venv/bin/python connect.py
connected to ('127.0.0.1', 8080)
$ .venv/bin/python connect.py v6.svc.emfor
connected to ('::1', 8081, 0, 0)
```

`v6.svc.emfor` 是一個 backend 用 IPv6 的服務。socket 會保留這個 timeout：讀資料需要等比較久的話，呼叫 `settimeout` 改掉。

## 參考

`emfor.lookup(name, affinity_key=None)` 回傳 `"ip:port"`，IPv6 是 `"[ip]:port"`。affinity key 只有 sticky 服務用得到；`None` 或 `""` 表示沒有 key。

查詢失敗時丟出 `emfor.Error` 的子類別，有 `.code` 和 `.message`；`str(e)` 是 `"CODE: message"`：

| 例外 | `.code` | 意義 |
| --- | --- | --- |
| `emfor.UnavailableError` | `UNAVAILABLE` | store 不能用。 |
| `emfor.IncompatibleError` | `INCOMPATIBLE` | store 的格式或某筆記錄讀不懂。 |
| `emfor.NotFoundError` | `NOT_FOUND` | 沒有這個服務。 |
| `emfor.AllDownError` | `ALL_DOWN` | 沒有 backend 可以選。 |

各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。參數不是 `str` 時丟出 `TypeError`；含有 NUL 字元時丟出 `ValueError`。

多個執行緒可以同時呼叫 `lookup`（呼叫期間會釋放 GIL），`os.fork()` 之後也能用。不用開啟也不用關閉。

package 在 import 時載入 `libemfor`：有設 `EMFOR_LIBRARY` 就用那個路徑，沒設就用檔名到系統會找的地方找。函式庫不在標準目錄時，請設定這個變數。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `ImportError: cannot find libemfor (tried libemfor.so.0.8, ...)` | 安裝 `libemfor` 並執行 `ldconfig`，或把 `EMFOR_LIBRARY` 設成函式庫的路徑。 |
| `ImportError: cannot load libemfor from EMFOR_LIBRARY=...` | 這個變數指到的檔案不存在，或不是 `libemfor`。 |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或把 [`EMFOR_STORE`](09-clients.md#環境) 指到 store 實際的位置。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把你的使用者加進 daemon 的群組，再重新啟動程式（[權限](09-clients.md#權限)）。 |

升級 emfor 時，`libemfor` 和這個 package 要一起升。
