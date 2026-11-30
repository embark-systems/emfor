# 14. 整合

[手冊](README.md) · 上一章：[13. 安全模型](13-security.md) · 下一章：[15. 升級](15-upgrading.md)

這一章說明怎麼讓 proxy、監控、防火牆與路由器跟著 emfor 走。每個做法都會列出 repository 裡測它的測試，以及那個測試寫明的版本。**除非該做法另有說明，寫這份手冊時這些測試都沒有重跑**；下面的結果是 repository 的測試和前一版手冊的紀錄。

所有 proxy 做法都要用 emfor 的 DNS server 和 SRV 記錄（[第 10 章](10-dns.md#srv-記錄)），所以 emfor 的設定裡要有 `[dns]`。它們的限制都一樣：

- emfor 的檢查先發現變化，proxy 再問一次，proxy 才會看到（用下面的設定大約一秒）；
- emfor 停掉時 DNS 不會回答，各個 proxy 會先沿用最後一份清單一段時間；
- 服務沒有 backend 可給時（每個 backend 都被 drain，或在 `on_all_down = "closed"` 下全部 down），emfor 會回 SERVFAIL。

## nginx

開源版 nginx 1.27.3 以上可以從 SRV 回答取得 upstream：

```nginx
resolver 127.0.0.1:5300 valid=1s ipv6=off;    # emfor 的 DNS server，每秒問一次
resolver_timeout 1s;                          # 查詢失敗後很快再問

upstream api {
    zone api 64k;                              # 用 `resolve` 一定要有
    server api.svc.emfor service=http resolve; # 查 _http._tcp.api.svc.emfor
}

server {
    listen 80;
    location / { proxy_pass http://api; }
}
```

| | nginx |
| --- | --- |
| 健康狀態與 drain | 幾秒內跟上，不用 reload。已經開著的連線會繼續開著。 |
| 優先序（`failover`） | 會照做：優先序 0 的當 server，其他的當 `backup`。 |
| 權重（`weighted`） | 會照做（權重 3:1 時，80 個請求中有 60 個）。 |
| SERVFAIL | 沿用最後一份清單；emfor 恢復回答後，要等 `resolver_timeout` 才會跟上（預設 30 s，所以上面設成 `1s`）。 |
| `stream` 模組 | 同樣的 `upstream` 也能用在 TCP。 |
| 測試 | `tests/nginx/run.sh`、`tests/nginx/stream.sh`；nginx 1.30.6 與 1.31.8。 |

`resolver` 要直接指向 emfor，不要指向主機的 resolver。

## HAProxy

```text
resolvers emfor
    nameserver emfor 127.0.0.1:5300
    accepted_payload_size 4096
    hold valid 1s
    resolve_retries 3
    timeout resolve 1s
    timeout retry 1s

backend api
    balance roundrobin
    server-template s 1-4 _http._tcp.api.svc.emfor resolvers emfor resolve-opts allow-dup-ip resolve-prefer ipv4 init-addr none
```

| | HAProxy |
| --- | --- |
| 健康狀態與 drain | 幾秒內跟上，不用 reload。 |
| 優先序、權重 | **不會用**：`failover` 會兩台 backend 都送，權重 3:1 結果是 40:40。請改用 HAProxy 自己的 `backup` 和 `weight`。 |
| 槽 | `1-4` 是最多能用的 backend 數；請設得比服務的 backend 數大。 |
| emfor 停掉時 | 照 `hold` 的時間保留原本的 server。 |
| SERVFAIL | 過了 `hold other`（30 s）就丟掉 server：之後每個請求都會拿到 503。 |
| 到 backend 的 TLS | 加上 `ssl ... sni str(<name>)`；一定要設 `sni`，因為 SRV 目標的名稱不在憑證裡。 |
| name server | 只設一個：同一台主機上的 emfor。設了兩個而它們意見不同時，server 清單會每次查詢都在變；如果好幾個 backend 共用同一個 IP（同一台主機的不同埠），HAProxy 3.4 還會對少數請求回 503（槽位的埠變成 0；400 個請求一輪，6 輪都出現，每個 backend 各有 IP 的 6 輪沒有）。只設一個 name server 在這種情況下也不夠：讓一個 backend 每 1.5 秒停掉再啟動，共用 IP 時 7 輪各 100 個請求，每輪有 0 到 12 個請求在約 3 秒後回 503（6 輪有出現）；每個 backend 各有 IP 時，3 輪各只有 1 個請求失敗，都發生在 backend 停掉期間。FreeBSD 15.1（HAProxy 3.4.4）上同樣的測試，共用 IP 時 4 輪各 100 個請求，每輪有 14 到 38 個回 503；每個 backend 各有 IP 時，4 輪各只有 1 到 2 個失敗。跑的時候取樣 `show servers state`，看到 503 落在沒有位址、port 為 0 的 slot（`s4` 一直是，`s2` 在它的 backend 停掉時是），HAProxy 仍把它們當 running，log 對應 `SC--`。 |
| 測試 | `tests/haproxy/run.sh`、`tests/haproxy/more.sh`；HAProxy 3.4.7 與 2.8.31，以及 FreeBSD 15.1 上的 3.4.4。 |

## Caddy

```text
:80 {
    reverse_proxy {
        dynamic srv {
            name _http._tcp.api.svc.emfor
            refresh 1s
            resolvers 127.0.0.1:5300
            grace_period 30s
        }
        transport http {
            resolvers 127.0.0.1:5300
        }
        lb_try_duration 2s
        lb_try_interval 100ms
    }
}
```

第二個 `resolvers`（在 `transport http` 底下）是給 `10-0-0-11.api.svc.emfor` 這類 SRV 目標名稱用的，Caddy 要連到這些名稱。少了它，Caddy 會去問主機的 resolver，那主機的 resolver 就得轉送這個 zone。`grace_period` 讓查詢失敗時保留上一份清單。測試：`tests/caddy/run.sh`，Caddy 2.11.9。

## Prometheus

### 抓取 emfor 找到的 backend

```yaml
scrape_configs:
  - job_name: api
    dns_sd_configs:
      - names: ["_http._tcp.api.svc.emfor"]
        type: SRV
        refresh_interval: 5s
```

`dns_sd_configs` 用的是主機的 resolver，所以主機的 resolver 必須轉送整個 zone（[第 10 章](10-dns.md#從主機的-resolver-轉送)）。檢查失敗或被 drain 的 backend 會**直接從目標裡消失**：它的 `up` 序列就此中斷，而不是變成 0。這種做法適合看「現在正在服務的 backend」；想看到 `up == 0`，請另外留一份靜態清單。測試：`tests/prometheus/run.sh`，Prometheus 3.16.0。

### 抓取 emfor 本身

```yaml
scrape_configs:
  - job_name: emfor
    static_configs:
      - targets: ["127.0.0.1:5301"]
```

[examples/prometheus/emfor-rules.yml](../../examples/prometheus/emfor-rules.yml) 有一組根據 emfor metrics 寫的告警規則：`EmforMetricsDown`、`EmforServiceAllDown`、`EmforBackendUnhealthy`、`EmforBackendFlapping`、`EmforBackendCheckErrors`、`EmforBackendNotChecked` 與 `EmforStoreCommitFailing`。store 快滿、plugin 和 peer 都沒有規則；需要的話，請用 `emfor_store_used_bytes`、`emfor_plugin_up` 和 `emfor_peer_up` 自己加。這些規則附有 `promtool` 單元測試，放在 `emfor-rules.test.yml`：

```sh
$ promtool check rules examples/prometheus/emfor-rules.yml
$ promtool test rules examples/prometheus/emfor-rules.test.yml
```

## Vector

[Vector](https://vector.dev) 可以讀 emfor 的兩種輸出：metrics 和 JSON log。[examples/vector/vector.yaml](../../examples/vector/vector.yaml) 把兩種寫在同一份設定裡。

### Metrics

```yaml
sources:
  emfor_metrics:
    type: prometheus_scrape
    endpoints: ["http://127.0.0.1:5301/metrics"]
    scrape_interval_secs: 15
```

Vector 不會替 endpoint 補上 `/metrics`，要把完整路徑寫出來。這個來源會把每條序列變成 Vector 的 metric，標籤變成 tag，例如 `emfor_backend_state` 帶 `service`、`backend` 和 `state`。要從別台主機抓，請設 `[metrics] listen` 和 `allow`（[第 12 章](12-operating.md#metrics)）；沒有 TLS，也沒有帳號驗證。

### JSON log

```yaml
sources:
  emfor_log:
    type: file
    include: ["/var/log/emfor.log"]

transforms:
  emfor_json:
    type: remap
    inputs: [emfor_log]
    drop_on_error: true
    source: |
      . = parse_json!(.message)
```

這要先設 `[log] format = "json"`（[第 12 章](12-operating.md#json-行)）。不是 JSON 的行會讓 `parse_json!` 失敗，`drop_on_error: true` 會把它丟掉；emfor 讀設定檔之前寫的那幾行就是這樣，丟掉正好。沒有這個設定，Vector 會把這種行原封不動往下傳。一次狀態變更會變成一筆事件，`event`、`service`、`backend`、`from`、`to`、`reason`、`level` 和 `timestamp` 都在最上層，例如 `from` 是 `healthy`、`to` 是 `unhealthy`、`reason` 是 `Connection refused (os error 111)`。沒有 reason 時 `reason` 是 `-`，`level` 是大寫。只有這些欄位是穩定的（[第 12 章](12-operating.md#json-行)）；`clock_jumped` 和其他行都可能改。

測試：`tests/vector/run.sh`，Vector 0.62.0：停掉一個 backend，會看到一筆 `backend_state_changed` 事件，metrics 也帶著標籤進來。這個測試是從檔案讀 log。

**journald。** 用 systemd 時，emfor 的 log 在 journal 裡，Vector 的 `journald` 來源會把 JSON 那一行放在 `message`，所以同一個 `parse_json!(.message)` 就行（[examples/vector/vector-journald.yaml](../../examples/vector/vector-journald.yaml)）。這個來源要有 `data_dir`，用來記住讀到 journal 的哪裡。測試：`tests/vector/journald.sh`，Vector 0.62.0：在 Debian 13 container 裡把 emfor 當 systemd unit 跑，會收到同樣的事件。

**FreeBSD。** log 會送進 syslog，JSON 前面有一段前綴（見 [SNMP 那一節](#舊式網管snmp-與-hook)的「讀 log」）。把它交給 `sed -un 's/^[^{]*{/{/p'`：它會切掉第一個 `{` 之前的字，沒有 `{` 的行整行丟掉；輸出再交給 Vector 的 `stdin` 來源（[examples/vector/vector-stdin.yaml](../../examples/vector/vector-stdin.yaml)）。Vector 的 `syslog` 來源讀的是 Unix stream socket，而 syslogd 寫的是 datagram，所以不要讓它直接接 syslogd。`tests/vector/run.sh` 在 Linux 上用帶前綴的行測過 `sed` 加 `stdin` 來源，`sed` 那一行也在 FreeBSD 15.1 上跑過。**Vector 本身沒有在 FreeBSD 上跑過：** 寫這段時，15.1 arm64 的套件庫裡沒有 Vector 套件，請在別台主機跑 Vector，或自己編譯。

## pf（FreeBSD）

pf 可以用 `rdr` 規則把連線分散到一個表裡的位址。[examples/pf/emfor-pf-table.sh](../../examples/pf/emfor-pf-table.sh) 每秒更新一次這個表，讓它和 emfor 的 SRV 回答中優先序最低的那些一致：

```text
table <api> persist
rdr pass on $ext_if inet proto tcp from any to $vip port 80 -> <api> port 8000 round-robin
```

```sh
# emfor-pf-table.sh loop api.svc.emfor api
```

- 每個 backend 都必須用 `rdr` 規則裡的 port。
- backend 從表裡移除時，已經開著的連線不會被切斷。
- 不會用到權重；`failover` 只會把第一台 backend 放進表。
- 收到 SERVFAIL 時會清空這個表，pf 則會丟掉沒辦法導向的連線；把 `EMPTY` 設成一個沒有任何程式在聽的本機位址，這些連線就會很快失敗。emfor 沒回答時，表維持原樣。
- 測試：`tests/pf/run.sh`，FreeBSD 15.1（手動跑，不在 CI 裡）。IPv6 沒有測過。

## 用 ExaBGP 做 anycast

幾台主機持有同一個位址。每台都跑服務、emfor 和 [ExaBGP](https://github.com/Exa-Networks/exabgp)，只有自己的服務健康時，才用 BGP 向路由器公告這個位址；路由器把流量送到其中一台有公告的主機。[examples/exabgp/emfor-exabgp.sh](../../examples/exabgp/emfor-exabgp.sh) 負責串接兩邊：ExaBGP 把它當 process 執行，它每秒問一次 `emfor status`。

每台主機先把位址加到 loopback 介面（也要寫進網路設定，重開機後才會還在），再讓 emfor 檢查**這台主機自己的**服務：

```sh
# ip addr add 192.0.2.10/32 dev lo
```

```toml
[services."web.svc.emfor"]
check = "http"
backends = ["127.0.0.1:80"]
peers = false
```

`peers = false` 讓這個服務不加入 [peer group](11-peer-groups.md)：`127.0.0.1:80` 在每台主機上是不同的 server，不能讓主機之間一起投票。

ExaBGP 的設定如下，路由器位址和 AS 編號換成你自己的：

```text
process emfor {
    run /usr/local/libexec/emfor-exabgp.sh -s web.svc.emfor -r 192.0.2.10/32;
    encoder text;
}
neighbor 198.51.100.1 {
    router-id 198.51.100.11;
    local-address 198.51.100.11;
    local-as 65001;
    peer-as 65000;
    hold-time 9;
    api {
        processes [ emfor ];
    }
}
```

另外還要做兩個設定：

- **關掉 ExaBGP 的回應**：在它的環境變數裡設 `exabgp_api_ack=false`。用 systemd unit 時，執行 `systemctl edit exabgp` 加上：

  ```ini
  [Service]
  Environment=exabgp_api_ack=false
  ```

  ExaBGP 預設每收到一個指令就回一行到腳本的輸入，而腳本不會讀。實測過一次：讓腳本送 20,001 個指令、完全不讀回應，ExaBGP 處理到第 13,105 個就停住（64 KiB 的 pipe 大約裝得下這麼多回應），BGP 連線跟著中斷；設了這個變數就全部處理完。這支腳本只在狀態改變時送指令，所以要跑很久才會碰到。

- **讓 ExaBGP 讀得到 store**（[誰能讀取 store](12-operating.md#誰能讀取-store)），改完重新啟動 ExaBGP：

  ```sh
  # usermod -g emfor -aG emfor exabgp
  ```

  哪一半有作用，要看 ExaBGP 怎麼啟動。用 root 啟動時，它自己切換成使用者 `exabgp`：主要群組換成這個使用者的主要群組，啟動時帶著的附加群組保留下來，成員名單裡列了這個使用者的群組不會加進來。直接用這個使用者啟動時（Debian 的 unit 就是這樣：`User=exabgp`、`Group=exabgp`），它帶的是成員名單裡列了這個使用者的群組，主要群組不算數。沒有權限時，腳本會在 ExaBGP 的 log 寫下 `status exit 2` 和 `Permission denied`，而且永遠不公告。

連續 5 次查到健康，腳本才公告路由；只要有一次不健康就收回：服務全部 down（被 drain 的 backend 也算 down）、daemon 是 stale 或 stopped，或讀不到 store。腳本問的是 `emfor status`，因為在 `on_all_down = "open"` 下，就算 backend down 或 daemon 停了，`emfor lookup` 仍然會回答，結束狀態是 0。沒有任何主機健康時，沒有人公告這個位址，路由器就沒有到它的路由。腳本的選項寫在檔頭註解。

### 維運

- 要讓一台主機退出，在它的 backend 上設 `drain = true` 再 reload emfor（[drain](12-operating.md#用-drain-做滾動部署)）；拿掉 drain 就會回來。
- 設定沒改的 reload 不會動到路由。重新啟動 emfor 可能讓路由短暫收回：立即重啟 8 次有 3 次收回，流量在另一台主機上停留約 5 秒。
- 請從外部監控路由有沒有跟著服務走，原因是下表最後一列：

| 腳本的狀況 | 結果 |
| --- | --- |
| 服務健康時死掉 | ExaBGP 重新啟動它，路由保留。 |
| 服務 down 時死掉 | 重新啟動的腳本第一次查詢就收回，不是它公告的路由也一樣。 |
| 一再死掉 | ExaBGP 放棄並結束，路由跟著收回。 |
| 卡住 | **路由一直留著**，不管服務變成怎樣。ExaBGP 不會發現。 |

下表是路由器改路由所花的時間。檢查用預設值（`interval` 2 s、`timeout` 1 s、`rise` 2、`fall` 3），在 Docker 網路上用這支腳本較早的版本量測，每項一到幾次，BIRD 路由器只隔一個 hop：

| 事件 | 時間 |
| --- | --- |
| backend 停掉 | 4.9 到 6.3 s |
| backend 恢復 | 7.1 到 8.8 s |
| emfor 停止 | 0.8 s |
| emfor 被 `kill -9` | 3.2 到 3.5 s |
| `drain = true` 加 reload | 0.2 s |
| 取消 drain | 4.1 s |
| ExaBGP 被 `kill -9` | 0.01 s |
| 主機斷網（`hold-time 9`，只量一次） | 6.1 s；102 個請求失敗 15 個 |

整台主機消失是由 BGP 發現，不是 emfor，所以要多久取決於 hold time。這些量測中，7 輪有 3 輪在路由恢復後約 7 到 13 秒出現 1 到 4 個請求逾時（上限 0.3 秒），原因沒有查出來。

測試：`tests/exabgp/run.sh`，寫這份手冊時跑過，版本是 ExaBGP 4.2.21 與 BIRD 2.0.12（Debian 12 套件）。它用容器搭兩台主機和一台路由器，測 backend 故障、emfor 停止與被 kill、腳本死掉一次、drain，以及兩種啟動 ExaBGP 的方式（systemd unit 用一支設定相同使用者和群組的替身代替）。它不量時間；腳本一再死掉或卡住的情況，只在較早的量測裡試過。真實路由器、其他 BGP daemon、多條等價路徑（ECMP）、IPv6、systemd 底下的 ExaBGP 和 FreeBSD 都沒有試過。

## Nagios、Icinga 與其他監控

### 監看 emfor：check_emfor.sh

[examples/nagios/check_emfor.sh](../../examples/nagios/check_emfor.sh) 會讀 `emfor status --json`（需要 `jq`），再照 Nagios 外掛的慣例回報：

```console
$ check_emfor.sh -s web.svc.emfor
EMFOR WARNING - web.svc.emfor: 2 of 3 healthy (127.0.0.1:7002 WARNING - slow on 7002) | 'web.svc.emfor_healthy'=2;3;1;0;3
```

| 狀態 | 何時 |
| --- | --- |
| CRITICAL (2) | daemon 是 stale 或 stopped，或健康的 backend 少於 `-c` 個（預設 1）。 |
| WARNING (1) | 健康的 backend 少於 `-w` 個（預設：所有沒被 drain 的 backend）。 |
| UNKNOWN (3) | `emfor` 或 `jq` 跑不起來、讀不到 store，或沒有這個服務。 |

被 drain 的 backend 不列入計算。跑監控的使用者需要和應用程式一樣的 store 存取權限（[第 12 章](12-operating.md#誰能讀取-store)）。

### 把 Nagios 外掛當成檢查

`exec` 檢查是用 `EMFOR_IP` 和 `EMFOR_PORT` 把 backend 傳進去，不是用參數。[examples/nagios/emfor-exec.sh](../../examples/nagios/emfor-exec.sh) 會把它們轉成 `-H` 和 `-p`，再去執行外掛：

```toml
[services."web.svc.emfor"]
check = "exec"
backends = ["10.0.0.11:80", "10.0.0.12:80"]
interval = "10s"
timeout = "5s"
check_options = { command = ["/usr/local/libexec/emfor-exec.sh", "/usr/local/libexec/nagios/check_http", "-u", "/healthz"] }
```

外掛的結束狀態就是 emfor 的結果：0 是 up，1（WARNING）和 2（CRITICAL）是 down，3（UNKNOWN）和其他值是 error；輸出的第一行就是 reason。加 `--warning up` 會把 WARNING 算成 up；`--host-flag` 和 `--port-flag` 可以換掉旗標。兩支腳本都由 `tests/nagios/run.sh` 搭配替身外掛測過；真正的 Monitoring Plugins、Nagios、Icinga 和 Zabbix 都沒有試過。

## 舊式網管：SNMP 與 hook

emfor 沒有 SNMP agent 或 trap 發送功能，狀態變化時也沒有可以跑的指令。enterprise OID 要向 IANA 申請，MIB 要有人維護，SNMPv3 又要用 MD5、SHA 和 AES，這和[第 13 章](13-security.md#fips)對 emfor 所用演算法的說法對不起來。hook 則要先決定：指令卡住、失敗，或同一個一直震盪的 backend 讓它跑上千次，該怎麼辦。emfor 給你的是每一次狀態變化的穩定紀錄，小程式可以把它轉成對方系統要的東西。

**輪詢 `emfor status --json`。** 每個 backend 最近 20 次狀態變化都在 `history`（[第 12 章](12-operating.md#emfor-status)）。[examples/snmp/emfor-snmp-trap.sh](../../examples/snmp/emfor-snmp-trap.sh) 會記住它送過的最新一筆變化，對每一筆更新的變化用 net-snmp 的 `snmptrap` 送一個 SNMPv2c trap。用 cron 或 systemd timer 跑，間隔要夠短，別讓兩次執行之間累積超過 20 次變化：

```console
$ emfor-snmp-trap.sh -H nms.example.net -o 1.3.6.1.4.1.99999.1 -c secret
```

`1.3.6.1.4.1.99999` 代表**你自己的** enterprise number；trap 是 `OID.1`，帶服務、backend、舊狀態、新狀態和原因這幾個字串（`OID.2` 到 `OID.6`）。MIB 請自己照這些寫。第一次執行什麼都不送，只記下目前的位置。手冊在 Debian 12 container 裡用 net-snmp 5.9.3 的 `snmptrapd` 實際跑過：停掉再啟動一台 backend，每次變化各收到一個 trap，下一次執行不再重送。它沒有對別家的管理站送過 trap。daemon 重啟之後，每台 backend 都會從 `unknown` 變成 `healthy`，腳本會為這些變化各送一個 trap，接收端要預期這一波。community 字串是明文送出的；要用 SNMPv3 的話，請另外給 `snmptrap` 它自己的選項，例如放在 `snmp.conf`，並把腳本的參數改成對應的樣子。

**讀 log。** 設了 `[log] format = "json"`（[第 12 章](12-operating.md#json-行)），狀態變化就是一行 `event` 為 `backend_state_changed` 的 JSON。rsyslog 的 `omprog`，或讀 journal 的程式（`journalctl -u emfor -o cat -f`）可以每來一行就處理一行，沒有輪詢的延遲。讀設定檔之前的行是文字，程式要略過不是 JSON 的行。

FreeBSD 上，rc 腳本把 log 以 tag `emfor` 送進 syslog，`syslog.conf` 的一條規則可以把它一行一行接給程式：`daemon.notice	|/usr/local/bin/on-emfor-line`（改完 `service syslogd restart`）。每一行在 JSON 前面都有 syslog 的前綴（`Nov 24 22:38:29 host emfor[3262]: `），程式要把第一個 `{` 之前的東西切掉。手冊在 FreeBSD 15.1 上試過：用 `daemon -S -T emfor` 跑設了 `format = "json"` 的 emfor 本身，把一個 backend 停掉再起來，三次狀態變化各是一行，`event`、`service`、`backend`、`from`、`to` 都在最上層；前面「config file read」那行是文字，如上所述。另外用替身程式送過一行 3008 bytes 的 JSON，同一條規則也完整送到。

**讓管理站來問。** net-snmp 的 `snmpd` 可以用 `extend` 把一個指令的輸出開放出去，管理站再用 SNMP GET 讀：

```text
extend emfor-web /usr/local/bin/check_emfor.sh -s web.svc.emfor
```

結果和輸出在 `NET-SNMP-EXTEND-MIB`（`nsExtendResult` 和 `nsExtendOutput1Line`）。`snmpd` 用它自己的使用者執行指令，這個使用者需要和應用程式一樣的 store 存取權限（[第 12 章](12-operating.md#誰能讀取-store)）。這一行在 Debian 12 container 裡對 `snmpd` 5.9.3 實際跑過（以 root 執行）：每台 backend 都健康時 `nsExtendResult` 是 0，唯一的 backend 停掉後是 2（CRITICAL）。`snmpd` 會把輸出保留 5 秒（`nsExtendCacheTime`），所以變化要過那段時間才看得到。一般的 Debian 安裝沒有這類名稱用的 `NET-SNMP-EXTEND-MIB` 檔案（它在 non-free 的 `snmp-mibs-downloader`），請直接讀數字 OID：`.1.3.6.1.4.1.8072.1.3.2.3.1.4`（結果）和 `.3.1.1`（輸出第一行），後面接名稱的長度與每個字元。

## 會查 SRV 記錄的程式

Go 的 `net.LookupSRV("http", "tcp", "api.svc.emfor")` 查的是 `_http._tcp.api.svc.emfor`，emfor 會回答。這種 client 會拿到每個候選和各自的 port，應該照優先序一個一個試。只拿第一筆記錄的 client 一樣會分散開來，因為記錄的順序會輪替。
