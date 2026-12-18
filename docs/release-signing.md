# 發佈金鑰：用 YubiKey 5Ci 建立 emfor 的簽章金鑰

這份是給維護者的一次性流程，不是使用者手冊。它建立一把專用的 emfor 發佈金鑰：

- **主金鑰**（只做認證，`cert`）：離線保存，用來簽發子金鑰、延長期限、撤銷。
- **簽章子金鑰**（`sign`）：放進 YubiKey，日常簽 deb、rpm 與 `SHA256SUMS`。

之後用 `tools/sign-packages.sh` 簽套件（見 [packages/README.md](../packages/README.md) 的 "Signing"）。

**狀態（2026-11-16）**：暫停。第 1 到 3 步做過一次（卡況已查，在 RAM disk 產生過一把測試用的主金鑰與簽章子金鑰），但沒有備份、沒有搬進卡、沒有公佈指紋，也沒有簽過任何 release；那把金鑰隨 RAM disk 卸載或重開機消失，要恢復就從第 2 步重做。暫停的原因：只有一支 YubiKey，先不簽。裡面沒有任何秘密，可以放進 git，但目前沒有被追蹤，要不要提交由維護者決定。

**誰輸入什麼**：所有 PIN、Admin PIN、密碼片語，都由你在彈出的 pinentry 視窗自己輸入，不要貼進終端機，也不要交給任何工具或助手。

## 0. 先決定的兩件事

- [ ] **金鑰的身分（uid）**：`emfor release <一個收得到信的專案信箱>`。公鑰會公開，而且 uid 之後改不掉，**不要用個人信箱**。下面用 `<UID>` 表示。
- [ ] **要不要第二支備用 YubiKey**：要的話，第 4 步要在搬進第一支**之前**先備份（那一步已經寫了），第 6 步再把同一把子金鑰裝進第二支。

## 1. 準備（只做一次）

已裝好：`gnupg` 2.5、`ykman` 5.9、`pinentry-mac`。確認 gpg 用 pinentry-mac：

```bash
mkdir -p ~/.gnupg && chmod 700 ~/.gnupg
printf 'pinentry-program /opt/homebrew/bin/pinentry-mac\n' >> ~/.gnupg/gpg-agent.conf
gpgconf --kill gpg-agent
```

已確認的卡況（YubiKey 5Ci，韌體 5.4.3，OpenPGP 3.4）：卡上沒有金鑰，PIN 重試次數是滿的（看起來是出廠預設），KDF 關閉，觸控政策關閉。韌體 5.2.3 以上支援 ed25519，所以用 ed25519。

## 2. 設定卡片本身

先開 **KDF**（PIN 以雜湊存在卡上），**再**改 PIN。建議的順序是這樣：先改 PIN 再開 KDF 的話，我印象中 PIN 會需要重設，但我沒有查證這點；這張卡目前是出廠 PIN，照這個順序最不會出問題。

```bash
gpg --card-edit
```

在 `gpg/card>` 提示下依序輸入：

1. `admin`
2. `kdf-setup`（要 Admin PIN；出廠預設是 `12345678`）
3. `passwd`，然後選 `1` 改 PIN、選 `3` 改 Admin PIN；新的 PIN 與 Admin PIN 請存在密碼管理器
4. `quit`

觸控政策：簽章時要碰一下卡。

```bash
ykman openpgp keys set-touch sig on
```

- `on`：每次簽章都要碰；一次發版約要碰 3 到 4 次（rpm、deb 的 `.asc`、`SHA256SUMS.asc`）。
- 想少碰幾次可用 `cached`（15 秒內只碰一次）。
- **不要用 `fixed` 或 `cached-fixed`**：它們不能再改回來。

如果 `ykman` 或 `gpg` 回報連不上卡，是另一個程式佔住了：`gpgconf --kill scdaemon` 之後再試。

- [ ] 已改 PIN 與 Admin PIN，並存好
- [ ] `gpg --card-status` 顯示 `KDF setting ......: on`
- [ ] `ykman openpgp info` 顯示簽章觸控政策為 On（或 Cached）

## 3. 在 RAM disk 上產生金鑰

主金鑰不要落到硬碟上。先放掉卡，再換到暫時的 `GNUPGHOME`。

```bash
gpgconf --kill all
diskutil erasevolume HFS+ gpgtmp $(hdiutil attach -nomount ram://65536)
```

**接下來的指令都在同一個終端機分頁做**（要保留 `GNUPGHOME`）：

```bash
export GNUPGHOME=/Volumes/gpgtmp/gnupg
mkdir -m 700 "$GNUPGHOME"
printf 'pinentry-program /opt/homebrew/bin/pinentry-mac\n' > "$GNUPGHOME/gpg-agent.conf"
```

主金鑰：ed25519，只做認證，5 年。會彈出視窗要你設**密碼片語**（這是主金鑰的密碼，與 YubiKey 的 PIN 不同，也要存好）。

```bash
gpg --quick-generate-key "<UID>" ed25519 cert 5y
gpg --list-keys --with-colons | awk -F: '/^fpr/{print $10; exit}'
```

第二行印出主金鑰的指紋，下面用 `<FPR>` 表示。簽章子金鑰：ed25519，2 年。**這個指令只跑一次**：每跑一次就多一把子金鑰（2026-11-16 實際發生過一次，跑了兩次，後來用 `gpg --edit-key <FPR>`、`key 2`、`delsubkey`、`save` 刪掉多的那把）。

```bash
gpg --quick-add-key <FPR> ed25519 sign 2y
```

- [ ] `gpg --list-secret-keys --with-subkey-fingerprints` 顯示一把 `sec`（認證）和**恰好一把** `ssb`（簽章）；在備份之前確認，不然多的那把也會進備份

## 4. 備份，然後才搬進卡

**`keytocard` 是搬移，不是複製**：搬完之後，金鑰檔裡只剩一個指向卡的空殼。所以備份、公鑰、撤銷憑證都要在搬之前做完。

建立加密的備份映像並放到 USB（`<USB>` 是你的 USB 磁碟名稱）：

```bash
hdiutil create -size 8m -fs HFS+ -encryption AES-256 -volname emfor-key-backup -o /Volumes/<USB>/emfor-key-backup.dmg
hdiutil attach /Volumes/<USB>/emfor-key-backup.dmg
```

建立映像時會要你設一個密碼（也存好）。把秘密金鑰與撤銷憑證匯出進去：

```bash
gpg --armor --export-secret-keys <FPR> > /Volumes/emfor-key-backup/emfor-release-secret.asc
gpg --gen-revoke <FPR> > /Volumes/emfor-key-backup/emfor-release-revoke.asc
gpg --armor --export <FPR> > /Volumes/emfor-key-backup/emfor-release-public.asc
cp /Volumes/emfor-key-backup/emfor-release-public.asc ~/emfor-release-public.asc
hdiutil detach /Volumes/emfor-key-backup
```

- 公鑰那份已複製到 `~/emfor-release-public.asc`：**RAM disk 卸掉之後什麼都不剩**，公鑰一定要先放到別處。
- 撤銷憑證的原因選 `0`（沒有指定原因），說明留空；它是在金鑰遺失或外洩時才用的。
- **備份至少兩份**，放在不同的地方、離線：複製那個 `.dmg` 到第二支 USB。密碼片語與映像密碼不要和備份放在同一處。

搬進 YubiKey：

```bash
gpg --edit-key <FPR>
```

在 `gpg>` 提示下：

1. `key 1`（選到簽章子金鑰，該行前面會出現 `*`）
2. `keytocard`
3. 選 `1`（簽章槽）；會要主金鑰的密碼片語和卡的 **Admin PIN**
4. `save`

- [ ] 備份已複製到至少兩處，並確認能 `hdiutil attach` 並看到三個檔案
- [ ] 公鑰在 `~/emfor-release-public.asc`
- [ ] `gpg --list-secret-keys` 現在顯示 `ssb>`（`>` 表示金鑰在卡上）

## 5. 驗證並清理

換回正常的 gpg 環境，匯入公鑰，確認它看得到卡上的金鑰：

```bash
unset GNUPGHOME
gpgconf --kill all
gpg --import ~/emfor-release-public.asc
gpg --card-status
```

`Signature key` 應該是子金鑰的指紋。實際簽一次（會要 PIN，並要你碰卡）：

```bash
echo test | gpg --local-user <FPR> --clearsign
```

如果 gpg 說它找不到可簽章的金鑰，改用子金鑰指紋並在後面加 `!`（`gpg --list-keys --with-subkey-fingerprints` 可以查）。

確認成功後，卸掉 RAM disk；暫時目錄與裡面的主金鑰就消失了：

```bash
diskutil eject /Volumes/gpgtmp
```

- [ ] 簽章成功，且簽的時候要碰一下卡
- [ ] RAM disk 已卸掉；主金鑰現在只存在於離線備份

## 6. 第二支 YubiKey（選用）

從備份把子金鑰裝進第二支，作法是重做第 3 步的環境，匯入備份再 `keytocard`（卡的設定要先做第 2 步）：

```bash
gpgconf --kill all
diskutil erasevolume HFS+ gpgtmp $(hdiutil attach -nomount ram://65536)
export GNUPGHOME=/Volumes/gpgtmp/gnupg; mkdir -m 700 "$GNUPGHOME"
printf 'pinentry-program /opt/homebrew/bin/pinentry-mac\n' > "$GNUPGHOME/gpg-agent.conf"
hdiutil attach /Volumes/<USB>/emfor-key-backup.dmg
gpg --import /Volumes/emfor-key-backup/emfor-release-secret.asc
```

然後同第 4 步的 `gpg --edit-key <FPR>`、`key 1`、`keytocard`、`1`、`save`，換成第二支卡之後再做一次，最後 `hdiutil detach`、`unset GNUPGHOME`、`diskutil eject /Volumes/gpgtmp`。

## 7. 公佈指紋

- [ ] `SECURITY.md` 寫上主金鑰指紋與子金鑰到期日
- [ ] embark.systems 的網站頁面寫同一個指紋
- [ ] 每個 release 的說明寫同一個指紋
- [ ] 公鑰檔放進 release 的附件（`tools/sign-packages.sh sign` 會輸出 `emfor-release.asc`）

指紋要在三處一致，使用者才能發現被偷換的金鑰。**在這三處都公佈之前，套件維持未簽章。**

## 8. 用在簽套件

`tools/sign-packages.sh sign` 的 `SIGN_KEY` 填主金鑰指紋，gpg 會用卡上的簽章子金鑰（不行就用第 5 步的 `<子金鑰指紋>!`）：

```bash
SIGN_KEY=<FPR> tools/sign-packages.sh sign packages/dist
tools/sign-packages.sh verify packages/dist
```

**rpm 還沒解決**：`rpmsign` 是 Linux 工具，容器碰不到 YubiKey。可能的路線，都還沒試過：

- Homebrew 的 `rpm`（6.1.0）；不確定有沒有帶 `rpmsign`，要裝了才知道。
- 一台 Debian 的 UTM VM，把 YubiKey 用 USB 轉進去。
- 只有 deb 和 `SHA256SUMS` 在 Mac 上簽，rpm 另外處理。

## 9. 之後的維護

- **子金鑰快到期（2 年）**：從備份在 RAM disk 環境匯入，`gpg --quick-set-expire <FPR> 2y <子金鑰指紋>` 延長（或再加一把新子金鑰），重新匯出公鑰並公佈；使用者重新匯入公鑰即可，指紋不變。
- **YubiKey 遺失或損壞**：用備份在新卡重做第 6 步，不需要換主金鑰；撤銷舊子金鑰：`gpg --edit-key <FPR>` → `key 1` → `revkey`，再公佈新的公鑰。
- **主金鑰外洩（備份被偷）**：匯入撤銷憑證並公佈（`gpg --import emfor-release-revoke.asc` 然後匯出公鑰），在三處公告，建立新的發佈金鑰並公佈新指紋。
- **主金鑰到期（5 年）**：從備份延長；它也是離線的。

## 還沒驗證的事

這份流程是依 gpg 2.5 與 YubiKey 5.4.3 的文件和我讀到的卡況寫的，**還沒有照著做過一次**。`ykman openpgp keys set-touch`、`kdf-setup`、`keytocard` 的實際提示字樣，可能與上面寫的有些出入，照螢幕上的提示為準。
