# TDM-RS Architecture & Engineering Rules

## 1. Crate Isolation & Dependency DAG

```text
extension (Vanilla JS MV3)
   ├──[Authenticated JSON-RPC 127.0.0.1:6800/jsonrpc]──────┐
   └──[Native Messaging stdio]──▶ tdm-nmh                  │
                                     │                     │
                      [SDDL Named Pipe \\.\pipe\tdm_fast_ipc]
                                     ▼                     ▼
tdm-core ◀── tdm-engine (HTTP/HLS/FFmpeg/librqbit) ◀── src-tauri (tdm-desktop: Tauri v2 + Axum RPC + Win32)
   ▲                                                       │
   └──────── tdm-extractor (HLS/DASH/Sites/Boa JS) ◀───────┤
                                                           ▼
                                                     ui/ (React 19 + TypeScript + Tailwind v4)
```

### Hard Invariants
1. **`tdm-core` has zero OS, network, disk-I/O, or GUI dependencies.** Only pure data models, errors, IPC frame structs, and traits.
2. **`tdm-engine` and `tdm-extractor` MUST NEVER depend on each other.** All data handoff occurs strictly through `tdm_core::DownloadPlan` and `tdm_core::MediaStream`.
3. **Every `MediaStream` carries its own HTTP `headers` (`Cookie`, `Referer`, `User-Agent`, `Origin`)** so CDN downloads inside `tdm-engine` never lose extraction/browser auth context.
4. **Lock-free work-stealing & resumable segmented streaming in `tdm-engine`**:
   - Direct HTTP streams use packed `AtomicU64` `(end_block << 32) | cursor_block` slots (64 KiB block granularity), word-level `BlockBitmap` checks, and fail-closed ETag/Last-Modified validation on resume.
   - HLS/DASH segmented streams acquire `mem_sem` permits before claiming segment indices (deadlock-free), write each decrypted segment atomically into `<part>.segs/<idx>.bin`, persist segment completion bits with a `seg:<sha256>` manifest fingerprint in `redb` for crash/pause resume, and concatenate `[0..N)` sequentially on completion.
   - `SplitDash` tasks run video and audio tracks concurrently via `tokio::try_join!` with split connection budgets, monotonic combined progress aggregation, and a 48+16 dual-track heatmap before lossless FFmpeg muxing.
5. **Windows NTFS sparse files** (`FSCTL_SET_SPARSE`) use `<target>.tdm.part` with per-worker independent `File` handles (`seek_write`), `MAX_PATH`-safe filename sanitization, and atomic Win32 `MoveFileExW` (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`) finalize rename.
6. **Zero `stdout` logging in `tdm-nmh`**: `stdout` is strictly reserved for 4-byte native-endian length-prefixed Native Messaging JSON frames. Logs go to `%LOCALAPPDATA%\tdm-fast\logs\nmh.log` (and GUI release logs to `%LOCALAPPDATA%\tdm-fast\logs\tdm-gui.log`). Native Messaging requests correlate with `DownloadEngine` over `tokio::sync::oneshot` so `NmhResponse::Accepted.task_ids` returns genuine engine `TaskId`s rather than fabricated IDs.
7. **Security Boundaries**:
   - **Tauri WebView CSP**: Strict `default-src 'self'` policy in `tauri.conf.json`.
   - **Localhost JSON-RPC (`src-tauri/src/rpc_server.rs`)**: Mandatory CSPRNG `token:<secret>` checked in constant time on every method; strict `Host` validation (anti-DNS-rebinding); strict `Origin` policy (blocks all `http://`/`https://` web origins, allows only browser extension origins); 8 MiB body limit & 200-item multicall cap; `dir` strictly sandboxed inside `default_output_dir`; local/UNC `.torrent` paths blocked.
   - **Named Pipe (`src-tauri/src/ipc_server.rs`)**: `.reject_remote_clients(true)` + Win32 SDDL DACL restricting access to Owner, LocalSystem, and Administrators (`D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)`).
   - **Secrets at Rest (`src-tauri/src/settings.rs`)**: `rpc_secret` and `instagram_cookie` are encrypted on disk with Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) and saved atomically.
   - **Extension `postMessage` & Shadow DOM**: Same-origin `window.location.origin` targeting/verification and strict DOM `textContent` construction (zero dynamic `innerHTML`).
8. **Windows COM / Taskbar thread affinity**: `ITaskbarList3` is initialized and updated only on the GUI main thread (deduplicated at 0.1% permille resolution). Clipboard monitoring runs on a dedicated `HWND_MESSAGE` Win32 thread using `AddClipboardFormatListener` and respects the live `clipboard_watch` toggle.

## 2. Build Profiles
- `[profile.dev]` sets `opt-level = 1` and `[profile.dev.package."*"]` sets `opt-level = 2` (with `opt-level = 3` for `boa_engine`, `redb`, `aes`, `cbc`) so debug builds run TLS, AES-128, and JS sandbox execution near release speed while keeping workspace incremental rebuilds fast.

## 3. Formal Verification (`formal/`)
- Critical concurrency, scheduling, resume, media muxing, IPC correlation, and security invariants are formally verified in Lean 4 under `formal/TdmFormal/` (`Scheduler.lean`, `HlsPipeline.lean`, `TaskLifecycle.lean`, `Security.lean`, `MediaSelection.lean`) with zero `sorry` and pure kernel axioms (`[propext, Classical.choice, Quot.sound]`).
