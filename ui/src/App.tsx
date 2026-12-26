import { Channel, invoke } from "@tauri-apps/api/core";
import {
  AlertCircle,
  Archive,
  CheckCircle2,
  Copy,
  Download,
  File,
  FileUp,
  Film,
  FolderDown,
  FolderOpen,
  Image as ImageIcon,
  Layers,
  Link2,
  Loader2,
  Magnet,
  Music,
  PanelRight,
  Pause,
  PauseCircle,
  Play,
  RotateCw,
  Search,
  Settings,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { InspectorDrawer } from "./components/InspectorDrawer";
import { SettingsTab, SettingsView } from "./components/SettingsView";
import { StatusBar } from "./components/StatusBar";
import { StreamPickerModal } from "./components/StreamPickerModal";
import { TaskRow } from "./components/TaskRow";
import { Titlebar } from "./components/Titlebar";
import {
  AppSettings,
  AppStreamEvent,
  BootstrapData,
  classifyTaskCategory,
  ExtractionResult,
  FileCategory,
  IgCrawlStatus,
  isInstagramProfileUrl,
  isTorrentOrMagnet,
  MediaStream,
  PlaylistEntry,
  ProgressSnapshot,
  SettingsUpdateResult,
  TaskFilter,
  TaskItem,
  ThemeMode,
} from "./types";

type ActivePage = "tasks" | "settings";

interface ToastItem {
  id: number;
  level: "info" | "success" | "warning" | "error";
  message: string;
}

const DEFAULT_SETTINGS: AppSettings = {
  default_output_dir: "C:\\Users\\Downloads",
  max_connections: 16,
  speed_limit_kbps: null,
  proxy: "",
  ffmpeg_path: "",
  clipboard_watch: true,
  extension_id: "",
  theme_mode: "obsidian",
  bt_enable_dht: true,
  bt_enable_lsd: true,
  bt_enable_upnp: true,
  bt_socks_proxy: "",
  bt_upload_limit_kbps: null,
  bt_blocklist_url: "",
  bt_auto_trackers: true,
  bt_extra_trackers: [],
  rpc_enabled: true,
  rpc_port: 6800,
  rpc_secret: "",
  instagram_cookie: "",
};

const isTauriEnv = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

const VIRTUALIZE_THRESHOLD = 100;
const EST_ROW_HEIGHT = 64;
const OVERSCAN_ROWS = 12;

export default function App() {
  const [page, setPage] = useState<ActivePage>("tasks");
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("general");
  const [filter, setFilter] = useState<TaskFilter>("all");
  const [category, setCategory] = useState<FileCategory>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [urlInput, setUrlInput] = useState("");
  const [isProbing, setIsProbing] = useState(false);

  const [tasks, setTasks] = useState<TaskItem[]>([]);
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [isWideViewport, setIsWideViewport] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth >= 1200 : true
  );

  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [savedSettings, setSavedSettings] =
    useState<AppSettings>(DEFAULT_SETTINGS);
  const [ffmpegAvailable, setFfmpegAvailable] = useState(false);
  const [isRefreshingTrackers, setIsRefreshingTrackers] = useState(false);
  const [appVersion, setAppVersion] = useState("0.1.0");

  const [speedHistory, setSpeedHistory] = useState<number[]>(() =>
    Array(40).fill(0)
  );
  const [clipboardBannerUrl, setClipboardBannerUrl] = useState<string | null>(
    null
  );
  const [igCrawlStatus, setIgCrawlStatus] = useState<IgCrawlStatus | null>(
    null
  );
  const [pickerState, setPickerState] = useState<{
    reqId: number;
    extraction: ExtractionResult;
    headers: Record<string, string>;
  } | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<TaskItem | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  // Lightweight virtual scroll state for large queues (100+ Instagram/cloud tasks)
  const listContainerRef = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportH, setViewportH] = useState(600);

  const urlInputRef = useRef<HTMLInputElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const toastSeqRef = useRef(1);
  const pickerSeqRef = useRef(1);
  const toastTimersRef = useRef<Map<number, number>>(new Map());
  const pendingProgressRef = useRef<Map<string, ProgressSnapshot>>(new Map());
  const removedTaskIdsRef = useRef<Set<string>>(new Set());
  const progressRafRef = useRef<number | null>(null);
  const tasksRef = useRef<TaskItem[]>(tasks);
  tasksRef.current = tasks;

  const isSettingsDirty = useMemo(
    () => JSON.stringify(settings) !== JSON.stringify(savedSettings),
    [settings, savedSettings]
  );

  const dismissToast = useCallback((id: number) => {
    const timer = toastTimersRef.current.get(id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      toastTimersRef.current.delete(id);
    }
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const pushToast = useCallback(
    (level: ToastItem["level"], message: string) => {
      const id = toastSeqRef.current++;
      setToasts((prev) => [...prev.slice(-2), { id, level, message }]);
      const duration = level === "error" ? 7000 : 4200;
      const timer = window.setTimeout(() => {
        toastTimersRef.current.delete(id);
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, duration);
      toastTimersRef.current.set(id, timer);
    },
    []
  );

  useEffect(() => {
    const timers = toastTimersRef.current;
    return () => {
      for (const t of timers.values()) window.clearTimeout(t);
      timers.clear();
    };
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", settings.theme_mode);
  }, [settings.theme_mode]);

  useEffect(() => {
    const mq = window.matchMedia("(min-width: 1200px)");
    const update = () => setIsWideViewport(mq.matches);
    update();
    mq.addEventListener("change", update);
    return () => mq.removeEventListener("change", update);
  }, []);

  useEffect(() => {
    const el = listContainerRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setViewportH(el.clientHeight || 600));
    ro.observe(el);
    return () => ro.disconnect();
  }, [page]);

  // Idle-aware 600ms speed history sampler (skips re-renders when queue is idle at 0 B/s)
  useEffect(() => {
    const timer = window.setInterval(() => {
      const currentSpeed = tasksRef.current
        .filter((t) => t.status === "Downloading")
        .reduce((acc, t) => acc + t.speed_bps, 0);
      setSpeedHistory((prev) => {
        if (currentSpeed === 0 && prev.every((v) => v === 0)) {
          return prev;
        }
        return [...prev.slice(1), currentSpeed];
      });
    }, 600);
    return () => window.clearInterval(timer);
  }, []);

  const runProbe = useCallback(
    async (
      rawUrl: string,
      headers: Record<string, string> = {},
      pageTitle: string | null = null,
      autoStart = false
    ) => {
      const trimmed = rawUrl.trim();
      if (!trimmed) return;
      if (!isTauriEnv()) {
        pushToast("warning", "目前在瀏覽器預覽模式，請啟動 tdm-gui.exe");
        return;
      }

      setIsProbing(true);
      try {
        if (isTorrentOrMagnet(trimmed)) {
          const id = await invoke<string>("add_torrent_url", { url: trimmed });
          removedTaskIdsRef.current.delete(id);
          setSelectedTaskId(id);
          setUrlInput("");
          setPage("tasks");
          pushToast("success", "已加入 BitTorrent / 磁力下載任務");
          return;
        }

        if (isInstagramProfileUrl(trimmed)) {
          const st = await invoke<IgCrawlStatus>("start_instagram_crawl_cmd", {
            url: trimmed,
            headers,
            filter: "all",
          });
          setIgCrawlStatus(st);
          setUrlInput("");
          setPage("tasks");
          return;
        }

        const extraction = await invoke<ExtractionResult>("probe_url", {
          url: trimmed,
          headers,
          pageTitle,
        });

        if (autoStart && "Single" in extraction) {
          const id = await invoke<string>("start_best_auto", {
            extraction,
            customFilename: null,
          });
          setSelectedTaskId(id);
          pushToast("success", `已加入佇列：${extraction.Single.title}`);
        } else {
          setPickerState({
            reqId: pickerSeqRef.current++,
            extraction,
            headers,
          });
          setPage("tasks");
        }
      } catch (err) {
        pushToast("error", `解析失敗：${String(err)}`);
      } finally {
        setIsProbing(false);
      }
    },
    [pushToast]
  );

  // Coalesce up to 240/sec per-task IPC snapshots into one batched React update per animation frame.
  const flushProgressBatch = useCallback(() => {
    progressRafRef.current = null;
    const pending = pendingProgressRef.current;
    if (pending.size === 0) return;

    const batch = Array.from(pending.values());
    pending.clear();
    const firstId = batch[0]?.task_id ?? null;

    setTasks((prev) => {
      const map = new Map<string, number>();
      for (let i = 0; i < prev.length; i++) {
        map.set(prev[i].id, i);
      }
      let next = prev;
      let cloned = false;
      const prepended: TaskItem[] = [];

      for (const snap of batch) {
        if (removedTaskIdsRef.current.has(snap.task_id)) {
          continue;
        }
        const existingIdx = map.get(snap.task_id);
        const updated: TaskItem = {
          id: snap.task_id,
          title: snap.title,
          filename: snap.filename,
          status: snap.status,
          downloaded_bytes: snap.downloaded_bytes,
          total_bytes: snap.total_bytes,
          speed_bps: snap.speed_bps,
          eta_secs: snap.eta_secs,
          active_workers: snap.active_workers,
          buckets: snap.buckets,
          output_path:
            snap.output_path ??
            (existingIdx !== undefined ? prev[existingIdx].output_path : null),
          error_message: snap.error_message,
        };
        if (existingIdx !== undefined) {
          if (!cloned) {
            next = [...prev];
            cloned = true;
          }
          next[existingIdx] = updated;
        } else {
          prepended.push(updated);
        }
      }

      if (prepended.length > 0) {
        return [...prepended, ...next];
      }
      return next;
    });

    if (firstId) {
      setSelectedTaskId((cur) => cur ?? firstId);
    }
  }, []);

  useEffect(() => {
    if (!isTauriEnv()) return;

    let cancelled = false;

    const init = async () => {
      try {
        const boot = await invoke<BootstrapData>("get_bootstrap");
        if (cancelled) return;
        setTasks(boot.tasks);
        setSettings(boot.settings);
        setSavedSettings(boot.settings);
        setFfmpegAvailable(boot.ffmpeg_available);
        setAppVersion(boot.app_version);
        if (boot.tasks.length > 0) {
          setSelectedTaskId(boot.tasks[0].id);
        }

        const channel = new Channel<AppStreamEvent>();
        channel.onmessage = (event) => {
          if (cancelled) return;
          switch (event.type) {
            case "progress": {
              if (removedTaskIdsRef.current.has(event.snapshot.task_id)) {
                break;
              }
              pendingProgressRef.current.set(
                event.snapshot.task_id,
                event.snapshot
              );
              if (progressRafRef.current === null) {
                progressRafRef.current = window.requestAnimationFrame(
                  flushProgressBatch
                );
              }
              break;
            }
            case "clipboard_url": {
              setClipboardBannerUrl(event.url);
              break;
            }
            case "sniffed_item": {
              setUrlInput(event.item.url);
              void runProbe(
                event.item.url,
                event.item.headers ?? {},
                event.item.suggested_filename ?? event.item.page_title ?? null,
                event.auto_start
              );
              break;
            }
            case "notice": {
              pushToast(event.level, event.message);
              break;
            }
            case "ig_crawl": {
              setIgCrawlStatus(event.status);
              break;
            }
          }
        };

        await invoke("subscribe_events", { onEvent: channel });
      } catch (err) {
        pushToast("error", `初始化失敗：${String(err)}`);
      }
    };

    void init();
    return () => {
      cancelled = true;
      if (progressRafRef.current !== null) {
        window.cancelAnimationFrame(progressRafRef.current);
        progressRafRef.current = null;
      }
    };
  }, [flushProgressBatch, pushToast, runProbe]);

  const counts = useMemo(() => {
    let active = 0;
    let paused = 0;
    let completed = 0;
    let failed = 0;
    let cancelled = 0;
    let totalSpeed = 0;
    let httpWorkers = 0;
    let btPeers = 0;
    const byCat: Record<FileCategory, number> = {
      all: tasks.length,
      torrent: 0,
      video: 0,
      image: 0,
      audio: 0,
      archive: 0,
      other: 0,
    };

    for (const t of tasks) {
      byCat[classifyTaskCategory(t)]++;
      if (
        t.status === "Downloading" ||
        t.status === "Queued" ||
        t.status === "Probing" ||
        t.status === "Muxing"
      ) {
        active++;
      } else if (t.status === "Paused") {
        paused++;
      } else if (t.status === "Completed") {
        completed++;
      } else if (t.status === "Failed") {
        failed++;
      } else if (t.status === "Cancelled") {
        cancelled++;
      }
      if (t.status === "Downloading") {
        totalSpeed += t.speed_bps;
        if (t.id.startsWith("bt-")) {
          btPeers += t.active_workers;
        } else {
          httpWorkers += t.active_workers;
        }
      }
    }
    return {
      all: tasks.length,
      active,
      paused,
      completed,
      failed,
      cancelled,
      totalSpeed,
      httpWorkers,
      btPeers,
      byCat,
    };
  }, [tasks]);

  const filteredTasks = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return tasks.filter((t) => {
      if (filter === "active") {
        if (
          !["Downloading", "Queued", "Probing", "Muxing"].includes(t.status)
        ) {
          return false;
        }
      } else if (filter === "paused" && t.status !== "Paused") {
        return false;
      } else if (filter === "completed" && t.status !== "Completed") {
        return false;
      } else if (filter === "failed" && t.status !== "Failed") {
        return false;
      }

      if (category !== "all" && classifyTaskCategory(t) !== category) {
        return false;
      }

      if (
        q &&
        !t.filename.toLowerCase().includes(q) &&
        !t.title.toLowerCase().includes(q)
      ) {
        return false;
      }

      return true;
    });
  }, [tasks, filter, category, searchQuery]);

  const selectedTask = useMemo(() => {
    if (selectedTaskId) {
      const found = filteredTasks.find((t) => t.id === selectedTaskId);
      if (found) return found;
    }
    return filteredTasks[0] ?? null;
  }, [selectedTaskId, filteredTasks]);

  const handleOpenFfmpegSettings = useCallback(() => {
    setSettingsTab("download");
    setPage("settings");
  }, []);

  const handleCycleTheme = useCallback(async () => {
    const order: ThemeMode[] = ["obsidian", "oled", "light"];
    const nextMode =
      order[(order.indexOf(settings.theme_mode) + 1) % order.length];
    const nextSettings = { ...settings, theme_mode: nextMode };
    setSettings(nextSettings);
    if (isTauriEnv()) {
      try {
        const res = await invoke<SettingsUpdateResult>("save_settings", {
          settings: nextSettings,
        });
        setSettings(res.settings);
        setSavedSettings(res.settings);
        setFfmpegAvailable(res.ffmpeg_available);
      } catch {
        // ignore silent save error
      }
    } else {
      setSavedSettings(nextSettings);
    }
  }, [settings]);

  const handleSaveSettings = useCallback(async () => {
    if (!isTauriEnv()) {
      setSavedSettings(settings);
      pushToast("success", "設定已更新");
      return;
    }
    try {
      const res = await invoke<SettingsUpdateResult>("save_settings", {
        settings,
      });
      setSettings(res.settings);
      setSavedSettings(res.settings);
      setFfmpegAvailable(res.ffmpeg_available);
      pushToast("success", "設定已儲存");
    } catch (err) {
      pushToast("error", `儲存失敗：${String(err)}`);
    }
  }, [settings, pushToast]);

  const handleBrowseFolder = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const picked = await invoke<string | null>("pick_download_folder");
      if (picked) {
        const nextSettings = { ...settings, default_output_dir: picked };
        setSettings(nextSettings);
        const res = await invoke<SettingsUpdateResult>("save_settings", {
          settings: nextSettings,
        });
        setSettings(res.settings);
        setSavedSettings(res.settings);
        setFfmpegAvailable(res.ffmpeg_available);
        pushToast("success", `預設下載目錄已即時更新為：${picked}`);
      }
    } catch (err) {
      pushToast("error", `無法更新下載目錄：${String(err)}`);
    }
  }, [settings, pushToast]);

  const handleBrowseFfmpeg = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const picked = await invoke<string | null>("pick_ffmpeg_binary");
      if (picked) {
        const nextSettings = { ...settings, ffmpeg_path: picked };
        setSettings(nextSettings);
        const res = await invoke<SettingsUpdateResult>("save_settings", {
          settings: nextSettings,
        });
        setSettings(res.settings);
        setSavedSettings(res.settings);
        setFfmpegAvailable(res.ffmpeg_available);
        pushToast(
          res.ffmpeg_available ? "success" : "warning",
          res.ffmpeg_available
            ? "已設定 FFmpeg 並偵測就緒"
            : "已更新路徑，但無法確認該檔案可用"
        );
      }
    } catch (err) {
      pushToast("error", `選取 FFmpeg 失敗：${String(err)}`);
    }
  }, [settings, pushToast]);

  const handleRegenerateRpcSecret = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const res = await invoke<SettingsUpdateResult>("regenerate_rpc_secret");
      setSettings(res.settings);
      setSavedSettings(res.settings);
      pushToast("success", "已重新產生隨機 RPC 金鑰，請同步更新瀏覽器擴充套件");
    } catch (err) {
      pushToast("error", `重設金鑰失敗：${String(err)}`);
    }
  }, [pushToast]);

  const handleOpenDefaultDir = useCallback(
    async (subPath?: string) => {
      if (!isTauriEnv()) return;
      try {
        await invoke("open_default_download_dir", { subPath: subPath ?? null });
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [pushToast]
  );

  const handleRegisterNmh = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const res = await invoke<SettingsUpdateResult>("save_settings", {
        settings,
      });
      setSettings(res.settings);
      setSavedSettings(res.settings);
      const path = await invoke<string>("register_nmh", {
        extensionId: settings.extension_id,
      });
      pushToast("success", `已註冊 Native Messaging：${path}`);
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [settings, pushToast]);

  const handleOpenHotJsDir = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const dir = await invoke<string>("open_hot_js_dir");
      pushToast("info", `已開啟規則目錄：${dir}`);
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handlePickTorrentFile = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const id = await invoke<string | null>("pick_and_add_torrent_file");
      if (id) {
        removedTaskIdsRef.current.delete(id);
        setSelectedTaskId(id);
        setPage("tasks");
        pushToast("success", "已載入 .torrent 種子檔並開始下載");
      }
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handleRefreshTrackers = useCallback(async () => {
    if (!isTauriEnv()) return;
    setIsRefreshingTrackers(true);
    try {
      const next = await invoke<string[]>("refresh_bt_trackers");
      setSettings((prev) => ({ ...prev, bt_extra_trackers: next }));
      setSavedSettings((prev) => ({ ...prev, bt_extra_trackers: next }));
      pushToast("success", `已同步 ${next.length} 條最新公共加速 Tracker`);
    } catch (err) {
      pushToast("error", `更新 Tracker 失敗：${String(err)}`);
    } finally {
      setIsRefreshingTrackers(false);
    }
  }, [pushToast]);

  const handlePauseTask = useCallback(
    async (id: string) => {
      if (!isTauriEnv()) return;
      try {
        await invoke("pause_task", { taskId: id });
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [pushToast]
  );

  const handleResumeTask = useCallback(
    async (id: string) => {
      if (!isTauriEnv()) return;
      try {
        await invoke("resume_task", { taskId: id });
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [pushToast]
  );

  const handlePauseAll = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      await invoke<number>("pause_all_tasks");
      pushToast("info", "已暫停所有進行中任務");
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handleResumeAll = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const count = await invoke<number>("resume_all_tasks");
      if (count > 0) pushToast("success", `已繼續 ${count} 個已暫停任務`);
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handleRetryFailed = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const count = await invoke<number>("retry_failed_tasks");
      if (count > 0) pushToast("success", `已重新排入 ${count} 個失敗任務`);
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handleRequestDeleteTask = useCallback((id: string) => {
    const target = tasksRef.current.find((t) => t.id === id);
    if (target) setDeleteTarget(target);
  }, []);

  const handleConfirmDeleteTask = useCallback(
    async (deleteFile: boolean) => {
      if (!deleteTarget) return;
      const id = deleteTarget.id;
      const name = deleteTarget.filename;
      setDeleteTarget(null);
      removedTaskIdsRef.current.add(id);
      pendingProgressRef.current.delete(id);
      setTasks((prev) => prev.filter((t) => t.id !== id));
      if (selectedTaskId === id) setSelectedTaskId(null);
      if (!isTauriEnv()) return;
      try {
        await invoke("remove_task", { taskId: id, deleteFile });
        pushToast(
          "info",
          deleteFile ? `已移除並刪除檔案：${name}` : `已移除任務紀錄：${name}`
        );
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [deleteTarget, selectedTaskId, pushToast]
  );

  const handleClearCompleted = useCallback(async () => {
    setTasks((prev) => {
      for (const t of prev) {
        if (t.status === "Completed" || t.status === "Cancelled") {
          removedTaskIdsRef.current.add(t.id);
          pendingProgressRef.current.delete(t.id);
        }
      }
      return prev.filter(
        (t) => t.status !== "Completed" && t.status !== "Cancelled"
      );
    });
    if (!isTauriEnv()) return;
    try {
      const removed = await invoke<number>("clear_completed_tasks");
      pushToast(
        "info",
        removed > 0
          ? `已清除 ${removed} 筆已完成／已取消紀錄`
          : "沒有可清除的紀錄"
      );
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const handleOpenFolder = useCallback(
    async (path: string) => {
      if (!isTauriEnv()) return;
      try {
        await invoke("open_task_folder", { path });
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [pushToast]
  );

  const handleSelectRow = useCallback((id: string) => {
    setSelectedTaskId(id);
  }, []);

  const handleInspectRow = useCallback((id: string) => {
    setSelectedTaskId(id);
    setInspectorOpen(true);
  }, []);

  const handleStartSplitDash = useCallback(
    async (
      title: string,
      filename: string,
      video: MediaStream,
      audio: MediaStream
    ) => {
      setPickerState(null);
      if (!isTauriEnv()) return;
      try {
        const id = await invoke<string>("start_split_dash", {
          title,
          filename,
          video,
          audio,
        });
        setSelectedTaskId(id);
        setUrlInput("");
        pushToast("success", "已排入視音分離無損合併下載");
      } catch (err) {
        pushToast("error", `啟動失敗：${String(err)}`);
      }
    },
    [pushToast]
  );

  const handleStartSingle = useCallback(
    async (title: string, filename: string, stream: MediaStream) => {
      setPickerState(null);
      if (!isTauriEnv()) return;
      try {
        const id = await invoke<string>("start_single_stream", {
          title,
          filename,
          stream,
        });
        setSelectedTaskId(id);
        setUrlInput("");
        pushToast("success", "已開始下載任務");
      } catch (err) {
        pushToast("error", `啟動失敗：${String(err)}`);
      }
    },
    [pushToast]
  );

  const handleEnqueuePlaylistEntry = useCallback(
    async (entry: PlaylistEntry, headers: Record<string, string>) => {
      if (!isTauriEnv()) return;
      try {
        const id = await invoke<string>("enqueue_playlist_entry", {
          url: entry.url,
          headers,
          pageTitle: entry.title,
        });
        setSelectedTaskId(id);
        pushToast("success", `已加入播放清單項目：${entry.title}`);
      } catch (err) {
        pushToast("error", `加入失敗：${String(err)}`);
      }
    },
    [pushToast]
  );

  const handleEnqueueAllPlaylist = useCallback(
    async (entries: PlaylistEntry[], headers: Record<string, string>) => {
      setPickerState(null);
      if (!isTauriEnv() || entries.length === 0) return;
      pushToast("info", `正在解析並排入 ${entries.length} 個項目...`);
      try {
        const msg = await invoke<string>("enqueue_all_playlist", {
          entries,
          headers,
        });
        pushToast("success", msg);
      } catch (err) {
        pushToast("error", `批次加入失敗：${String(err)}`);
      }
    },
    [pushToast]
  );

  const handleStartInstagramFullCrawl = useCallback(
    async (webpageUrl: string, headers: Record<string, string>) => {
      setPickerState(null);
      setUrlInput("");
      if (!isTauriEnv()) return;
      try {
        const st = await invoke<IgCrawlStatus>("start_instagram_crawl_cmd", {
          url: webpageUrl,
          headers,
          filter: "all",
        });
        setIgCrawlStatus(st);
      } catch (err) {
        pushToast("error", `啟動 Instagram 批量抓取失敗：${String(err)}`);
      }
    },
    [pushToast]
  );

  const handleCancelInstagramCrawl = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const st = await invoke<IgCrawlStatus>("cancel_instagram_crawl_cmd");
      setIgCrawlStatus(st);
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  // Desktop keyboard accelerators (Ctrl+K, Ctrl+F, Ctrl+,, Ctrl+S, Up/Down, Space, Delete)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const inInput =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);

      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPage("tasks");
        urlInputRef.current?.focus();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        setPage("tasks");
        searchInputRef.current?.focus();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key === ",") {
        e.preventDefault();
        setPage((p) => (p === "settings" ? "tasks" : "settings"));
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        if (page === "settings") {
          e.preventDefault();
          void handleSaveSettings();
        }
        return;
      }
      if (deleteTarget && e.key === "Escape") {
        e.preventDefault();
        setDeleteTarget(null);
        return;
      }

      if (inInput || pickerState || deleteTarget || page !== "tasks") return;

      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        if (filteredTasks.length === 0) return;
        e.preventDefault();
        const curIdx = filteredTasks.findIndex((t) => t.id === selectedTask?.id);
        const nextIdx =
          e.key === "ArrowDown"
            ? Math.min(filteredTasks.length - 1, curIdx < 0 ? 0 : curIdx + 1)
            : Math.max(0, curIdx <= 0 ? 0 : curIdx - 1);
        setSelectedTaskId(filteredTasks[nextIdx].id);
      } else if (e.key === " " && selectedTask && target?.tagName !== "BUTTON") {
        e.preventDefault();
        if (
          selectedTask.status === "Downloading" ||
          selectedTask.status === "Queued" ||
          selectedTask.status === "Probing"
        ) {
          void handlePauseTask(selectedTask.id);
        } else if (
          selectedTask.status === "Paused" ||
          selectedTask.status === "Failed"
        ) {
          void handleResumeTask(selectedTask.id);
        }
      } else if (e.key === "Delete" && selectedTask) {
        e.preventDefault();
        setDeleteTarget(selectedTask);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    page,
    pickerState,
    deleteTarget,
    filteredTasks,
    selectedTask,
    handleSaveSettings,
    handlePauseTask,
    handleResumeTask,
  ]);

  const useVirtual = filteredTasks.length > VIRTUALIZE_THRESHOLD;
  const startIdx = useVirtual
    ? Math.max(0, Math.floor(scrollTop / EST_ROW_HEIGHT) - OVERSCAN_ROWS)
    : 0;
  const visibleCount = useVirtual
    ? Math.ceil(viewportH / EST_ROW_HEIGHT) + OVERSCAN_ROWS * 2
    : filteredTasks.length;
  const endIdx = useVirtual
    ? Math.min(filteredTasks.length, startIdx + visibleCount)
    : filteredTasks.length;
  const visibleTasks = useVirtual
    ? filteredTasks.slice(startIdx, endIdx)
    : filteredTasks;
  const padTop = useVirtual ? startIdx * EST_ROW_HEIGHT : 0;
  const padBottom = useVirtual
    ? Math.max(0, (filteredTasks.length - endIdx) * EST_ROW_HEIGHT)
    : 0;

  const hasClearable = counts.completed + counts.cancelled > 0;
  const hasActiveFilter =
    filter !== "all" || category !== "all" || searchQuery.trim().length > 0;

  return (
    <div
      className="flex h-screen w-screen flex-col overflow-hidden"
      style={{
        backgroundColor: "var(--bg-app)",
        color: "var(--fg-primary)",
      }}
    >
      <Titlebar
        themeMode={settings.theme_mode}
        onCycleTheme={() => void handleCycleTheme()}
      />

      {/* Main Split Workspace */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left Navigation Rail (200px per DESIGN.md) */}
        <aside
          aria-label="任務篩選與導覽"
          className="flex w-[200px] shrink-0 flex-col border-r p-2"
          style={{
            backgroundColor: "var(--bg-chrome)",
            borderColor: "var(--border)",
          }}
        >
          <div
            className="px-2.5 pb-1 pt-0.5 text-[11px] font-medium"
            style={{ color: "var(--fg-muted)" }}
          >
            狀態
          </div>
          <nav aria-label="任務狀態篩選" className="flex flex-col gap-0.5">
            <SidebarItem
              icon={<Layers className="h-3.5 w-3.5" />}
              label="全部任務"
              count={counts.all}
              active={page === "tasks" && filter === "all"}
              onClick={() => {
                setPage("tasks");
                setFilter("all");
              }}
            />
            <SidebarItem
              icon={<Download className="h-3.5 w-3.5" />}
              label="下載中"
              count={counts.active}
              active={page === "tasks" && filter === "active"}
              onClick={() => {
                setPage("tasks");
                setFilter("active");
              }}
            />
            <SidebarItem
              icon={<PauseCircle className="h-3.5 w-3.5" />}
              label="已暫停"
              count={counts.paused}
              active={page === "tasks" && filter === "paused"}
              onClick={() => {
                setPage("tasks");
                setFilter("paused");
              }}
            />
            <SidebarItem
              icon={<CheckCircle2 className="h-3.5 w-3.5" />}
              label="已完成"
              count={counts.completed}
              active={page === "tasks" && filter === "completed"}
              onClick={() => {
                setPage("tasks");
                setFilter("completed");
              }}
            />
            <SidebarItem
              icon={<AlertCircle className="h-3.5 w-3.5" />}
              label="失敗"
              count={counts.failed}
              dangerCount={counts.failed > 0}
              active={page === "tasks" && filter === "failed"}
              onClick={() => {
                setPage("tasks");
                setFilter("failed");
              }}
            />
          </nav>

          <div
            className="my-2.5 h-px"
            style={{ backgroundColor: "var(--border)" }}
          />

          <div
            className="px-2.5 pb-1 text-[11px] font-medium"
            style={{ color: "var(--fg-muted)" }}
          >
            類型
          </div>
          <nav aria-label="檔案類型篩選" className="flex flex-col gap-0.5">
            {(
              [
                { id: "all", label: "全部類型", Icon: FolderDown },
                { id: "torrent", label: "BT / 磁力", Icon: Magnet },
                { id: "video", label: "影音串流", Icon: Film },
                { id: "image", label: "圖片相簿", Icon: ImageIcon },
                { id: "audio", label: "音訊檔案", Icon: Music },
                { id: "archive", label: "壓縮與模型", Icon: Archive },
                { id: "other", label: "其他檔案", Icon: File },
              ] as const
            ).map(({ id, label, Icon }) => (
              <SidebarItem
                key={id}
                icon={<Icon className="h-3.5 w-3.5" />}
                label={label}
                count={id === "all" ? undefined : counts.byCat[id]}
                active={page === "tasks" && category === id}
                onClick={() => {
                  setPage("tasks");
                  setCategory(id);
                }}
              />
            ))}
          </nav>

          <div className="mt-auto pt-2">
            <div
              className="mb-2 h-px"
              style={{ backgroundColor: "var(--border)" }}
            />
            <SidebarItem
              icon={<Settings className="h-3.5 w-3.5" />}
              label="設定"
              active={page === "settings"}
              onClick={() => setPage("settings")}
            />
          </div>
        </aside>

        {/* Center Main Pane */}
        {page === "settings" ? (
          <SettingsView
            settings={settings}
            isDirty={isSettingsDirty}
            initialTab={settingsTab}
            ffmpegAvailable={ffmpegAvailable}
            isRefreshingTrackers={isRefreshingTrackers}
            onChange={setSettings}
            onSave={() => void handleSaveSettings()}
            onBrowseFolder={() => void handleBrowseFolder()}
            onBrowseFfmpeg={() => void handleBrowseFfmpeg()}
            onRegenerateRpcSecret={() => void handleRegenerateRpcSecret()}
            onRegisterNmh={() => void handleRegisterNmh()}
            onOpenHotJsDir={() => void handleOpenHotJsDir()}
            onRefreshTrackers={() => void handleRefreshTrackers()}
          />
        ) : (
          <main className="@container flex min-w-0 flex-1 flex-col overflow-hidden">
            <h1 className="sr-only">下載任務佇列</h1>

            {/* Container-Query Responsive Single-Line Toolbar */}
            <div
              className="flex h-12 shrink-0 items-center gap-2 border-b px-4"
              style={{ borderColor: "var(--border)" }}
            >
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  void runProbe(urlInput);
                }}
                className="tdm-field flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2.5"
              >
                <Link2
                  aria-hidden="true"
                  className="h-3.5 w-3.5 shrink-0"
                  style={{ color: "var(--fg-muted)" }}
                />
                <input
                  ref={urlInputRef}
                  type="text"
                  aria-label="輸入下載網址或磁力連結"
                  value={urlInput}
                  onChange={(e) => setUrlInput(e.target.value)}
                  placeholder="貼上網址、磁力連結、.torrent、串流或 Instagram 連結..."
                  className="tdm-field-inner min-w-0 flex-1 text-[12px]"
                />
                {urlInput ? (
                  <button
                    type="button"
                    onClick={() => setUrlInput("")}
                    aria-label="清除網址"
                    className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                ) : (
                  <kbd
                    className="hidden shrink-0 rounded border px-1.5 py-0.5 font-mono text-[11px] @[860px]:inline"
                    style={{
                      borderColor: "var(--border)",
                      color: "var(--fg-muted)",
                    }}
                  >
                    Ctrl K
                  </kbd>
                )}
                <button
                  type="submit"
                  disabled={isProbing || !urlInput.trim()}
                  className="tdm-btn-primary flex h-6 shrink-0 items-center gap-1.5 rounded-[5px] px-2.5 text-[12px] font-medium disabled:opacity-40"
                >
                  {isProbing && <Loader2 className="h-3 w-3 animate-spin" />}
                  {isProbing ? "解析中" : "加入"}
                </button>
              </form>

              {/* Open local .torrent file */}
              <button
                type="button"
                onClick={() => void handlePickTorrentFile()}
                title="開啟本地 .torrent 種子檔"
                aria-label="開啟本地種子檔"
                className="tdm-btn-outline flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12px] font-medium"
              >
                <FileUp className="h-3.5 w-3.5" />
                <span className="hidden @[800px]:inline">種子檔</span>
              </button>

              {/* Open configured default download folder */}
              <button
                type="button"
                onClick={() => void handleOpenDefaultDir()}
                title={`開啟資料夾：${settings.default_output_dir}`}
                aria-label="開啟預設下載資料夾"
                className="tdm-btn-outline flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12px] font-medium"
              >
                <FolderOpen className="h-3.5 w-3.5" />
                <span className="hidden @[800px]:inline">開啟資料夾</span>
              </button>

              {/* Compact Filter Search */}
              <div className="tdm-field hidden h-8 w-40 shrink-0 items-center gap-1.5 rounded-md px-2.5 @[580px]:flex">
                <Search
                  aria-hidden="true"
                  className="h-3.5 w-3.5 shrink-0"
                  style={{ color: "var(--fg-muted)" }}
                />
                <input
                  ref={searchInputRef}
                  type="text"
                  aria-label="篩選下載任務"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="篩選任務..."
                  className="tdm-field-inner min-w-0 flex-1 text-[12px]"
                />
                {searchQuery && (
                  <button
                    type="button"
                    onClick={() => setSearchQuery("")}
                    aria-label="清除篩選關鍵字"
                    className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>

              {/* Clear Completed / Cancelled */}
              <button
                type="button"
                onClick={() => void handleClearCompleted()}
                disabled={!hasClearable}
                title="清除已完成與已取消紀錄"
                aria-label="清除已完成與已取消紀錄"
                className="tdm-btn-ghost flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] disabled:opacity-35"
              >
                <Trash2 className="h-3.5 w-3.5" />
                <span className="hidden @[900px]:inline">清除已完成</span>
              </button>

              {/* Toggle Right Inspector */}
              <button
                type="button"
                onClick={() => setInspectorOpen((v) => !v)}
                title={inspectorOpen ? "隱藏詳情面板" : "開啟詳情面板"}
                aria-label="切換詳情面板"
                aria-pressed={inspectorOpen}
                className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-md ${
                  inspectorOpen ? "tdm-sidebar-item-active" : "tdm-btn-ghost"
                }`}
              >
                <PanelRight className="h-4 w-4" />
              </button>
            </div>

            {/* Contextual Bulk Queue Action Strip (only when actionable batch tasks exist) */}
            {(counts.active > 1 || counts.paused > 1 || counts.failed > 0) && (
              <div
                className="flex h-9 shrink-0 items-center justify-between gap-2 border-b px-4 text-[12px]"
                style={{
                  backgroundColor: "var(--bg-subtle)",
                  borderColor: "var(--border)",
                }}
              >
                <span
                  className="tabular-nums"
                  style={{ color: "var(--fg-secondary)" }}
                >
                  佇列操作：進行中 {counts.active} · 已暫停 {counts.paused}
                  {counts.failed > 0 ? ` · 失敗 ${counts.failed}` : ""}
                </span>
                <div className="flex items-center gap-1.5">
                  {counts.active > 0 && (
                    <button
                      type="button"
                      onClick={() => void handlePauseAll()}
                      className="tdm-btn-outline flex h-6 items-center gap-1 rounded px-2 text-[12px]"
                    >
                      <Pause className="h-3 w-3" />
                      全部暫停
                    </button>
                  )}
                  {counts.paused > 0 && (
                    <button
                      type="button"
                      onClick={() => void handleResumeAll()}
                      className="tdm-btn-outline flex h-6 items-center gap-1 rounded px-2 text-[12px]"
                    >
                      <Play className="h-3 w-3" />
                      全部繼續
                    </button>
                  )}
                  {counts.failed > 0 && (
                    <button
                      type="button"
                      onClick={() => void handleRetryFailed()}
                      className="tdm-btn-danger-outline flex h-6 items-center gap-1 rounded px-2 text-[12px]"
                    >
                      <RotateCw className="h-3 w-3" />
                      重試失敗 ({counts.failed})
                    </button>
                  )}
                </div>
              </div>
            )}

            {/* Live Instagram Profile Crawler Strip (always visible on error too!) */}
            {igCrawlStatus &&
              (igCrawlStatus.running ||
                igCrawlStatus.files_enqueued > 0 ||
                Boolean(igCrawlStatus.error)) && (
                <div
                  role="status"
                  aria-live="polite"
                  className="flex min-h-9 shrink-0 items-center justify-between gap-3 border-b px-4 py-1 text-[12px]"
                  style={{
                    backgroundColor: igCrawlStatus.error
                      ? "var(--status-danger-bg)"
                      : "var(--bg-subtle)",
                    borderColor: igCrawlStatus.error
                      ? "var(--status-danger-border)"
                      : "var(--border)",
                  }}
                >
                  <div className="flex min-w-0 items-center gap-2 tabular-nums">
                    {igCrawlStatus.running ? (
                      <Loader2
                        className="h-3.5 w-3.5 shrink-0 animate-spin"
                        style={{ color: "var(--accent)" }}
                      />
                    ) : igCrawlStatus.error ? (
                      <AlertCircle
                        className="h-3.5 w-3.5 shrink-0"
                        style={{ color: "var(--status-danger)" }}
                      />
                    ) : (
                      <CheckCircle2
                        className="h-3.5 w-3.5 shrink-0"
                        style={{ color: "var(--status-success)" }}
                      />
                    )}
                    <span
                      className="shrink-0 font-medium"
                      style={{ color: "var(--fg-primary)" }}
                    >
                      @{igCrawlStatus.username || "instagram"}
                    </span>
                    <span
                      className="truncate"
                      style={{
                        color: igCrawlStatus.error
                          ? "var(--status-danger)"
                          : "var(--fg-secondary)",
                      }}
                      title={igCrawlStatus.error ?? igCrawlStatus.output_dir}
                    >
                      {igCrawlStatus.running
                        ? `抓取中（第 ${igCrawlStatus.pages_fetched} 頁 · ${igCrawlStatus.posts_discovered}${
                            igCrawlStatus.total_posts
                              ? `/${igCrawlStatus.total_posts}`
                              : ""
                          } 則 · 已排入 ${igCrawlStatus.files_enqueued} 檔）`
                        : igCrawlStatus.error
                          ? `抓取中斷：${igCrawlStatus.error}${
                              igCrawlStatus.files_enqueued > 0
                                ? `（已排入 ${igCrawlStatus.files_enqueued} 檔）`
                                : ""
                            }`
                          : `已完成（共排入 ${igCrawlStatus.files_enqueued} 個檔案） → ${igCrawlStatus.output_dir}`}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {igCrawlStatus.output_dir &&
                      igCrawlStatus.files_enqueued > 0 && (
                        <button
                          type="button"
                          onClick={() =>
                            void handleOpenDefaultDir(igCrawlStatus.output_dir)
                          }
                          className="tdm-btn-outline h-6 rounded-[5px] px-2.5 text-[12px]"
                        >
                          開啟資料夾
                        </button>
                      )}
                    {igCrawlStatus.running ? (
                      <button
                        type="button"
                        onClick={() => void handleCancelInstagramCrawl()}
                        className="tdm-btn-danger-outline h-6 rounded-[5px] px-2.5 text-[12px]"
                      >
                        停止
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => setIgCrawlStatus(null)}
                        aria-label="關閉爬蟲提示"
                        className="tdm-btn-ghost flex h-6 w-6 items-center justify-center rounded"
                      >
                        <X className="h-3.5 w-3.5" />
                      </button>
                    )}
                  </div>
                </div>
              )}

            {/* Slim Inline Clipboard Notice Strip */}
            {clipboardBannerUrl && (
              <div
                role="status"
                aria-live="polite"
                className="flex h-9 shrink-0 items-center justify-between gap-3 border-b px-4 text-[12px]"
                style={{
                  backgroundColor: "var(--bg-subtle)",
                  borderColor: "var(--border)",
                }}
              >
                <div className="flex min-w-0 items-center gap-2">
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: "var(--accent)" }}
                  />
                  <span
                    className="shrink-0 font-medium"
                    style={{ color: "var(--fg-primary)" }}
                  >
                    剪貼簿連結
                  </span>
                  <span
                    className="truncate font-mono text-[12px]"
                    style={{ color: "var(--fg-secondary)" }}
                  >
                    {clipboardBannerUrl}
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  <button
                    type="button"
                    onClick={() => {
                      const target = clipboardBannerUrl;
                      setClipboardBannerUrl(null);
                      setUrlInput(target);
                      void runProbe(target);
                    }}
                    className="tdm-btn-primary h-6 rounded-[5px] px-2.5 text-[12px] font-medium"
                  >
                    解析
                  </button>
                  <button
                    type="button"
                    onClick={() => setClipboardBannerUrl(null)}
                    className="tdm-btn-ghost h-6 rounded-[5px] px-2 text-[12px]"
                  >
                    忽略
                  </button>
                </div>
              </div>
            )}

            {/* Container-Query Aligned Column Headers */}
            {filteredTasks.length > 0 && (
              <div
                className="flex h-8 shrink-0 items-center gap-3 border-b px-4 text-[11px] font-medium"
                style={{
                  backgroundColor: "var(--bg-chrome)",
                  borderColor: "var(--border)",
                  color: "var(--fg-muted)",
                }}
              >
                <div className="flex min-w-0 flex-1 items-center gap-4">
                  <div className="min-w-0 flex-1 pl-7">名稱與狀態</div>
                  <div className="w-14 shrink-0 text-right">進度</div>
                  <div className="hidden w-32 shrink-0 text-right @[640px]:block">
                    大小
                  </div>
                  <div className="hidden w-28 shrink-0 text-right @[500px]:block">
                    速率 / 剩餘
                  </div>
                </div>
                <div className="w-28 shrink-0 text-right">操作</div>
              </div>
            )}

            {/* Task Queue List / Quiet Empty State */}
            {filteredTasks.length === 0 ? (
              <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
                <p
                  className="text-[15px] font-medium"
                  style={{ color: "var(--fg-primary)" }}
                >
                  {tasks.length === 0
                    ? "尚無下載任務"
                    : "目前的篩選條件下沒有相符的項目"}
                </p>
                <p
                  className="mt-1.5 max-w-md text-[13px] leading-relaxed"
                  style={{ color: "var(--fg-muted)" }}
                >
                  {tasks.length === 0
                    ? "在上方貼上直鏈、Instagram 貼文／主頁、magnet: 磁力、.torrent、123/藍奏雲、HLS (.m3u8)、Bilibili 或 YouTube 網址，或透過瀏覽器擴充套件自動攔截與推送。"
                    : "試著切換左側狀態／類型篩選，或清除搜尋關鍵字。"}
                </p>
                {tasks.length === 0 ? (
                  <div
                    className="mt-4 flex flex-wrap items-center justify-center gap-3 text-[12px]"
                    style={{ color: "var(--fg-muted)" }}
                  >
                    <span>
                      按{" "}
                      <kbd
                        className="rounded border px-1.5 py-0.5 font-mono text-[11px]"
                        style={{ borderColor: "var(--border-strong)" }}
                      >
                        Ctrl+K
                      </kbd>{" "}
                      輸入網址
                    </span>
                    <span>·</span>
                    <span>雙擊任務開啟詳情矩陣</span>
                    <span>·</span>
                    <span>單檔最高 64 執行緒無鎖併發</span>
                  </div>
                ) : (
                  hasActiveFilter && (
                    <button
                      type="button"
                      onClick={() => {
                        setFilter("all");
                        setCategory("all");
                        setSearchQuery("");
                      }}
                      className="tdm-btn-outline mt-4 rounded-md px-3 py-1.5 text-[12px] font-medium"
                    >
                      重設所有篩選
                    </button>
                  )
                )}
              </div>
            ) : (
              <div
                ref={listContainerRef}
                role="grid"
                aria-label="下載任務清單"
                onScroll={
                  useVirtual
                    ? (e) => setScrollTop(e.currentTarget.scrollTop)
                    : undefined
                }
                className="flex-1 overflow-y-auto"
              >
                {padTop > 0 && <div style={{ height: padTop }} />}
                {visibleTasks.map((task) => (
                  <TaskRow
                    key={task.id}
                    task={task}
                    selected={selectedTask?.id === task.id}
                    onSelect={handleSelectRow}
                    onInspect={handleInspectRow}
                    onPause={handlePauseTask}
                    onResume={handleResumeTask}
                    onOpenFolder={handleOpenFolder}
                    onDelete={handleRequestDeleteTask}
                  />
                ))}
                {padBottom > 0 && <div style={{ height: padBottom }} />}
              </div>
            )}
          </main>
        )}

        {/* On-Demand Right Inspector (docked on >=1200px, slide-over overlay below 1200px) */}
        {page === "tasks" && inspectorOpen && (
          <InspectorDrawer
            task={selectedTask}
            overlay={!isWideViewport}
            onClose={() => setInspectorOpen(false)}
            onPause={handlePauseTask}
            onResume={handleResumeTask}
            onOpenFolder={handleOpenFolder}
            onDelete={handleRequestDeleteTask}
          />
        )}
      </div>

      {/* Classic Desktop Bottom Status Bar */}
      <StatusBar
        totalSpeedBps={counts.totalSpeed}
        speedHistory={speedHistory}
        activeCount={counts.active}
        completedCount={counts.completed}
        httpWorkers={counts.httpWorkers}
        btPeers={counts.btPeers}
        maxConnections={settings.max_connections}
        ffmpegAvailable={ffmpegAvailable}
        clipboardWatch={settings.clipboard_watch}
        appVersion={appVersion}
        onOpenFfmpegSettings={handleOpenFfmpegSettings}
      />

      {/* Stream / Playlist Picker Dialog (keyed per request to prevent stale state) */}
      {pickerState && (
        <StreamPickerModal
          key={pickerState.reqId}
          extraction={pickerState.extraction}
          headers={pickerState.headers}
          ffmpegAvailable={ffmpegAvailable}
          onClose={() => setPickerState(null)}
          onOpenFfmpegSettings={handleOpenFfmpegSettings}
          onStartSplitDash={(t, fn, v, a) =>
            void handleStartSplitDash(t, fn, v, a)
          }
          onStartSingle={(t, fn, s) => void handleStartSingle(t, fn, s)}
          onEnqueuePlaylistEntry={handleEnqueuePlaylistEntry}
          onEnqueueAllPlaylist={(es, h) => void handleEnqueueAllPlaylist(es, h)}
          onStartInstagramFullCrawl={(u, h) =>
            void handleStartInstagramFullCrawl(u, h)
          }
        />
      )}

      {/* Safe Task Removal Dialog (prevents accidental deletion + enables disk cleanup) */}
      {deleteTarget && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center p-4"
          style={{ backgroundColor: "var(--modal-backdrop)" }}
          onClick={() => setDeleteTarget(null)}
        >
          <div
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="delete-task-title"
            className="w-full max-w-md rounded-xl border p-5"
            style={{
              backgroundColor: "var(--bg-elevated)",
              borderColor: "var(--border-strong)",
              boxShadow: "var(--modal-shadow)",
            }}
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="delete-task-title" className="text-[15px] font-semibold">
              移除下載任務
            </h2>
            <p
              className="mt-2 break-all text-[13px] leading-relaxed"
              style={{ color: "var(--fg-secondary)" }}
            >
              確定要移除「{deleteTarget.filename}」？
              {["Downloading", "Queued", "Probing", "Muxing"].includes(
                deleteTarget.status
              ) && "此任務仍在進行中，移除後將會中止傳輸。"}
            </p>
            <div className="mt-5 flex flex-wrap items-center justify-end gap-2">
              <button
                type="button"
                onClick={() => setDeleteTarget(null)}
                className="tdm-btn-ghost rounded-md px-3 py-1.5 text-[12px] font-medium"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void handleConfirmDeleteTask(false)}
                className="tdm-btn-primary rounded-md px-3 py-1.5 text-[12px] font-medium"
              >
                僅移除紀錄
              </button>
              <button
                type="button"
                onClick={() => void handleConfirmDeleteTask(true)}
                className="tdm-btn-danger-outline rounded-md px-3 py-1.5 text-[12px] font-medium"
              >
                移除並刪除檔案
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Accessible Flat Crisp Toasts */}
      <div
        role="status"
        aria-live="polite"
        aria-atomic="false"
        className="pointer-events-none fixed right-4 bottom-10 z-50 flex flex-col gap-1.5"
      >
        {toasts.map((toast) => (
          <div
            key={toast.id}
            className="pointer-events-auto flex max-w-md items-center gap-2 rounded-lg border px-3 py-2 text-[12px]"
            style={{
              backgroundColor: "var(--bg-elevated)",
              borderColor: "var(--border-strong)",
              boxShadow: "var(--toast-shadow)",
            }}
          >
            <span
              className="h-1.5 w-1.5 shrink-0 rounded-full"
              style={{
                backgroundColor:
                  toast.level === "error"
                    ? "var(--status-danger)"
                    : toast.level === "success"
                      ? "var(--status-success)"
                      : toast.level === "warning"
                        ? "var(--status-warning)"
                        : "var(--accent)",
              }}
            />
            <span className="min-w-0 flex-1 break-words leading-snug">
              {toast.message}
            </span>
            {toast.level === "error" && (
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard?.writeText(toast.message);
                }}
                title="複製錯誤訊息"
                aria-label="複製錯誤訊息"
                className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
              >
                <Copy className="h-3 w-3" />
              </button>
            )}
            <button
              type="button"
              onClick={() => dismissToast(toast.id)}
              title="關閉通知"
              aria-label="關閉通知"
              className="tdm-btn-ghost flex h-6 w-6 shrink-0 items-center justify-center rounded"
            >
              <X className="h-3 w-3" />
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}

function SidebarItem({
  icon,
  label,
  count,
  dangerCount = false,
  active,
  onClick,
}: {
  icon: React.ReactNode;
  label: string;
  count?: number;
  dangerCount?: boolean;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={active ? "page" : undefined}
      className={`flex h-7 w-full items-center justify-between rounded-md px-2.5 text-[13px] ${
        active ? "tdm-sidebar-item-active" : "tdm-sidebar-item"
      }`}
    >
      <span className="flex items-center gap-2">
        <span
          style={{ color: active ? "var(--fg-primary)" : "var(--fg-muted)" }}
        >
          {icon}
        </span>
        <span>{label}</span>
      </span>
      {typeof count === "number" && (
        <span
          className="tabular-nums text-[11px]"
          style={{
            color: dangerCount ? "var(--status-danger)" : "var(--fg-muted)",
            fontWeight: dangerCount ? 600 : 400,
          }}
        >
          {count}
        </span>
      )}
    </button>
  );
}
