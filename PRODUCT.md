# PRODUCT.md — TDM-RS

## Product Identity
- **Name**: TDM-RS
- **Category**: Windows Native Desktop Download Manager, BitTorrent Client & Media Extractor (Tauri v2 + Pure Rust Core)
- **Surface Mode**: `Operate` (task-completion desktop utility where scanability, speed, precision, and quiet restraint outrank decoration)

## Core User & Scene
- **Audience**: Windows power users, developers, and media collectors downloading large files (AI models, archives, ISOs, torrents), cloud-drive shares, and streaming/social media (HLS `.m3u8`, DASH `.mpd`, Bilibili, YouTube, Instagram).
- **Primary Job**: Paste or receive a URL/magnet link (directly, via Windows zero-poll clipboard detection, or via the Manifest V3 browser extension's automatic download takeover / sniffer / cloud & Instagram bridges), pick quality/tracks when needed, monitor 64-thread work-stealing chunk or BitTorrent peer progress at a glance, pause/resume across restarts, and reveal completed files in Explorer.

## Core Capabilities (Non-Negotiable Product Truth)
1. **HTTP Multi-Connection Engine**: Up to 64-thread lock-free work-stealing HTTP downloader with Windows NTFS sparse file allocation, ETag/Last-Modified resume verification, atomic Win32 finalize rename, SOCKS5/HTTP proxy support, and `redb` crash-safe persistence.
2. **BitTorrent / Magnet Engine**: Built-in pure-Rust `librqbit` client supporting `magnet:?` links and `.torrent` files with DHT, UPnP, port forwarding, and live peer telemetry.
3. **Media & Cloud Extractors**: Built-in Rust extractors + `boa_engine` JS sandbox covering direct links, HLS (AES-128), DASH (ISO SegmentTemplate + DRM detection), Bilibili WBI+DASH, YouTube decipher, Instagram profiles/reels/carousels, 10 Chinese cloud drives (Baidu, Aliyun, Quark, UC, 123pan, Tianyi, China Mobile 139, Xunlei, Lanzou, Guangya), and hot-loaded user `.js` rules with codec-aware FFmpeg lossless muxing.
4. **Browser Extension (MV3) & Security**:
   - Automatic browser download takeover (`chrome.downloads.onDeterminingFilename`) with size/extension rules, domain exclusions, and automatic fallback to native browser downloads when TDM-RS is closed.
   - Authenticated localhost Aria2-compatible JSON-RPC (`127.0.0.1:6800/jsonrpc` with mandatory CSPRNG secret token, Host/Origin validation, and download-directory sandboxing) + Native Messaging (`tdm-nmh.exe` over owner-restricted SDDL Named Pipe `\\.\pipe\tdm_fast_ipc`).
   - Windows DPAPI encryption for stored RPC secret & cookies, zero-poll clipboard URL listener, `ITaskbarList3` taskbar progress, and System Tray background mode.
5. **Real-Time Telemetry**: 30Hz `tauri::ipc::Channel` telemetry with rAF-coalesced UI rendering, 64-block chunk heatmap, and live aggregate transfer speed trace.
