# 9.2 Go client

[手冊](README.md) · 上一章：[9.1 C client](09-clients-c.md) · 下一章：[9.3 Perl client](09-clients-perl.md)

Go 程式用 `github.com/embark-systems/emfor/clients/go` 這個 package 查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.0 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- Go 1.22 以上，而且要開 cgo：需要 C 編譯器和 `pkg-config`。
- 同一個發行版的 `libemfor`。建置的主機和每一台執行程式的主機都要有。

## 安裝

先裝 `libemfor`（需要 Rust 1.85 以上、[cargo-c](https://github.com/lu-zero/cargo-c) 和 C 編譯器）：

```sh
$ git clone --depth 1 --branch v0.8.0 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

再到你的 module 裡，抓同一個版本的 package：

```sh
$ go get github.com/embark-systems/emfor/clients/go@v0.8.0
```

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`main.go`：

```go
package main

import (
	"errors"
	"fmt"
	"os"

	emfor "github.com/embark-systems/emfor/clients/go"
)

func main() {
	service, key := "web.svc.emfor", "" // "" 表示沒有 affinity key
	if len(os.Args) > 1 {
		service = os.Args[1]
	}
	if len(os.Args) > 2 {
		key = os.Args[2] // 只有 sticky 服務用得到
	}

	addr, err := emfor.Lookup(service, key)
	var e *emfor.Error
	switch {
	case err == nil:
		fmt.Println(addr)
	case errors.As(err, &e) && e.Code == emfor.AllDown:
		fmt.Fprintln(os.Stderr, "no healthy backend:", e.Message)
		os.Exit(1)
	default:
		fmt.Fprintln(os.Stderr, err) // "NOT_FOUND: ..." 之類
		os.Exit(1)
	}
}
```

```console
$ go build -o app .
$ ./app
127.0.0.1:8080
$ ./app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ ./app db.svc.emfor
no healthy backend: service db.svc.emfor: no backend is healthy, and on_all_down is closed
```

`db.svc.emfor` 是一個設了 `on_all_down = "closed"`、而且 backend 掛掉的服務。

## 連到 backend

位址可以直接交給 `net.Dial`，IPv6 也一樣。這個程式最多試三次：

```go
package main

import (
	"fmt"
	"net"
	"os"
	"time"

	emfor "github.com/embark-systems/emfor/clients/go"
)

// dial 連到服務的某個 backend，最多試三次。
func dial(service string) (net.Conn, error) {
	for attempt := 1; ; attempt++ {
		addr, err := emfor.Lookup(service, "")
		if err != nil {
			return nil, err // 再試也沒用
		}
		conn, err := net.DialTimeout("tcp", addr, time.Second)
		if err == nil || attempt == 3 {
			return conn, err
		}
	}
}

func main() {
	service := "web.svc.emfor"
	if len(os.Args) > 1 {
		service = os.Args[1]
	}
	conn, err := dial(service)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer conn.Close()
	fmt.Println("connected to", conn.RemoteAddr())
}
```

```console
$ go build -o connect .
$ ./connect v6.svc.emfor
connected to [::1]:8081
```

## 參考

`emfor.Lookup(name, affinityKey string) (string, error)` 回傳 `ip:port`，IPv6 是 `[ip]:port`。affinity key 只有 sticky 服務用得到；`""` 表示沒有 key。

查詢失敗時回傳 `*emfor.Error`，裡面有 `Code` 和 `Message`：

| `Code` | 共通名稱 | 意義 |
| --- | --- | --- |
| `emfor.Unavailable` | `UNAVAILABLE` | store 不能用。 |
| `emfor.Incompatible` | `INCOMPATIBLE` | store 的格式或某筆記錄讀不懂。 |
| `emfor.NotFound` | `NOT_FOUND` | 沒有這個服務。 |
| `emfor.AllDown` | `ALL_DOWN` | 沒有 backend 可以選。 |

各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。名稱或 key 含有 NUL 位元組，或不是有效的 UTF-8 時，回傳的是一般的 error，不是 `*emfor.Error`。

多個 goroutine 可以同時呼叫 `Lookup`。不用開啟也不用關閉。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `build constraints exclude all Go files in .../emfor/clients/go@v0.8.0` | cgo 沒開。用 `CGO_ENABLED=1` 加上 C 編譯器建置。一定不能開 cgo 的程式，可以改用 [DNS](10-dns.md)。 |
| `Package emfor was not found in the pkg-config search path.` | 安裝 `libemfor`，或把 `PKG_CONFIG_PATH` 設成 `emfor.pc` 所在的目錄。 |
| `error while loading shared libraries: libemfor.so.0.8: cannot open shared object file` | 執行程式的主機也要裝 `libemfor`，裝完執行 `ldconfig`。升到另一個 minor 版本後檔名會改變：用 `go get` 抓新版本，再重新建置。 |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或把 [`EMFOR_STORE`](09-clients.md#環境) 指到 store 實際的位置。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把你的使用者加進 daemon 的群組，再重新啟動程式（[權限](09-clients.md#權限)）。 |
