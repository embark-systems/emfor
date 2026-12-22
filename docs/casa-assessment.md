# emfor 安全評估（以 CASA／OWASP ASVS 4.0.3 為對照）

初評：2026-11-19，對象 workspace 0.6.0（commit 287f1c7）。
複查：2026-11-24，對象 main 955b757（0.7.1 之後加 Unreleased）。
補註：2026-12-19，依 `fca3da1`（0.8.1 之後加 Unreleased）更新已變動的文件與 2026-12-18 code review 項目；未重跑全套複查。
方式：Opus 子代理做唯讀靜態審閱，另有 5 項關鍵主張由主 session 抽查屬實（初評）。複查由 Haiku 子代理逐項讀程式碼與 CI 設定，附檔案位置；沒有重跑測試，也沒有查 commit 編號。

## 限制
- 不是授權實驗室的正式 CASA 評估；emfor 本來不在 CASA 的範圍內（自架 daemon，不是存取使用者資料的雲端應用）。
- 條目編號以記憶為準，只到「章」的層級；請以 App Defense Alliance 與 OWASP 官方文件核對。
- 沒跑 cargo audit／deny（需連網），**不代表依賴沒有已知 CVE**。沒跑 fuzz、DAST。
- 複查的「現況」欄來自讀程式碼，行號會隨改動漂移。第 30 項的 unwrap 數量只做到檔案層級，沒有扣掉測試模組。

## 總表
判定欄：初評是 0.6.0 的判定，現況是 2026-11-24 的判定。

| # | 章 | 項目 | 初評 | 現況 | 依據（複查） |
|---|---|---|---|---|---|
| 1 | V1 | 信任邊界與威脅模型文件 | 部分 | 大致符合 | docs/threat-model.md（已提交）：信任邊界、攻擊者與防護對應、已知缺口；SECURITY.md 加了連結；內容只經程式碼核對，沒有第三方審閱 |
| 2 | V2/V6 | peer secret_file：TOCTOU、擁有者、symlink | 部分 | 部分改善 | config.rs `read_secret` 先開檔再檢查那個檔案，擁有者他人會拒絕；symlink 仍跟隨 |
| 3 | V6 | peer 加密與重放防護 | 符合 | 符合 | 另加 EMP4（AES-256-GCM） |
| 4 | V6 | Secret 在記憶體中沒有 zeroize、可 Clone | 不符合 | 大致符合 | peers/crypto.rs：`Secret` 的 Drop 會清除原始 secret 與兩把衍生 key，每個 clone 丟掉時也清；換下的舊 secret 超過 120 秒就丟棄並清除；EMP4 的 key 每次現場衍生、暫存位元組用完清除；`Debug` 不印內容。`Clone` 是有意保留（換 secret 時新舊並存）。沒清的：每個封包的 cipher 狀態、aws-lc-rs 持有的 `LessSafeKey`；沒查其他地方（如讀檔緩衝區）有沒有留副本 |
| 5 | V9 | accept_plaintext 預設 true | 部分 | 已改 | config.rs：預設跟著是否加密（`None => !encrypt`）；0.7.0 相容性變更 |
| 6 | V2/V8 | password_file、tls_key_file 不檢查權限 | 不符合 | 部分改善（只警告） | daemon cli.rs `credential_warnings`；`tls_cert_file`、`ca_file` 不在警告範圍；另有一般檔案與大小上限（change emfor-credential-file-read） |
| 7 | V9 | DB／LDAP／Redis 檢查 tls 預設 false，設 password_file 也不警告 | 不符合 | 部分改善（只警告） | cli.rs：redis、ldap（tls 與 starttls 都沒開）、mysql、pgsql、amqp 會警告；**MongoDB 刻意不警告**（cli.rs 有註解）；預設值仍是 false |
| 8 | V9 | HTTP 檢查 TLS：預設驗證、不跟隨轉址 | 符合 | 符合 | http.rs `Policy::none()`；新增 `ca_file` |
| 9 | V4 | lock_file_mode 預設 0666 | 部分 | 已改 | config.rs：file_mode 0640、lock_file_mode 0660；ch3 與 ch9 已寫 |
| 10 | V4 | client 在 lock 檔不存在時自行建立 | 部分 | 部分改善 | store.rs：資料檔不存在時不建任何檔（有測試）；資料檔在而 lock 不在時 LMDB 以 0644（受 umask 影響）建立；ch9 說要有寫入權限、不要只刪 lock |
| 11 | V4/V14 | include_dir 與 fragment 擁有者／權限檢查 | 符合 | 符合 | config.rs `untrusted`／`read_trusted` |
| 12 | V4/V14 | 主設定檔權限不檢查 | 部分 | 已改 | 主檔也走 `read_trusted`，檢查模式與擁有者（0.7.0） |
| 13 | V5 | DNS 解析、大小與速率限制、TCP 上限 | 符合 | 符合 | dns.rs：TCP 128 連線、閒置 5 秒、EDNS 512–1232、每網段速率限制（預設 100，loopback 不限） |
| 14 | V5 | 後端／plugin 文字清理（Cf、bidi） | 大致符合 | 已改 | checker/mod.rs `escape_unprintable`、`is_format_control` 涵蓋 bidi 覆寫、零寬字元、tag 字元（不是整個 Cf，有文件說明）；2026-12-18 補上 plugin 無效行錯誤訊息、handshake 錯誤與 `[peers]` 變更稽核日誌逃脫 |
| 15 | V5/V12 | exec／plugin 子程序繼承整個環境 | 符合 | 已改 | child.rs `env_clear()`，只傳預設清單與 `env_pass` |
| 16 | V7 | 日誌不洩漏金鑰 | 符合 | 符合（未重讀） | 錯誤訊息只含路徑與原因的規則延續到新讀檔函式 |
| 17 | V8 | store 對所有本機使用者可讀 | 部分 | 已改 | file_mode 預設 0640，store.rs 套用 |
| 18 | V10 | SCA：無 cargo-audit／deny／Dependabot | 不符合 | 已改 | deny.toml；ci.yml 的 deny job（含 fuzz/）；dependabot：cargo ×2、github-actions、docker；無 cargo-audit（deny 已含 advisories） |
| 19 | V10 | SAST／secret scanning | 不符合 | 部分改善 | codeql.yml（rust、python，每週排程）；repo 內沒有 gitleaks／trufflehog 設定；GitHub 的 secret scanning 是倉庫設定，這裡查不到 |
| 20 | V10 | 發佈簽章 | 不符合 | 部分改善 | tools/sign-packages.sh 存在；RELEASING.md 的簽章步驟是條件式（還沒有發版金鑰）；tag 仍是 `-a`；Release 從 0.8.1 起附 SHA256SUMS（只能確認下載完整，不能證明來源）；docs/release-signing.md 已提交（狀態暫停，等第二支 YubiKey／簽章決策） |
| 21 | V10 | Actions 用 tag、Dockerfile 浮動 tag、無 --locked | 部分 | 部分改善 | 所有 `uses:` 釘 40 位 SHA；cargo 指令加 `--locked`；packages/Dockerfile（建出發佈物的那個）釘 digest；13 個 `tests/*/Dockerfile` 仍用浮動 tag（`rust:1-bookworm`、`debian:bookworm-slim` 等，部分映像走建置參數），它們只在測試時建置、不產生發佈物，所以不釘；dependabot 的 docker 設定只看 `/packages`，不看 `tests/`，所以這些映像不會自動收到更新 PR（cargo-deb 與 cargo-generate-rpm 的版本也不在追蹤內） |
| 22 | V10 | fuzz：CI 只做型別檢查 | 部分 | 已改 | fuzz.yml 每晚排程；ci.yml 的 fuzz-build 仍只做型別檢查 |
| 23 | V11 | peer 共享群組金鑰；重啟後重放窗口 | 部分 | 部分（未重新量測） | 時鐘限制 5 秒；前一把 secret 會記錄（0.7.0）；EMP4 計數器每次開機重新開始 |
| 24 | V12 | 資源上限 | 符合 | 符合 | metrics.rs：請求頭 8192 bytes、IO 逾時 5 秒、允許與被拒連線各自 16 連線上限（`forbid_permits` 隔離）；secret 檔 64 KiB |
| 25 | V12 | secret 每秒重讀沒有 timeout | 部分 | 已改 | task.rs：SECRET_READ_WAIT 200 ms、spawn_blocking 加逾時（0.7.0） |
| 26 | V13 | C ABI：catch_unwind、NULL 與長度檢查 | 符合 | 符合 | clients/rust/src/capi.rs（沒有獨立 ffi crate）；2026-12-18 補上 `out_len == 0` 提前拒絕、位址含 NUL byte 回 `EMFOR_INCOMPATIBLE`、緩衝不足不推進 round-robin、成功時清除 `LAST_ERROR` |
| 27 | V13 | 各語言綁定：NUL 檢查、固定緩衝 | 符合 | 符合 | Go、Python（UTF-8 解碼）、Perl（`SvGETMAGIC`）、PHP（throw 後 `RETURN_THROWS()`）都有；C header 本身是純 C 呼叫端，沒有 NUL 檢查 |
| 28 | V13 | /metrics 與 DNS 無驗證 | 符合 | 部分改善 | 新增 `[metrics] allow`（CIDR 白名單）；/metrics 仍無 TLS（手冊寫了怎麼包一層）；DNS 不變 |
| 29 | V14 | systemd 硬化；未設 UMask、ProtectProc、MemoryDenyWriteExecute | 大致符合 | 大致符合 | emfor.service 已有 `UMask=0027`、`ProtectProc=invisible`、`ProcSubset=pid`、`RestrictRealtime=yes`；`MemoryDenyWriteExecute=yes` 是**有意**留成註解：會在執行期產生程式碼的 plugin 在它底下會失敗；daemon 與 `dns` plugin 在 Debian 12（systemd 252）開關都試過；手冊 ch4 與 docs/deploy/daemon.md 已寫怎麼打開；Rocky 沒試 |
| 30 | V14 | 生產程式碼不用 unwrap() | 符合 | 符合（未逐檔扣除測試） | clients/rust/src 非測試程式碼 0 個；其他 crate 只算到含測試的檔案總數；`expect()` 的訊息寫明不變式 |

## 以 Tier 2 送審預期被卡住的項目（現況）
初評的前五項，現在剩下：
1. 發佈物沒有簽章，只有 SHA256SUMS（第 20 項；等發版金鑰）。
2. secret scanning 沒有證據（第 19 項；CodeQL 已有，GitHub 設定要自己確認）。
3. 檢查憑證可能明文傳送：tls 預設仍是 false，只做到警告（第 7 項；MongoDB 不警告）。
已解決：SCA（第 18 項）、預設 lock_file_mode 0666（第 9 項）。

## Tier 3 額外會要的
正式威脅模型與資料流圖；DAST 與人工滲透（DNS 放大、peer UDP 重放、/metrics、惡意後端）；
lock 檔竄改對 LMDB 的影響；金鑰生命週期一致化；SBOM、測試用映像釘 digest；
持續 fuzz（已有每晚排程，但沒有覆蓋率目標）；`systemd-analyze security` 證據。

## 快速補強清單（初評 12 項的現況）
| # | 項目 | 現況 |
|---|---|---|
| 1 | dependabot.yml | 已做 |
| 2 | deny.toml 與 CI deny | 已做 |
| 3 | cargo test 加 `--locked` | 已做 |
| 4 | 權限過寬、tls=false 的警告 | 已做（只警告，不拒絕） |
| 5 | read_secret 先開檔再 fstat 與擁有者；Cf／bidi 跳脫 | 已做 |
| 6 | Secret 加 zeroize | 已做（Clone 有意保留，每份都清；cipher 狀態與函式庫內的 key 沒清） |
| 7 | systemd UMask、ProtectProc、ProcSubset | 已做；`MemoryDenyWriteExecute` 有意留註解（有文件） |
| 8 | Actions 釘 SHA；Dockerfile 釘 digest | Actions 與發佈用 Dockerfile 已做；測試用 Dockerfile 刻意不釘（不影響發佈物） |
| 9 | CI 加 SAST 與 secret scanning | CodeQL 已做；secret scanning 未確認 |
| 10 | 簽章流程納入 RELEASING.md | 部分（條件式，等金鑰） |
| 11 | 排程 fuzz | 已做 |
| 12 | 預設值調整（accept_plaintext、lock_file_mode） | 已做（0.7.0 相容性變更） |

## 整體評語
初評的弱點是流程與預設值：缺自動化掃描與簽章證據，以及少數為相容性保留的寬鬆預設。到 0.7.x 為止，掃描（deny、dependabot、CodeQL、每晚 fuzz）與預設值（lock 與 store 權限、accept_plaintext、主設定檔檢查）都已補上，剩下主要是簽章與 secret scanning 的確認；威脅模型已有文件，但沒有第三方審閱。
這份複查只讀了程式碼與 CI 設定，沒有重跑任何掃描或滲透測試。
