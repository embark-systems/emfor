# 9.6 Rust client

[手冊](README.md) · 上一章：[9.5 Python client](09-clients-python.md) · 下一章：[10. DNS](10-dns.md)

Rust 程式用 `emfor-client` crate 查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.1 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- Rust 1.85 以上，以及 C 編譯器：這個 crate 會把 LMDB 編進你的程式。不需要 `libemfor`，也不需要 cargo-c。

## 安裝

依賴發行版的 tag：

```text
# 你的應用程式的 Cargo.toml
[dependencies]
emfor-client = { git = "https://github.com/embark-systems/emfor", tag = "v0.8.1" }
```

用路徑指到同一個 tag 的原始碼也可以：`emfor-client = { path = "emfor/clients/rust" }`。

`lmdb-master-sys` 是裝著 LMDB 的 crate，它用哪個版本，由你的應用程式的 `Cargo.lock` 決定。client 和 daemon 必須用同一份 LMDB，所以版本要跟 daemon 一樣；emfor 0.8.1 用的是 0.2.6：

```sh
$ cargo update -p lmdb-master-sys --precise 0.2.6
```

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`src/main.rs`：

```rust
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let service = args.next().unwrap_or_else(|| "web.svc.emfor".into());
    let key = args.next(); // 只有 sticky 服務用得到

    match emfor_client::lookup(&service, key.as_deref()) {
        Ok(addr) => {
            println!("{addr}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}"); // "NOT_FOUND: ..." 之類
            ExitCode::FAILURE
        }
    }
}
```

這裡的 package 名稱是 `app`：

```console
$ cargo build --release
$ ./target/release/app
127.0.0.1:8080
$ ./target/release/app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## 連到 backend

位址可以直接 parse 成 `SocketAddr`，IPv6 也一樣。`src/bin/connect.rs` 最多試三次：

```rust
use std::error::Error;
use std::net::{SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

/// 回傳一個連到服務某個 backend 的 stream，最多試三次。
fn connect(service: &str) -> Result<TcpStream, Box<dyn Error>> {
    let mut attempt = 1;
    loop {
        // 查詢失敗就直接回傳：再試也沒用。
        let addr: SocketAddr = emfor_client::lookup(service, None)?.parse()?;
        match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
            Ok(stream) => return Ok(stream),
            Err(e) if attempt == 3 => return Err(e.into()),
            Err(_) => attempt += 1,
        }
    }
}

fn main() -> ExitCode {
    let service = std::env::args().nth(1).unwrap_or_else(|| "web.svc.emfor".into());
    match connect(&service).and_then(|s| Ok(s.peer_addr()?)) {
        Ok(peer) => {
            println!("connected to {peer}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
```

```console
$ ./target/release/connect v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` 是一個 backend 用 IPv6 的服務。一次查詢只要幾微秒（[成本](09-clients.md#成本)；行程裡的第一次要開啟 store，會久一點），async 程式直接呼叫就可以。

## 參考

`emfor_client::lookup(name: &str, affinity_key: Option<&str>) -> Result<String, Error>` 回傳 `ip:port`，IPv6 是 `[ip]:port`。affinity key 只有 sticky 服務用得到；`None` 和 `Some("")` 都表示沒有 key。

`Error` 有 `code` 和 `message` 兩個欄位，實作了 `std::error::Error`，印出來是 `CODE: message`：

| `ErrorCode` | `as_str()` | 意義 |
| --- | --- | --- |
| `Unavailable` | `UNAVAILABLE` | store 不能用。 |
| `Incompatible` | `INCOMPATIBLE` | store 的格式或某筆記錄讀不懂。 |
| `NotFound` | `NOT_FOUND` | 沒有這個服務。 |
| `AllDown` | `ALL_DOWN` | 沒有 backend 可以選。 |

各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。

多個執行緒可以同時呼叫 `lookup`，`fork` 出來的子行程也能用。不用開啟也不用關閉。crate 的 `testing` 和 `daemon-internal` feature 不是公開 API。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或把 [`EMFOR_STORE`](09-clients.md#環境) 指到 store 實際的位置。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把你的使用者加進 daemon 的群組，再重新啟動程式（[權限](09-clients.md#權限)）。 |

升級 emfor 時，改 tag，再用新發行版的 `lmdb-master-sys` 版本（寫在該版的 `Cargo.lock`）重跑上面的 `cargo update`，然後重新建置。
