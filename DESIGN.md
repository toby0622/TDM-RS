# DESIGN.md — TDM-RS

## Direction
- **Mode**: Operate (Linear / Raycast / Transmission precision desktop utility)
- **Anti-Reference**: Discarded generic AI SaaS dark template (navy blue surfaces, cyan-to-indigo gradient buttons, glowing shadows, shimmer progress bars, hero KPI cards above the list, cards nested in cards, colored icon tiles on every row).
- **Core Rule**: The tool disappears into the task. Structure is carried by crisp 1px hairlines, restrained neutral graphite elevation, tabular numerals, and high-density scannable rows.

## Color Tokens (WCAG AA Verified)

### Obsidian (Default Dark — Neutral Graphite)
- Surfaces: `--bg-app: #111113`, `--bg-chrome: #161618`, `--bg-elevated: #1c1c1f`, `--bg-input: #141416`, `--bg-hover: rgba(255,255,255,0.04)`, `--bg-active: rgba(255,255,255,0.07)`
- Borders: `--border: rgba(255,255,255,0.08)`, `--border-subtle: rgba(255,255,255,0.06)`, `--border-strong: rgba(255,255,255,0.16)`, `--border-focus: #3b82f6`
- Foreground: `--fg-primary: #ededef`, `--fg-secondary: #a0a0a8`, `--fg-muted: #92929c` (5.6:1 on chrome / 5.9:1 on app)
- Primary CTA: `--btn-primary-bg: #ededef` / `--btn-primary-hover: #ffffff` / `--btn-primary-fg: #111113`
- Status & Accent: `--accent: #3b82f6` (active progress, focus rings, active chunks), `--status-success: #22c55e`, `--status-warning: #eab308`, `--status-danger: #f87171`
- Controls & Heatmap: `--cell-pending: rgba(255,255,255,0.12)`, `--cell-active: #60a5fa`, `--cell-done: #3b82f6`, `--switch-off-bg: rgba(255,255,255,0.16)`, `--segment-track-bg: rgba(0,0,0,0.28)`

### OLED (Pure Black)
- `--bg-app: #000000`, `--bg-chrome: #09090b`, `--bg-elevated: #121215`, `--bg-input: #0a0a0c`, `--fg-muted: #94949e`, `--cell-pending: rgba(255,255,255,0.14)`

### Light (Crisp Paper)
- Surfaces: `--bg-app: #ffffff`, `--bg-chrome: #f7f7f8`, `--bg-elevated: #ffffff`, `--bg-input: #f2f2f5`
- Foreground: `--fg-primary: #111113`, `--fg-secondary: #52525b`, `--fg-muted: #5d5d67` (6.3:1 on chrome / 6.7:1 on app)
- Primary CTA: `--btn-primary-bg: #18181b` / `--btn-primary-hover: #27272a` / `--btn-primary-fg: #ffffff`
- Status & Controls: `--accent: #2563eb`, `--status-success: #16a34a`, `--status-warning: #a16207`, `--status-danger: #b91c1c`, `--switch-off-bg: rgba(0,0,0,0.38)`

## Typography & Density
- Single sans family (`Segoe UI Variable`, `Segoe UI`, `Microsoft JhengHei UI`, system-ui) with `tabular-nums` on every byte count, speed, ETA, percentage, and chunk index.
- 5-step scale: `11px` micro/column headers, `12px` metadata & controls, `13px` list filenames / nav items / wordmark, `15px` modal & section titles, `18px` settings page heading.
- Zero gradients, zero colored glows, zero ghost cards, zero nested interactive controls. Full `@media (prefers-reduced-motion: reduce)` support across Desktop UI and Extension Shadow DOM surfaces.

## Layout & Signature Move
- **Shell**: Slim 38px custom titlebar + 200px quiet left sidebar (grouped into `狀態` & `類型`) + `@container`-responsive edge-to-edge tabular download queue (with lightweight windowing above 100 rows) + on-demand 288px right inspector drawer (docked at `>=1200px`, slide-over overlay below `1200px`) + 28px bottom desktop status bar (`HTTP` workers vs `BT` peers + clickable FFmpeg indicator + live sparkline).
- **Settings**: 4-tab layout (`一般與外觀`, `下載與媒體`, `BitTorrent`, `擴充套件與安全`) with dirty-state indicator, masked `SecretInput` for RPC token & Instagram Cookie, and collapsible advanced sections.
- **Browser Extension**: Matching Obsidian / Light (`prefers-color-scheme`) tokens across Popup and Shadow DOM overlays (Cloud Drives panel + Instagram floating pill).
- **Signature Move**: Precision 16×4 flat geometric 64-block work-stealing chunk matrix inside the inspector drawer, paired with a flat 1.25px live speed trace in the bottom status bar.
