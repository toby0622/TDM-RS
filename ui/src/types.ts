export type ThemeMode = "obsidian" | "oled" | "light";

export type TaskStatus =
  | "Queued"
  | "Probing"
  | "Downloading"
  | "Muxing"
  | "Paused"
  | "Completed"
  | "Failed"
  | "Cancelled";

export type TaskFilter = "all" | "active" | "paused" | "completed" | "failed";
export type FileCategory =
  | "all"
  | "torrent"
  | "video"
  | "image"
  | "audio"
  | "archive"
  | "other";

export interface TaskItem {
  id: string;
  title: string;
  filename: string;
  status: TaskStatus;
  downloaded_bytes: number;
  total_bytes: number | null;
  speed_bps: number;
  eta_secs: number | null;
  active_workers: number;
  buckets: number[];
  output_path: string | null;
  error_message: string | null;
}

export interface ProgressSnapshot {
  task_id: string;
  title: string;
  filename: string;
  status: TaskStatus;
  downloaded_bytes: number;
  total_bytes: number | null;
  speed_bps: number;
  eta_secs: number | null;
  active_workers: number;
  buckets: number[];
  output_path: string | null;
  error_message: string | null;
}

export interface SniffedMediaItem {
  url: string;
  headers: Record<string, string>;
  suggested_filename: string | null;
  page_title: string | null;
  mime_type: string | null;
  size_hint: number | null;
  sub_dir?: string | null;
}

export type MediaType = "VideoOnly" | "AudioOnly" | "Muxed" | "Unknown";
export type StreamProtocol = "DirectHttp" | "HlsM3u8" | "DashMpd";

export interface MediaStream {
  id: string;
  label: string;
  url: string;
  protocol: StreamProtocol;
  media_type: MediaType;
  container: string;
  resolution: [number, number] | null;
  fps: number | null;
  bitrate_bps: number | null;
  codecs: string | null;
  estimated_size: number | null;
  headers: Record<string, string>;
  source: unknown;
}

export interface PlaylistEntry {
  index: number;
  title: string;
  url: string;
  duration_secs: number | null;
}

export type ExtractionResult =
  | {
      Single: {
        title: string;
        webpage_url: string;
        thumbnail_url: string | null;
        duration_secs: number | null;
        suggested_filename: string | null;
        streams: MediaStream[];
      };
    }
  | {
      Playlist: {
        title: string;
        webpage_url: string;
        entries: PlaylistEntry[];
      };
    };

export interface AppSettings {
  default_output_dir: string;
  max_connections: number;
  speed_limit_kbps: number | null;
  proxy: string;
  ffmpeg_path: string;
  clipboard_watch: boolean;
  extension_id: string;
  theme_mode: ThemeMode;
  bt_enable_dht: boolean;
  bt_enable_lsd: boolean;
  bt_enable_upnp: boolean;
  bt_socks_proxy: string;
  bt_upload_limit_kbps: number | null;
  bt_blocklist_url: string;
  bt_auto_trackers: boolean;
  bt_extra_trackers: string[];
  rpc_enabled: boolean;
  rpc_port: number;
  rpc_secret: string;
  instagram_cookie: string;
}

export interface IgCrawlStatus {
  running: boolean;
  username: string;
  pages_fetched: number;
  posts_discovered: number;
  total_posts: number | null;
  files_enqueued: number;
  output_dir: string;
  error: string | null;
}

export interface BootstrapData {
  tasks: TaskItem[];
  settings: AppSettings;
  ffmpeg_available: boolean;
  app_version: string;
}

export interface SettingsUpdateResult {
  settings: AppSettings;
  ffmpeg_available: boolean;
}

export type AppStreamEvent =
  | { type: "progress"; snapshot: ProgressSnapshot }
  | { type: "clipboard_url"; url: string }
  | { type: "sniffed_item"; item: SniffedMediaItem; auto_start: boolean }
  | { type: "notice"; level: "info" | "success" | "warning" | "error"; message: string }
  | { type: "ig_crawl"; status: IgCrawlStatus };

export function isInstagramProfileUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    const h = u.hostname.toLowerCase();
    if (h !== "instagram.com" && !h.endsWith(".instagram.com")) return false;
    const segs = u.pathname.split("/").filter(Boolean);
    if (segs.length === 0 || segs.length > 2) return false;
    const first = segs[0].toLowerCase();
    if (
      [
        "p",
        "reel",
        "reels",
        "tv",
        "stories",
        "explore",
        "direct",
        "accounts",
        "challenge",
      ].includes(first)
    ) {
      return false;
    }
    return segs.length === 1 || ["reels", "tagged"].includes(segs[1].toLowerCase());
  } catch {
    return false;
  }
}

export function isTorrentOrMagnet(raw: string): boolean {
  const s = raw.trim();
  if (!s) return false;
  const lower = s.toLowerCase();
  if (lower.startsWith("magnet:")) return true;
  if (/^[0-9a-f]{40}$/i.test(s)) return true;
  if (lower.endsWith(".torrent")) return true;
  try {
    const u = new URL(s);
    if (u.pathname.toLowerCase().endsWith(".torrent")) return true;
  } catch {
    // ignore non-URL strings
  }
  return false;
}

export function classifyTaskCategory(task: Pick<TaskItem, "id" | "filename">): Exclude<FileCategory, "all"> {
  if (task.id.startsWith("bt-")) return "torrent";
  return classifyFileCategory(task.filename);
}

export function classifyFileCategory(filename: string): Exclude<FileCategory, "all" | "torrent"> {
  const ext = filename.split(".").pop()?.toLowerCase() ?? "";
  if (["mp4", "mkv", "webm", "mov", "avi", "flv", "ts", "m4v", "m3u8", "mpd"].includes(ext)) {
    return "video";
  }
  if (["jpg", "jpeg", "png", "webp", "gif", "heic", "avif", "bmp", "svg"].includes(ext)) {
    return "image";
  }
  if (["m4a", "mp3", "flac", "wav", "opus", "ogg", "aac", "wma"].includes(ext)) {
    return "audio";
  }
  if (
    [
      "zip",
      "7z",
      "rar",
      "tar",
      "gz",
      "xz",
      "zst",
      "exe",
      "msi",
      "iso",
      "dmg",
      "bin",
      "safetensors",
      "gguf",
      "pt",
      "onnx",
    ].includes(ext)
  ) {
    return "archive";
  }
  return "other";
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let val = bytes;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return idx === 0 ? `${Math.round(val)} B` : `${val.toFixed(1)} ${units[idx]}`;
}

export function formatEta(secs: number | null): string {
  if (secs === null || !Number.isFinite(secs)) return "--";
  if (secs <= 0) return "0s";
  if (secs < 60) return `${Math.max(1, Math.round(secs))}s`;
  const m = Math.floor(secs / 60);
  const s = Math.round(secs % 60);
  if (m < 60) return `${m}m ${s}s`;
  const h = Math.floor(m / 60);
  const remM = m % 60;
  return `${h}h ${remM}m`;
}

export function formatBitrate(bps: number | null): string | null {
  if (!bps || bps <= 0) return null;
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(1)} Mbps`;
  return `${Math.round(bps / 1000)} kbps`;
}

export function computePercent(task: TaskItem): number {
  if (task.status === "Completed") return 100;
  if (task.total_bytes && task.total_bytes > 0) {
    return Math.min(100, Math.max(0, (task.downloaded_bytes / task.total_bytes) * 100));
  }
  if (task.buckets.length > 0) {
    const done = task.buckets.filter((b) => b === 2).length;
    if (done > 0) return (done / task.buckets.length) * 100;
  }
  return 0;
}

export function statusMeta(status: TaskStatus): {
  label: string;
  dotColor: string;
  barColor: string;
} {
  switch (status) {
    case "Downloading":
      return { label: "下載中", dotColor: "var(--accent)", barColor: "var(--accent)" };
    case "Muxing":
      return { label: "無損合併", dotColor: "var(--status-mux)", barColor: "var(--status-mux)" };
    case "Probing":
      return { label: "探測中", dotColor: "var(--accent)", barColor: "var(--accent)" };
    case "Queued":
      return { label: "排隊中", dotColor: "var(--fg-muted)", barColor: "var(--fg-muted)" };
    case "Paused":
      return { label: "已暫停", dotColor: "var(--status-warning)", barColor: "var(--status-warning)" };
    case "Completed":
      return { label: "已完成", dotColor: "var(--status-success)", barColor: "var(--status-success)" };
    case "Failed":
      return { label: "失敗", dotColor: "var(--status-danger)", barColor: "var(--status-danger)" };
    case "Cancelled":
      return { label: "已取消", dotColor: "var(--fg-muted)", barColor: "var(--fg-muted)" };
  }
}
