# 9.1 C client

[手冊](README.md) · 上一章：[9. Client 函式庫](09-clients.md) · 下一章：[9.2 Go client](09-clients-go.md)

C 程式用 `libemfor` 查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.1 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- 建置 `libemfor`：Rust 1.85 以上、C 編譯器，以及 [cargo-c](https://github.com/lu-zero/cargo-c)。
- 建置你的程式：C 編譯器和 `pkg-config`。

## 安裝

```sh
$ git clone --depth 1 --branch v0.8.1 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

這會裝好 shared library `libemfor.so`（soname 是 `libemfor.so.0.8`）、static library `libemfor.a`、標頭檔 `emfor.h`，以及給 `pkg-config` 用的 `emfor.pc`。`ldconfig` 是 Linux 的指令，讓 dynamic linker 找得到新裝的函式庫。

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`app.c`：

```c
#include <emfor.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    const char *service = argc > 1 ? argv[1] : "web.svc.emfor";
    const char *key = argc > 2 ? argv[2] : NULL; /* 只有 sticky 服務用得到 */
    char addr[EMFOR_ADDR_MAX];

    emfor_status st = emfor_lookup(service, key, addr, sizeof addr);
    if (st != EMFOR_OK) {
        fprintf(stderr, "%s: %s\n", emfor_status_name(st), emfor_last_error());
        return 1;
    }
    printf("%s\n", addr);
    return 0;
}
```

```console
$ cc app.c $(pkg-config --cflags --libs emfor) -o app
$ ./app
127.0.0.1:8080
$ ./app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## 連到 backend

位址的格式是 `ip:port`，IPv6 是 `[ip]:port`，所以 C 程式要先拆開，才能交給 `getaddrinfo`。`connect.c` 最多試三次：

```c
#include <emfor.h>
#include <netdb.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* 連到 "ip:port" 或 "[ip]:port"。成功回傳 socket，失敗回傳 -1。 */
static int dial_addr(const char *addr)
{
    char host[EMFOR_ADDR_MAX];
    snprintf(host, sizeof host, "%s", addr);
    char *colon = strrchr(host, ':');
    if (colon == NULL)
        return -1;
    *colon = '\0';
    char *ip = host;
    if (ip[0] == '[') { /* IPv6：拿掉中括號 */
        ip++;
        colon[-1] = '\0';
    }
    struct addrinfo hints = {.ai_socktype = SOCK_STREAM,
                             .ai_flags = AI_NUMERICHOST | AI_NUMERICSERV};
    struct addrinfo *ai;
    if (getaddrinfo(ip, colon + 1, &hints, &ai) != 0)
        return -1;
    int fd = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
    if (fd >= 0 && connect(fd, ai->ai_addr, ai->ai_addrlen) != 0) {
        close(fd);
        fd = -1;
    }
    freeaddrinfo(ai);
    return fd;
}

int main(int argc, char **argv)
{
    const char *service = argc > 1 ? argv[1] : "web.svc.emfor";

    for (int attempt = 0; attempt < 3; attempt++) {
        char addr[EMFOR_ADDR_MAX];
        emfor_status st = emfor_lookup(service, NULL, addr, sizeof addr);
        if (st != EMFOR_OK) { /* 再試也沒用 */
            fprintf(stderr, "%s: %s\n", emfor_status_name(st), emfor_last_error());
            return 1;
        }
        int fd = dial_addr(addr);
        if (fd >= 0) {
            printf("connected to %s\n", addr);
            close(fd);
            return 0;
        }
    }
    fprintf(stderr, "no backend of %s accepted the connection\n", service);
    return 1;
}
```

```console
$ cc connect.c $(pkg-config --cflags --libs emfor) -o connect
$ ./connect
connected to 127.0.0.1:8080
$ ./connect v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` 是一個 backend 用 IPv6 的服務。範例沒有自己設連線 timeout，用的是系統預設值，對方主機沒回應時可能要等好幾分鐘。你的程式要自己設 timeout（用 non-blocking 的 `connect` 搭配 `poll`）。

## 參考

| 函式 | |
| --- | --- |
| `emfor_status emfor_lookup(const char *name, const char *affinity_key, char *out, uintptr_t out_len)` | 把位址和結尾的 NUL 寫進 `out`。`affinity_key` 可以是 `NULL`。失敗時不會動到 `out`。 |
| `const char *emfor_status_name(int status)` | `"OK"`、`"ALL_DOWN"` 等；回傳靜態字串。 |
| `const char *emfor_last_error(void)` | 這個執行緒上一次 `emfor_lookup` 失敗的原因；上一次成功時是空字串。在這個執行緒下一次呼叫 emfor 之前都有效。 |

| 狀態 | 值 | 意義 |
| --- | --- | --- |
| `EMFOR_OK` | 0 | 位址在 `out` 裡。 |
| `EMFOR_UNAVAILABLE` | 1 | store 不能用。 |
| `EMFOR_INCOMPATIBLE` | 2 | store 的格式或某筆記錄讀不懂。 |
| `EMFOR_NOT_FOUND` | 3 | 沒有這個服務。 |
| `EMFOR_ALL_DOWN` | 4 | 沒有 backend 可以選。 |
| `EMFOR_INVALID_ARGUMENT` | 5 | 名稱或緩衝區是 `NULL`、字串不是 UTF-8，或緩衝區太小。只有 C 有這個值。 |

各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。緩衝區用 `EMFOR_ADDR_MAX`（64）一定放得下。標頭檔另外還定義了 `EMFOR_MAJOR`、`EMFOR_MINOR` 和 `EMFOR_PATCH`。

不用開啟也不用關閉：函式庫在第一次查詢時開啟 store。多個執行緒可以同時呼叫 `emfor_lookup`，`fork` 出來的子行程也能用。

能連 shared library 就連 shared library。它只匯出 `emfor_*` 函式，裡面的 LMDB 不會和同一個行程裡的其他 LMDB 衝突；static library 則是原樣帶著 LMDB 的 `mdb_*` 符號。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `Package emfor was not found in the pkg-config search path.` | 還沒裝 `libemfor`，或 `emfor.pc` 在 `pkg-config` 不會找的目錄：設定 `PKG_CONFIG_PATH`。 |
| `error while loading shared libraries: libemfor.so.0.8: cannot open shared object file` | 執行 `ldconfig`。函式庫不在標準目錄時，連結時加上 `-Wl,-rpath,<libdir>`。升到另一個 minor 版本後檔名會改變：重新建置你的程式。 |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或把 [`EMFOR_STORE`](09-clients.md#環境) 指到 store 實際的位置。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把你的使用者加進 daemon 的群組，再重新啟動程式（[權限](09-clients.md#權限)）。 |
