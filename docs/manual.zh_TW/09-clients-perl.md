# 9.3 Perl client

[手冊](README.md) · 上一章：[9.2 Go client](09-clients-go.md) · 下一章：[9.4 PHP client](09-clients-php.md)

Perl 程式用 `Emfor` 模組查某個服務現在有哪個健康的 backend。同一台主機上的 [emfor](01-what-emfor-is.md) daemon 負責檢查 backend，把結果寫進本機的 store；查詢只讀這個 store，不會往網路送任何東西。

本頁以 emfor 0.8.0 為準。所有 client 共通的部分（錯誤、環境變數、權限、執行緒與 `fork`）請看[第 9 章](09-clients.md#所有-client-的共通之處)。

## 需要什麼

- 同一台主機上有同一個發行版的 emfor daemon 在跑（[第 4 章](04-installing.md)）。
- 同一個發行版的 `libemfor`。
- 建置模組：Perl 的標頭檔（Debian 是 `libperl-dev`）、C 編譯器、`make` 和 `pkg-config`。執行時不需要任何 CPAN 模組。

## 安裝

先裝 `libemfor`（需要 Rust 1.85 以上、[cargo-c](https://github.com/lu-zero/cargo-c) 和 C 編譯器）：

```sh
$ git clone --depth 1 --branch v0.8.0 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

再裝模組：

```sh
$ cd ../perl
$ perl Makefile.PL && make -f Makefile.xs
# make -f Makefile.xs install
```

`Makefile.PL` 產生的是 `Makefile.xs`，所以要指定這個檔案；目錄裡原本的 `Makefile` 是用來跑 emfor 自己的測試的。建置時會記下 `libemfor` 的位置。

## 查一個 backend

用到的服務見[範例用到的服務](09-clients.md#範例用到的服務)。

`app.pl`：

```perl
use strict;
use warnings;
use Emfor;

my $service = $ARGV[0] // 'web.svc.emfor';
my $key     = $ARGV[1];    # 只有 sticky 服務用得到

my $addr = eval { Emfor::lookup($service, $key) };
if (my $err = $@) {
    die $err unless ref $err;    # 參數無效
    die "no healthy backend\n" if $err->code eq 'ALL_DOWN';
    die "$err\n";                # "NOT_FOUND: ..."
}
print "$addr\n";
```

```console
$ perl app.pl
127.0.0.1:8080
$ perl app.pl nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ perl app.pl db.svc.emfor
no healthy backend
```

`db.svc.emfor` 是一個設了 `on_all_down = "closed"`、而且 backend 掛掉的服務。

## 連到 backend

Perl 內附的 `IO::Socket::IP` 可以直接吃這個位址。這個程式最多試三次：

```perl
use strict;
use warnings;
use Emfor;
use IO::Socket::IP;

# 回傳一個連到服務某個 backend 的 socket。
sub connect_service {
    my ($service) = @_;
    for (1 .. 3) {
        my $addr = Emfor::lookup($service);    # 失敗就 die：再試也沒用
        my $sock = IO::Socket::IP->new(
            PeerAddr         => $addr,
            Timeout          => 1,
            GetAddrInfoFlags => 0,    # 預設值在某些主機上會拒絕 IPv6
        );
        return $sock if $sock;
    }
    die "no backend of $service accepted the connection\n";
}

my $sock = eval { connect_service($ARGV[0] // 'web.svc.emfor') };
if (!$sock) {
    chomp(my $error = "$@");
    die "$error\n";
}
printf "connected to %s port %s\n", $sock->peerhost, $sock->peerport;
```

```console
$ perl connect.pl
connected to 127.0.0.1 port 8080
$ perl connect.pl v6.svc.emfor
connected to ::1 port 8081
```

`GetAddrInfoFlags => 0` 要留著。測試用的容器除了 loopback 沒有其他 IPv6 位址，不加這一行時，連 `[::1]:8081` 會失敗，訊息是 `Address family for hostname not supported`。

## 參考

`Emfor::lookup($name, $affinity_key)` 回傳 `ip:port`，IPv6 是 `[ip]:port`。affinity key 只有 sticky 服務用得到；`undef` 或 `""` 表示沒有 key。

查詢失敗時會 die 一個 `Emfor::Error` 物件：有 `code`、`message`，當字串用時是 `"CODE: message"`。

| `code` | 意義 |
| --- | --- |
| `UNAVAILABLE` | store 不能用。 |
| `INCOMPATIBLE` | store 的格式或某筆記錄讀不懂。 |
| `NOT_FOUND` | 沒有這個服務。 |
| `ALL_DOWN` | 沒有 backend 可以選。 |

各種錯誤怎麼處理，見[錯誤](09-clients.md#錯誤)。參數含有 NUL 位元組時，die 的是一般字串，開頭是 `Emfor::lookup: invalid argument`，所以呼叫 `code` 之前要先檢查 `ref $@`。

參數是字元字串，會以 UTF-8 傳給函式庫。手上是位元組的話要先解碼（`Encode::decode('UTF-8', $bytes)`），不然非 ASCII 的 affinity key 會選到和其他語言不一樣的 backend。

`fork` 出來的子行程也能用。不用開啟也不用關閉。

## 出問題時

| 訊息 | 怎麼辦 |
| --- | --- |
| `pkg-config --variable=libdir emfor failed: install libemfor (clients/rust, cargo cinstall --features capi) first` | 安裝 `libemfor`，或把 `PKG_CONFIG_PATH` 設成 `emfor.pc` 所在的目錄，再執行一次 `perl Makefile.PL`。 |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | 啟動 daemon，或把 [`EMFOR_STORE`](09-clients.md#環境) 指到 store 實際的位置。 |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | 把你的使用者加進 daemon 的群組，再重新啟動程式（[權限](09-clients.md#權限)）。 |

emfor 升到另一個 minor 版本後，模組要重新建置、安裝。
