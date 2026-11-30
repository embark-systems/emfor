# 9.4 PHP client

[手冊](README.md) · 上一章：[9.3 Perl client](09-clients-perl.md) · 下一章：[9.5 Python client](09-clients-python.md)

PHP script 透過 `emfor` 擴充模組查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.1 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- 同一個發行版的 `libemfor`。
- PHP 8.1 以上。建置擴充模組：PHP 的開發檔案（Debian 是 `php-dev`）、C 編譯器、`make` 和 `pkg-config`。

## 安裝

先裝 `libemfor`（需要 Rust 1.85 以上、[cargo-c](https://github.com/lu-zero/cargo-c) 和 C 編譯器）：

```sh
$ git clone --depth 1 --branch v0.8.1 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

再裝擴充模組。`phpize` 會寫出自己的 Makefile，所以把原始碼複製一份再建置：

```sh
$ mkdir -p /tmp/emfor-php
$ cp ../php/config.m4 ../php/emfor.c ../php/emfor_arginfo.h /tmp/emfor-php/
$ cd /tmp/emfor-php && phpize && ./configure --enable-emfor && make
# make install
```

在 PHP 會載入的 ini 檔裡加上 `extension=emfor` 啟用它（`php --ini` 會列出有哪些檔案）。Debian 的 PHP 8.4 套件這樣做：

```sh
# echo 'extension=emfor' > /etc/php/8.4/mods-available/emfor.ini
# phpenmod emfor
$ php -m | grep emfor
emfor
```

你跑的每個 PHP minor 版本都要各建置一次。裝好後要重新啟動 PHP-FPM 或網頁伺服器。

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`app.php`：

```php
<?php
$service = $argv[1] ?? 'web.svc.emfor';
$key = $argv[2] ?? null;    // 只有 sticky 服務用得到

try {
    $addr = Emfor\lookup($service, $key);
} catch (Emfor\LookupException $e) {
    fwrite(STDERR, $e->getMessage() . "\n");   // "NOT_FOUND: ..." 之類
    exit(1);
}
echo $addr, "\n";
```

```console
$ php app.php
127.0.0.1:8080
$ php app.php nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## 連到 backend

位址可以直接放進 `tcp://` URL，IPv6 也一樣。這個 script 最多試三次：

```php
<?php
/** 回傳一個連到服務某個 backend 的 stream。 */
function connect_service(string $service)
{
    for ($attempt = 1; $attempt <= 3; $attempt++) {
        $addr = Emfor\lookup($service);    // 失敗就丟例外：再試也沒用
        $conn = @stream_socket_client("tcp://$addr", $errno, $error, 1.0);
        if ($conn !== false) {
            return $conn;
        }
    }
    throw new RuntimeException("no backend of $service accepted the connection: $error");
}

try {
    $conn = connect_service($argv[1] ?? 'web.svc.emfor');
} catch (RuntimeException $e) {    // LookupException 也是一種
    fwrite(STDERR, $e->getMessage() . "\n");
    exit(1);
}
echo 'connected to ', stream_socket_get_name($conn, true), "\n";
```

```console
$ php connect.php v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` 是一個 backend 用 IPv6 的服務。

## 在 PHP-FPM 底下

每個 worker 行程都是各自獨立的 client。和命令列比起來有兩點不同：

- **群組。** pool 的使用者要在 daemon 的群組裡（`usermod -aG emfor www-data`），加完要重新啟動 PHP-FPM。
- **環境變數。** PHP-FPM 會清掉 worker 的環境變數（`clear_env`，預設開啟），所以替服務設定的 `EMFOR_STORE` 傳不到 worker。要寫在 pool 的設定裡：

  ```ini
  env[EMFOR_STORE] = /var/db/emfor/state.mdb
  ```

  只有 store 不在 `/var/lib/emfor/state.mdb` 時才需要設。`EMFOR_MAX_STALENESS` 也是同樣的做法。

## 參考

`Emfor\lookup(string $name, ?string $affinity_key = null): string` 回傳 `ip:port`，IPv6 是 `[ip]:port`。affinity key 只有 sticky 服務用得到；`null` 或 `""` 表示沒有 key。

查詢失敗時丟出 `Emfor\LookupException`，它是一種 `RuntimeException`：

| `$e->errorCode` | `getCode()` | 意義 |
| --- | --- | --- |
| `UNAVAILABLE` | 1 | store 不能用。 |
| `INCOMPATIBLE` | 2 | store 的格式或某筆記錄讀不懂。 |
| `NOT_FOUND` | 3 | 沒有這個服務。 |
| `ALL_DOWN` | 4 | 沒有 backend 可以選。 |

`getMessage()` 是 `"CODE: message"`。各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。參數含有 NUL 位元組或無效的 UTF-8 時，丟出 `ValueError`。

`pcntl_fork()` 之後也能用，也可以和 `dba` 擴充模組的 `lmdb` handler 同時使用。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `Call to undefined function Emfor\lookup()` | 這個 PHP 沒載入擴充模組：命令列、PHP-FPM 和網頁伺服器各讀各的 ini 檔。啟用後記得重新啟動服務。 |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或設定 `EMFOR_STORE`（PHP-FPM 要寫在 pool 裡）。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把執行 PHP 的使用者加進 daemon 的群組，再重新啟動 PHP（[權限](09-clients.md#權限)）。 |

emfor 升到另一個 minor 版本後，擴充模組要重新建置、安裝。
