import {
  Archive,
  File,
  Film,
  FolderOpen,
  Image as ImageIcon,
  Magnet,
  Music,
  Pause,
  Play,
  RotateCw,
  Trash2,
} from "lucide-react";
import { memo } from "react";
import {
  classifyTaskCategory,
  computePercent,
  formatBytes,
  formatEta,
  statusMeta,
  TaskItem,
} from "../types";

interface TaskRowProps {
  task: TaskItem;
  selected: boolean;
  onSelect: (id: string) => void;
  onInspect: (id: string) => void;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onOpenFolder: (path: string) => void;
  onDelete: (id: string) => void;
}

export const TaskRow = memo(function TaskRow({
  task,
  selected,
  onSelect,
  onInspect,
  onPause,
  onResume,
  onOpenFolder,
  onDelete,
}: TaskRowProps) {
  const category = classifyTaskCategory(task);
  const isBt = task.id.startsWith("bt-");
  const pct = computePercent(task);
  const status = statusMeta(task.status);
  const isDownloading = task.status === "Downloading";
  const isFailed = task.status === "Failed";
  const canPause =
    task.status === "Downloading" ||
    task.status === "Queued" ||
    task.status === "Probing";
  const canResume = task.status === "Paused" || task.status === "Failed";

  const CatIcon =
    category === "torrent"
      ? Magnet
      : category === "video"
        ? Film
        : category === "image"
          ? ImageIcon
          : category === "audio"
            ? Music
            : category === "archive"
              ? Archive
              : File;

  const dirHint = task.output_path
    ? task.output_path.replace(/[\\/][^\\/]+$/, "")
    : null;

  return (
    <div
      role="row"
      aria-selected={selected}
      className={`tdm-row group flex items-center gap-3 border-b px-4 py-2.5 transition-colors ${
        selected ? "tdm-row-selected" : ""
      }`}
      style={{ borderColor: "var(--border)" }}
    >
      {/* Non-nested focusable selection region (sibling to action buttons for WCAG 2.1.1 / 4.1.2) */}
      <button
        type="button"
        onClick={() => onSelect(task.id)}
        onDoubleClick={() => onInspect(task.id)}
        aria-pressed={selected}
        className="flex min-w-0 flex-1 items-center gap-4 rounded text-left focus-visible:outline-offset-2"
      >
        {/* File Name + Inline Status + Thin Progress Bar */}
        <div className="flex min-w-0 flex-1 items-start gap-3">
          <CatIcon
            className="mt-0.5 h-4 w-4 shrink-0"
            style={{ color: "var(--fg-muted)" }}
            strokeWidth={1.75}
            aria-hidden="true"
          />

          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <span
                title={task.filename}
                className="truncate text-[13px] font-medium"
                style={{ color: "var(--fg-primary)" }}
              >
                {task.filename}
              </span>

              <span
                className="inline-flex shrink-0 items-center gap-1.5 text-[11px]"
                style={{ color: "var(--fg-secondary)" }}
              >
                <span
                  className="h-1.5 w-1.5 rounded-full"
                  style={{ backgroundColor: status.dotColor }}
                />
                {status.label}
              </span>

              {dirHint && (
                <span
                  title={task.output_path ?? dirHint}
                  className="hidden truncate font-mono text-[11px] @[820px]:inline"
                  style={{ color: "var(--fg-muted)" }}
                >
                  · {dirHint}
                </span>
              )}
            </div>

            {/* Crisp 3px Flat Progress Track (GPU-composited scaleX, zero layout thrash) */}
            <div
              role="progressbar"
              aria-label={`${task.filename} 下載進度`}
              aria-valuenow={Math.round(pct)}
              aria-valuemin={0}
              aria-valuemax={100}
              className="mt-2 h-[3px] w-full overflow-hidden rounded-full"
              style={{ backgroundColor: "var(--track-bg)" }}
            >
              <div
                className="h-full w-full origin-left rounded-full transition-transform duration-150"
                style={{
                  transform: `scaleX(${pct / 100})`,
                  backgroundColor: status.barColor,
                }}
              />
            </div>

            {task.error_message && (
              <div
                title={task.error_message}
                className="mt-1.5 truncate text-[11px]"
                style={{ color: "var(--status-danger)" }}
              >
                {task.error_message}
              </div>
            )}
          </div>
        </div>

        {/* Progress % */}
        <div
          className="w-14 shrink-0 text-right tabular-nums text-[12px] font-medium"
          style={{ color: "var(--fg-primary)" }}
        >
          {pct.toFixed(1)}%
        </div>

        {/* Size Column (container-query driven) */}
        <div
          className="hidden w-32 shrink-0 text-right tabular-nums text-[12px] @[640px]:block"
          style={{ color: "var(--fg-secondary)" }}
        >
          {task.total_bytes
            ? `${formatBytes(task.downloaded_bytes)} / ${formatBytes(task.total_bytes)}`
            : formatBytes(task.downloaded_bytes)}
        </div>

        {/* Speed / ETA Column (container-query driven) */}
        <div className="hidden w-28 shrink-0 text-right tabular-nums @[500px]:block">
          <div
            className="text-[12px] font-medium"
            style={{
              color:
                task.speed_bps > 0 ? "var(--fg-primary)" : "var(--fg-muted)",
            }}
          >
            {task.speed_bps > 0 ? `${formatBytes(task.speed_bps)}/s` : "--"}
          </div>
          <div className="text-[11px]" style={{ color: "var(--fg-muted)" }}>
            {isDownloading
              ? `${formatEta(task.eta_secs)} · ${task.active_workers} ${isBt ? "節點" : "連線"}`
              : task.active_workers > 0
                ? `${task.active_workers} ${isBt ? "節點" : "連線"}`
                : "--"}
          </div>
        </div>
      </button>

      {/* Sibling Inline Row Actions (safe separation before Trash) */}
      <div className="flex w-28 shrink-0 items-center justify-end gap-1">
        {canPause && (
          <button
            type="button"
            onClick={() => onPause(task.id)}
            title="暫停"
            aria-label={`暫停 ${task.filename}`}
            className="tdm-btn-ghost flex h-7 w-7 items-center justify-center rounded-md"
          >
            <Pause className="h-3.5 w-3.5" />
          </button>
        )}
        {canResume && (
          <button
            type="button"
            onClick={() => onResume(task.id)}
            title={isFailed ? "重試" : "繼續下載"}
            aria-label={`${isFailed ? "重試" : "繼續下載"} ${task.filename}`}
            className="tdm-btn-ghost flex h-7 w-7 items-center justify-center rounded-md"
          >
            {isFailed ? (
              <RotateCw className="h-3.5 w-3.5" />
            ) : (
              <Play className="h-3.5 w-3.5" />
            )}
          </button>
        )}
        {task.output_path && (
          <button
            type="button"
            onClick={() => onOpenFolder(task.output_path!)}
            title="開啟資料夾"
            aria-label={`開啟 ${task.filename} 所在資料夾`}
            className="tdm-btn-ghost flex h-7 w-7 items-center justify-center rounded-md"
          >
            <FolderOpen className="h-3.5 w-3.5" />
          </button>
        )}
        <button
          type="button"
          onClick={() => onDelete(task.id)}
          title="移除任務"
          aria-label={`移除 ${task.filename}`}
          className="tdm-btn-danger-ghost ml-1 flex h-7 w-7 items-center justify-center rounded-md"
        >
          <Trash2 className="h-3.5 w-3.5" />
        </button>
      </div>
    </div>
  );
});
