<div align="center">
  <img src="ui/public/favicon.svg" alt="TDM-RS Logo" width="72" height="72" />
  <h1>TDM-RS</h1>
  <p><strong>Windows 原生純 Rust 多執行緒下載器、BT 磁力客戶端與媒體／網盤直鏈解析系統</strong></p>

  <p>
    <img src="https://img.shields.io/badge/Rust-Edition_2024-orange?style=flat-square&logo=rust" alt="Rust Edition 2024" />
    <img src="https://img.shields.io/badge/Tauri-v2-24C8DB?style=flat-square&logo=tauri" alt="Tauri v2" />
    <img src="https://img.shields.io/badge/React-19_+_Tailwind_v4-3B82F6?style=flat-square&logo=react" alt="React 19" />
    <img src="https://img.shields.io/badge/Platform-Windows_10%2F11-0078D6?style=flat-square&logo=windows" alt="Windows" />
    <img src="https://img.shields.io/badge/Lean-4_Formally_Verified-7C3AED?style=flat-square" alt="Lean 4 Formally Verified" />
    <img src="https://img.shields.io/badge/License-Apache_2.0--NC_(De--Claude)-DC2626?style=flat-square" alt="Apache 2.0 + NO CLAUDE License" />
  </p>
</div>

---

**TDM-RS** 結合純 Rust 高併發資料平面與 Tauri v2 輕量桌面介面，提供從高速 HTTP/S 分塊下載、BitTorrent / Magnet P2P、HLS/DASH 串流無損合併，到 **Instagram 個人主頁一鍵全貼文下載**、大陸主流網盤直鏈擷取與瀏覽器即時嗅探的一站式下載體驗。

---

## 核心特性

### 1. 極速 HTTP/S 多執行緒引擎（`tdm-engine`）
- **無鎖 Work-Stealing 排程**：單檔最高支援 64 條併發連線，透過單一 `AtomicU64` 狀態協調與慢連線尾段竊取，避免最後 1% 卡頓。
- **Windows NTFS 稀疏檔案寫入**：使用 `FSCTL_SET_SPARSE` 即時配置檔案空間，省去大檔預先填零等待。
- **崩潰安全斷點續傳**：以嵌入式 `redb` 資料庫持久化分塊位元圖，隨時暫停、關閉或重啟皆可無縫續傳。

### 2. 純 Rust BitTorrent 與 P2P 加速（`librqbit`）
- 支援 `magnet:?` 磁力連結、InfoHash 與本地／遠端 `.torrent` 種子檔，全程採用 `rustls`（零 OpenSSL 依賴）。
- 內建 **DHT**、**LSD（區網節點發現）**、**UPnP 自動埠轉發（TCP + uTP）**、**SOCKS5 / SOCKS5h 代理**與 **IP Blocklist 黑名單訂閱**。
- 預設內建 18 條高信譽公共加速 Tracker，並支援於設定頁一鍵同步最新 `ngosang` / `XIU2` 節點清單（私密種子會自動跳過注入）。

### 3. 影音串流解析與無損合併（`tdm-extractor` + FFmpeg）
- **HLS（`.m3u8`）**：自動解析主清單與變體串流，內建純 Rust **AES-128** 分段即時解密。
- **DASH（`.mpd`）與視音分離合併**：支援手動選擇畫質／音軌，下載完成後由 `ffmpeg.exe` 進行零重編碼無損封裝（`-c copy`）。
- **內建網站與熱更新規則**：原生支援 **Instagram**（個人主頁 `instagram.com/{username}/` 自動偵測一鍵批量翻頁下載全貼文、多圖相簿輪播與 Reels，自動歸檔至 `Instagram/{username}/`）、Bilibili（WBI 簽章 + DASH）與 YouTube（內嵌 `boa_engine` JS 沙盒解密簽章與 `n` 參數），並可透過外部 `.js` 腳本熱擴充新站點。

### 4. 原生大陸主流網盤直鏈與本機 JSON-RPC（純自研零依賴）
- **開箱支援 10 家大陸網盤**：百度網盤、阿里雲盤、夸克網盤、UC 網盤、123 雲盤、天翼雲盤、中國移動雲盤、迅雷雲盤、光鴨雲盤、藍奏雲，**無需安裝油猴（Tampermonkey）或任何第三方腳本**。
- **頁面原生浮動直鏈面板**：載入 TDM-RS 自帶的 `extension/` 後，開啟上述網盤網頁即會於右下角顯示極簡「**TDM-RS 直鏈**」面板（Shadow DOM 隔離樣式），自動讀取目前資料夾檔案清單，點選即可呼叫已登入工作階段解析直鏈，並由擴充套件安全附帶 `HttpOnly` Cookie、防 403 `User-Agent` 與 `Referer` 送交 TDM-RS 64 執行緒下載。
- **純 Rust 公開分享直解 + 本機 Aria2 相容 JSON-RPC**：123 雲盤（支援 `?pwd=提取碼`）與藍奏雲可直接貼網址進桌面端解析；同時內建 `http://127.0.0.1:6800/jsonrpc`（實作 `aria2.addUri`、`system.multicall` 等標準 JSON-RPC 2.0 方法），讓擴充套件即使未註冊 Native Messaging ID 也能免設定即插即用，並相容既有 Aria2 客戶端。

### 5. 瀏覽器嗅探與 Windows 原生整合
- **零依賴 MV3 擴充套件**（`extension/`）：支援 Chrome / Edge / Brave，即時嗅探網頁 HLS、DASH、影音檔與 10 家網盤 CDN 直鏈並附帶完整請求標頭。
- **極輕量 Native Messaging Host**（`tdm-nmh.exe`）：透過 Windows Named Pipe（`\\.\pipe\tdm_fast_ipc`）與桌面端雙向通訊，未開啟主程式時自動冷啟動喚醒。
- **Windows 桌面體驗**：支援 `ITaskbarList3` 工作列同步進度、零輪詢剪貼簿網址／磁力監聽、系統匣背景常駐、64 區塊即時分塊矩陣與曜石深色 / 純黑 OLED / 淺色三套介面主題。

---

## 系統架構

```mermaid
flowchart LR
    EXT["Chrome / Edge / Brave\nTDM-RS MV3 擴充套件\n(影音嗅探 + 網盤直鏈面板)"] -->|本機 JSON-RPC\n127.0.0.1:6800| RPC["Axum Aria2 RPC\n(src-tauri)"]
    EXT -->|Native Messaging\n自動冷啟動喚醒| NMH["tdm-nmh.exe\nNamed Pipe 橋接"]

    NMH -->|Named Pipe| APP["TDM-RS 桌面主程式\nTauri v2 + React 19"]
    RPC --> APP

    APP --> EX["tdm-extractor\nHLS / DASH / B站 / YT / 網盤 / Boa JS"]
    APP --> ENG["tdm-engine\n64 執行緒 HTTP + NTFS Sparse + redb + FFmpeg"]
    APP --> BT["TorrentEngine\nlibrqbit + DHT / LSD / UPnP / SOCKS5"]
```

## 專案結構

| 路徑 | 說明 |
| --- | --- |
| `crates/tdm-core` | 純領域資料契約、Trait 介面（`SiteExtractor`、`Muxer`、`ProgressSink`）與 IPC 協定（零 OS／GUI 依賴） |
| `crates/tdm-engine` | HTTP/S 無鎖 Work-Stealing 下載引擎、NTFS 稀疏檔案寫入、`redb` 續傳儲存、AES-128 HLS 解密、`FfmpegMuxer` 與 `TorrentEngine` |
| `crates/tdm-extractor` | 直鏈探針、`m3u8-rs` HLS、`quick-xml` DASH、`boa_engine` JS 沙盒、Bilibili / YouTube / 大陸網盤解析與 Hot-JS 載入器 |
| `crates/tdm-nmh` | 輕量級 Windows Native Messaging Host（`tdm-nmh.exe`） |
| `src-tauri` | Tauri v2 桌面控制平面（輸出 `tdm-gui.exe`），含 30Hz Channel 串流推送、Aria2 JSON-RPC 服務、Named Pipe、系統匣與工作列進度 |
| `ui` | React 19 + TypeScript + Tailwind CSS v4 前端介面與自訂 UI 原語元件 |
| `extension` | 零建置原生 Vanilla JS Manifest V3 瀏覽器擴充套件 |
| `formal` | Lean 4.37.1 形式化驗證套件（涵蓋排程無重疊／完備性、HLS 無死結、防復活墓碑、安全沙盒與無損合併相容性證明） |
| `tools/ffmpeg` | 選配的本地 `ffmpeg.exe` 放置目錄（程式會自動依序檢查設定路徑 → 主程式同目錄 → `tools/ffmpeg/` → `PATH`） |

---

## 快速開始（從原始碼建置）

### 環境需求
- **OS**：Windows 10 / 11（x64，系統內建 WebView2 Runtime）
- **Rust**：Rust 1.85+（Edition 2024，MSVC 工具鏈）
- **Node.js**：Node.js 20+ 與 npm
- **FFmpeg（選用，用於 DASH 無損合併）**：將 `ffmpeg.exe` 置於系統 `PATH`、`tools/ffmpeg/ffmpeg.exe` 或最終 `tdm-gui.exe` 同目錄即可自動偵測

### 建置指令

```powershell
# 1. 安裝並建置前端資源 (ui/dist)
Set-Location ui
npm install
npm run build
Set-Location ..

# 2. 編譯 Release 執行檔（輸出 target\release\tdm-gui.exe 與 target\release\tdm-nmh.exe）
cargo build --release -p tdm-desktop -p tdm-nmh
```

建置完成後直接執行 `target\release\tdm-gui.exe` 即可啟動（若需 DASH 合併，確保 `ffmpeg.exe` 位於 `target\release\` 或 `PATH` 中）。

### 開發與測試

```powershell
# 檢查全工作區編譯狀態
cargo check --workspace --all-targets

# 執行單元測試與混沌測試（含網路中斷 RST、慢連線竊取、redb 續傳、AES-128 HLS、網盤與 RPC 解析）
cargo test --workspace

# 單獨啟動前端開發預覽
Set-Location ui
npm run dev
```

---

## 整合指南

### 1. 瀏覽器擴充套件、Instagram 批量下載與大陸網盤直鏈（Chrome / Edge / Brave）
1. 開啟瀏覽器的 `chrome://extensions`（或 `edge://extensions`），啟用右上角「**開發人員模式**」。
2. 點選「**載入未封裝項目**」，選擇本專案的 `extension/` 目錄即可立即使用（TDM-RS 主程式啟動時會自動透過本機 `127.0.0.1:6800/jsonrpc` 直連，**免註冊也能馬上使用**）。
3. **Instagram 個人主頁一鍵下載所有貼文**：進入任一 `https://www.instagram.com/{username}/`（或 `/p/{code}/`、`/reel/{code}/`），頁面右下角會自動偵測帳號並浮現「**`@{username}` ｜ 一鍵下載全部**」控制列；點擊後會自動翻頁掃描該帳號所有貼文、Reels 與多圖／多影片輪播相簿（擷取最高畫質原圖與 MP4），透過 `system.multicall` 批次送交 TDM-RS 並自動分類儲存於 `<預設下載目錄>\Instagram\{username}\`。
4. **在大陸網盤網頁直接高速下載**：開啟百度網盤、阿里雲盤、夸克網盤、UC 網盤、123 雲盤、天翼雲盤、中國移動雲盤、迅雷雲盤或光鴨雲盤並登入帳號，頁面右下角會出現「**TDM-RS 直鏈**」浮動面板，勾選檔案點擊「**下載**」即可自動解析直鏈並附帶完整登入 Cookie 與防 403 標頭送交 TDM-RS 多執行緒下載。
5. **選用（支援自動冷啟動喚醒）**：若希望未開啟主程式時也能由擴充套件自動喚醒 TDM-RS，可將該擴充套件的 32 碼 ID 貼入「**設定 → 系統整合與規則 → 瀏覽器擴充套件 ID**」，點擊「**註冊 Chrome / Edge / Brave**」寫入 HKCU Native Messaging 機碼。

### 2. 本機 Aria2 相容 JSON-RPC 介面
TDM-RS 預設於本機迴路監聽 `http://127.0.0.1:6800/jsonrpc`（可於「**設定 → 網盤直鏈與本機 JSON-RPC**」自訂埠號、啟停或設定選填 Secret Token），除供內建擴充套件使用外，亦可直接承接任何標準 Aria2 JSON-RPC 2.0 客戶端推送的 HTTP(S) / Magnet / `.torrent` 任務。

支援方法：`aria2.getVersion`、`aria2.getGlobalStat`、`aria2.tellActive`、`aria2.tellWaiting`、`aria2.tellStopped`、`aria2.addUri`、`system.multicall`。

### 3. 外部 JS 解析規則熱更新（Hot-JS）
於 TDM-RS 設定頁點擊「**開啟資料夾**」（預設位於 `%APPDATA%\tdm-fast\extractors\`），放入符合以下介面的 `.js` 腳本即可即時熱載入，無需重新編譯主程式：

```javascript
function canHandle(url) {
  return url.includes("example.com/watch");
}

function extract(url, html) {
  return {
    title: "影片名稱",
    streams: [
      {
        url: "https://cdn.example.com/video.mp4",
        label: "1080p",
        media_type: "muxed",
        container: "mp4",
      },
    ],
  };
}
```

---

## 授權與免責聲明

本專案採用 [Apache License 2.0 + NO CLAUDE (De-Claude) Exclusion](LICENSE)（`LicenseRef-Apache-2.0-NC`）授權：對所有非排除方授予完整 Apache 2.0 權利，並明確排除 Anthropic, PBC、其關聯企業及 Claude / Claude Code / ClaudeBot 等模型與訓練管線之任何使用、爬取或資料探勘權利。

TDM-RS 僅作為通用型網路傳輸與下載管理工具，請使用者遵守各網站與雲端硬碟之服務條款及當地著作權法規，僅下載您擁有合法權限存取之檔案。
