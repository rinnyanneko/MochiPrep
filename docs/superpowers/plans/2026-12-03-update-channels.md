# Launcher 更新通道實作計畫

> **For agentic workers:** Use `superpowers:subagent-driven-development` or `superpowers:executing-plans` to implement this plan task by task.

**目標**　使用者可以從 MochiPrep 桌面前端管理 launcher 和切換 Stable／Dev。更新在背景下載並驗簽，由使用者按下安裝才關閉後端。Dev 追蹤 `dev` 分支最新成功發布的 commit，發布不建立 Git tag。

**架構**　GitHub Actions 重用現有六目標打包流程，把已簽章的 Dev 安裝包與 manifest 發到獨立 HTTPS 儲存。Launcher 管理通道、下載和安裝狀態，托盤與 React 前端共用同一個 launcher。

**技術**　Rust、Tauri updater 2.14.1、Tauri CLI 2.12.4、React、Node、GitHub Actions、HTTPS 物件儲存。

**規格來源**　2026-12-03 更新通道討論及後續修正。現有行為見 `docs/LAUNCHER.md`。

## 使用者行為

- 舊安裝與新安裝預設 Stable。Stable 使用已發布的 GitHub Release，啟動時及每 24 小時檢查。Dev 在啟動時及每 15 分鐘檢查。切換通道或重新開啟更新檢查時立即重新查詢。Debug build 不查詢。
- Windows NSIS／MSI、macOS app 和 Linux AppImage 的兩個通道都會背景下載並驗簽。下載完成才顯示「安裝並重新啟動」。按下安裝後沿用現有的後端停止確認，有 agent 正在跑、實盤帳戶已武裝或後端狀態不明時由使用者確認。下載、驗簽失敗或取消確認時，後端繼續運作。套件管理器安裝由套件管理器更新，前端只顯示 Stable 可用版本及正式發布頁。
- 從 Dev 選回 Stable 時，停止追蹤 Dev，保留目前執行的 Dev 版本。畫面顯示「等下一次 Stable 發布」。第一個在切換後發布且比目前安裝版本新的 Stable 下載完成後，使用者可以按安裝並原地升級。離線切換也記錄切換時間，恢復連線時可以接到離線期間剛發布的 Stable。
- 桌面 Settings 提供版本、所選通道、安裝通道、更新檢查開關、更新狀態、開機啟動和後端連接埠。桌面前端也能安裝更新、重啟後端、解除所有已武裝實盤帳戶及退出 MochiPrep。托盤維持可用，首次同意條款、舊資料匯入及後端未啟動時的操作繼續由原生介面處理。一般瀏覽器維持既有網頁功能。
- 已安裝與待安裝的版本各自顯示版本號和短 commit SHA，例如 `0.1.3-dev.42 · a1b2c3d`。Stable 格式相同，例如 `1.0.0 · e4f5a6b`。舊 build 或 manifest 缺少 SHA 時只顯示版本號。
- 關閉更新檢查或切換通道時清除舊提示與未安裝的下載。下載成功不會執行安裝程式。已進入安裝的操作開始後，通道設定等到操作結束才能變更。

## Task 1 — Dev 版本與無 tag 發布

**檔案**　新增 `.github/workflows/dev-update.yml`、`scripts/dev-update.mjs`、`scripts/dev-update.test.mjs`。修改 `.github/workflows/build.yml`、`.github/workflows/release.yml`、`scripts/updater-manifest.mjs` 與對應測試。

- [ ] 取得 Dev HTTPS 下載位置與獨立的 updater 公鑰。上傳憑證只准寫 Dev 路徑，Dev 私鑰只由受分支限制的 CI environment 提供。保留既有 Stable key 及 Release 流程的權限。
- [ ] 先測試版本和 manifest 契約。以現有 Stable `0.1.1`、CI build 42 為例，Dev app 版本為 `0.1.2-dev.42`。驗證 `0.1.1 < 0.1.2-dev.42 < 0.1.2`，且 `dev.42 < dev.43`。缺少任一預期 bundle 或簽章時要拒絕發布。執行 `node --test scripts/updater-manifest.test.mjs scripts/dev-update.test.mjs` 確認新案例先失敗。
- [ ] 以打包時最新已發布 Stable 的「下一個 patch」作為 Dev SemVer 基底，並用遞增的 `GITHUB_RUN_NUMBER` 當 prerelease 序號。產品完整版本用於 launcher、Tauri updater 簽章及 manifest，完整 SHA 編入建置識別。MSI 的 `bundle.windows.wix.version` 使用純數字基底，例如 `0.1.2`。保留相同 WiX UpgradeCode，並用實際安裝包驗證同一 MSI ProductVersion 的 Dev → Dev、Dev → Stable 都原地替換且重啟後確實執行新版。NSIS 與 macOS 也要實測 prerelease 到正式版的升級。這些路徑通過前不得開放公開 feed。
- [ ] `push dev` 先跑程式檢查，再簽章現有六個目標。Actions artifacts 用於 jobs 間搬運。Dev manifest 含版本、SHA 與平台簽章，bundle 路徑用 `/dev/builds/<sha>/<version>/<attempt>/<asset>`，入口用 `/dev/latest.json`。重跑時沿用版本號並改用新的產物路徑，保留先前上傳的位元組。沿用 Stable manifest 的 bundle 對照，Stable 產出繼續用現有 tag 參數及 URL。
- [ ] Stable 與 Dev 共用建置 SHA 欄位，值取實際 checkout 的 `git rev-parse HEAD`。Stable manifest 新增向下相容的 commit 欄位，保留原有版本與 URL。Dev 要求完整 SHA，已發布的舊 Stable manifest 可省略此欄位。測試缺少欄位的舊 manifest 仍可讀取。
- [ ] 先上傳不可覆寫的安裝包並確認可讀，再複查候選 SHA 仍是 `dev` tip、版本高於目前 manifest，最後以條件寫入替換 manifest。並行寫入衝突時重查最新 manifest 和 tip。同一 SHA 已發布時結束此次流程。測試過時 job、同版 rerun、部分上傳和最新 commit 建置失敗，均保留上一次成功版本。
- [ ] 執行 `node --test "scripts/*.test.mjs"`。用測試儲存位置的兩個 commit 驗證匿名下載、簽章以及實際升級。確認 workflow 權限與紀錄均無 Git tag 或 Release 寫入。

## Task 2 — 通道與背景下載

**檔案**　`crates/mochi-launcher-core/src/settings.rs`、`crates/mochi-launcher-core/src/update.rs`、`crates/mochi-launcher/src/app.rs`、`crates/mochi-launcher/src/updater.rs`、`crates/mochi-launcher/src/settings_window.rs`、`crates/mochi-launcher/ui/settings.html`、`crates/mochi-launcher/src/tray.rs`。

- [ ] 先測試舊 settings、未知通道、切換或停用時舊下載才回來、下載／驗簽失敗、連點安裝、取消停止確認及安裝失敗。用 Dev `0.1.2-dev.42` 與 Stable 基準 `0.1.1` 驗證只會在 `0.1.2` 或更高正式版發布後提供安裝。加上回切當時 `0.1.2` 已發布及離線後重連的案例。執行 `cargo test -p mochi-launcher-core`、`cargo test -p mochi-launcher` 確認新增案例先失敗。
- [ ] 在 `LauncherSettings` 持久化 `updateChannel` 和從 Dev 回切 Stable 的 UTC 時間。舊檔案或未知通道只回退通道欄位，保留 port 和條款同意。改回 Dev 或完成安裝 Stable 時清除等待資料。
- [ ] Updater 依通道選固定 endpoint 和公鑰，適用嚴格的 SemVer 遞增。回切時另外比對 GitHub 最新正式 Release 的 `published_at` 與切換時間，且 Release tag 必須與 updater manifest 版本一致。發布資訊或兩者版本暫時對不上時維持等待或重試。以請求世代丟棄舊檢查及舊下載，限制單一下載和單一安裝。狀態提供 `idle`、`checking`、`downloading`、`ready`、`installing`、`waitingForStable` 和 `error`，以及已下載版本識別和可用的下載進度。下載失敗按通道檢查週期重試，也可由使用者按重新檢查。
- [ ] Dev 先比對本機與候選版本的完整 SHA，相同就跳過下載。不同且通過版本遞增與簽章驗證時，才提供安裝。以測試涵蓋同 SHA 的重新打包，以及不同 SHA 但版號較舊的 manifest。
- [ ] 把現有 `apply_update` 流程拆成背景下載驗簽與手動安裝兩個入口。手動安裝必須攜帶畫面所顯示的候選版本識別。取得現有 Restart／Quit 共用停止權時，再確認通道、候選版本及下載狀態。沿用現有交易狀態確認、停止後端、Tauri 安裝和失敗復原。
- [ ] 重跑兩個 Rust 測試套件，驗證下載完成、失敗、過期和取消都不會停止後端，只有有效候選的明確安裝操作能啟動停止流程。

## Task 3 — 桌面前端整合

**檔案**　`apps/web/src/components/LauncherControls.tsx`、`apps/web/src/pages/Settings.tsx`、`crates/mochi-launcher/src/windows.rs`、`crates/mochi-launcher/src/main.rs`、`crates/mochi-launcher/build.rs`，以及 Task 2 的 settings／updater 共用入口。

- [ ] 先測試桌面有更新狀態但下載完前無法安裝、切回 Stable 顯示等待、手動安裝呼叫一次、一般瀏覽器不顯示 launcher 設定，以及桌面橋接失敗時的畫面回饋。以目前桌面視窗標籤與後端 origin 的守門條件加入測試，覆蓋導航到外部網址或後端連接埠已更換的情況。
- [ ] 用獨立、具名的 Tauri IPC 命令提供 launcher 設定讀寫、更新狀態、檢查、安裝、重啟與解除武裝。沿用 `interface_quit`。所有桌面前端命令套用 `check_interface` 並逐項列入 capability。設定寫入與原生 Settings 共用驗證與儲存流程，交易動作共用既有 launcher handler。資料只傳必要狀態，橋接不接受任意下載 URL、檔案路徑或程序命令。
- [ ] 在 React 的 Settings 加入桌面專屬區塊，在現有更新橫幅呈現下載中與可安裝狀態。維持擱置提示的行為，設定頁仍可找到已下載版本。顯示後端狀態及桌面動作，沿用既有的確認與錯誤回饋。
- [ ] 設定頁分別顯示目前安裝的版本與候選更新。更新橫幅標示候選更新。兩處共用格式，以版本號加完整 SHA 的前七碼顯示。測試畫面不會把候選 SHA 配到目前安裝版本，並驗證舊版缺少 SHA 時正確顯示。
- [ ] 執行 `pnpm test`、`pnpm typecheck`、`pnpm build` 和 `cargo test -p mochi-launcher`。在重啟後端或變更 port 後重驗桌面設定，並以一般瀏覽器及外部頁面驗證 launcher 操作無法呼叫。

## Task 4 — 升級驗收與公開發布

**檔案**　`docs/LAUNCHER.md`、`docs/dev/LAUNCHER.md`、`.github/workflows/dev-update.yml`。`crates/mochi-store/migrations/` 供相容性比對。

- [ ] 用各支援平台的實際安裝包，以隔離資料目錄演練 Stable → Dev A → Dev B → 下一個 Stable。驗證 Dev B 背景下載後不會自行重啟、兩個前端入口看到同一狀態、切回後忽略新 Dev，以及下一個 Stable 可原地升級。檢查 x86_64／arm64、Windows NSIS／MSI、macOS app、Linux AppImage 與 `.deb` 的提示行為。
- [ ] 發布 Stable 前，用公開 Dev 已套用的 SQLite migrations 測試升級相容性，至少驗證 vault 可解鎖、既有帳本可讀與 agent 設定保留。公開 Dev 若引入新 migration，接下來的 Stable 必須包含該 migration 或經驗證的相容遷移，再提供給等待回切的使用者。相同結果在 fake OKX 驗證原本的交易停止確認。
- [ ] 文件記錄兩個通道的背景下載行為、回切等待、支援平台及桌面功能。先經既有 Stable 流程提供具備通道選單的 launcher，完成測試環境驗收後再開公開 Dev feed。

## 每個實作階段的完成條件

- [ ] 執行 CodeRabbit review，處理有效發現，再跑該階段的相關檢查。
- [ ] 提交該階段，驗證用於 GitHub 發布的登入為 `rinnyanneko`，再推送分支並開啟或更新 ready-for-review PR。合併需要擁有者明確指示。
