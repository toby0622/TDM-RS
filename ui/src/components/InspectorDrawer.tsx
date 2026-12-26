import {
  Check,
  Copy,
  FolderOpen,
  Pause,
  Play,
  RotateCw,
  Trash2,
  X,
} from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import {
  computePercent,
  formatBytes,
  formatEta,
  statusMeta,
  TaskItem,
} from "../types";
import { HeatmapGrid } from "./HeatmapGrid";

interface InspectorDrawerProps {
  task: TaskItem | null;
  overlay?: boolean;
  onClose: () => void;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onOpenFolder: (path: string) => void;
  onDelete: (id: string) => void;
}

export const InspectorDrawer = memo(function InspectorDrawer({
  task,
  overlay = false,
  onClose,
  onPause,
  onResume,
  onOpenFolder,
  onDelete,
}: InspectorDrawerProps) {
  const drawer = (
    <aside
      aria-label="任務詳情面板"
      className={`flex w-[288px] shrink-0 flex-col border-l ${
        overlay ? "h-full" : ""
      }`}
      style={{
        backgroundColor: "var(--bg-chrome)",
        borderColor: "var(--border)",
        boxShadow: overlay ? "var(--modal-shadow)" : "none",
      }}
    >
      {/* Flat Drawer Header */}
      <div
        className="flex h-12 shrink-0 items-center justify-between border-b px-4"
        style={{ borderColor: "var(--border)" }}
      >
        <span
          className="text-[13px] font-semibold"
          style={{ color: "var(--fg-primary)" }}
        >
          任務詳情
        </span>
        <button
          type="button"
          onClick={onClose}
          title="關閉詳情面板"
          aria-label="關閉詳情面板"
          className="tdm-btn-ghost flex h-6 w-6 items-center justify-center rounded-md"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      {!task ? (
        <div className="flex flex-1 items-center justify-center px-6 text-center">
          <p className="text-[12px]" style={{ color: "var(--fg-muted)" }}>
            點選左側任一下載任務以檢視分塊矩陣與傳輸細節。
          </p>
        </div>
      ) : (
        <InspectorBody
          task={task}
          onPause={onPause}
          onResume={onResume}
          onOpenFolder={onOpenFolder}
          onDelete={onDelete}
        />
      )}
    </aside>
  );

  if (overlay) {
    return (
      <div className="fixed inset-x-0 top-[38px] bottom-7 z-40 flex justify-end">
        <div
          aria-hidden="true"
          className="flex-1"
          style={{ backgroundColor: "var(--modal-backdrop)" }}
          onClick={onClose}
        />
        {drawer}
      </div>
    );
  }

  return drawer;
});

function InspectorBody({
  task,
  onPause,
  onResume,
  onOpenFolder,
  onDelete,
}: {
  task: TaskItem;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onOpenFolder: (path: string) => void;
  onDelete: (id: string) => void;
}) {
  const [copiedErr, setCopiedErr] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  const pct = computePercent(task);
  const status = statusMeta(task.status);
  const isBt = task.id.startsWith("bt-");
  const isFailed = task.status === "Failed";
  const canPause =
    task.status === "Downloading" ||
    task.status === "Queued" ||
    task.status === "Probing";
  const canResume = task.status === "Paused" || task.status === "Failed";

  const handleCopyError = () => {
    if (!task.error_message) return;
    void navigator.clipboard?.writeText(task.error_message).then(() => {
      setCopiedErr(true);
      if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => setCopiedErr(false), 1800);
    });
  };

  return (
    <div className="flex flex-1 flex-col overflow-y-auto">
      {/* Section 1: Title & Progress */}
      <div className="border-b p-4" style={{ borderColor: "var(--border)" }}>
        <p
          title={task.filename}
          className="break-all text-[13px] font-medium leading-snug"
          style={{ color: "var(--fg-primary)" }}
        >
          {task.filename}
        </p>

        <div className="mt-2.5 flex items-center justify-between text-[12px]">
          <span
            className="inline-flex items-center gap-1.5"
            style={{ color: "var(--fg-secondary)" }}
          >
            <span
              className="h-1.5 w-1.5 rounded-full"
              style={{ backgroundColor: status.dotColor }}
            />
            {status.label}
          </span>
          <span className="tabular-nums font-semibold">{pct.toFixed(1)}%</span>
        </div>

        <div
          role="progressbar"
          aria-label="任務進度"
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
      </div>

      {/* Section 2: 64-Block Matrix */}
      <div className="border-b p-4" style={{ borderColor: "var(--border)" }}>
        <HeatmapGrid buckets={task.buckets} />
      </div>

      {/* Section 3: Key-Value Telemetry */}
      <div className="border-b p-4" style={{ borderColor: "var(--border)" }}>
        <dl className="flex flex-col gap-2 text-[12px]">
          <SpecRow
            label="傳輸引擎"
            value={isBt ? "BitTorrent P2P" : "HTTP 多執行緒"}
          />
          <SpecRow label="即時速率" value={`${formatBytes(task.speed_bps)}/s`} />
          <SpecRow label="預估剩餘" value={formatEta(task.eta_secs)} />
          <SpecRow label="已下載" value={formatBytes(task.downloaded_bytes)} />
          <SpecRow
            label="總大小"
            value={task.total_bytes ? formatBytes(task.total_bytes) : "未知"}
          />
          <SpecRow
            label={isBt ? "活躍 Peer 節點" : "活躍執行緒"}
            value={
              isBt ? `${task.active_workers} 個` : `${task.active_workers} 條`
            }
          />
        </dl>
      </div>

      {/* Section 4: Path & Error */}
      {task.output_path && (
        <div className="border-b p-4" style={{ borderColor: "var(--border)" }}>
          <div className="text-[11px]" style={{ color: "var(--fg-muted)" }}>
            儲存位置
          </div>
          <p
            className="mt-1 break-all font-mono text-[11px] leading-relaxed select-text"
            style={{ color: "var(--fg-secondary)" }}
          >
            {task.output_path}
          </p>
        </div>
      )}

      {task.error_message && (
        <div className="border-b p-4" style={{ borderColor: "var(--border)" }}>
          <div className="flex items-center justify-between gap-2">
            <span
              className="text-[11px] font-medium"
              style={{ color: "var(--status-danger)" }}
            >
              錯誤詳情
            </span>
            <button
              type="button"
              onClick={handleCopyError}
              className="tdm-btn-ghost flex h-6 items-center gap-1 rounded px-1.5 text-[11px]"
            >
              {copiedErr ? (
                <Check
                  className="h-3 w-3"
                  style={{ color: "var(--status-success)" }}
                />
              ) : (
                <Copy className="h-3 w-3" />
              )}
              {copiedErr ? "已複製" : "複製錯誤"}
            </button>
          </div>
          <p
            className="mt-1 break-all text-[12px] leading-relaxed select-text"
            style={{ color: "var(--status-danger)" }}
          >
            {task.error_message}
          </p>
        </div>
      )}

      {/* Footer Actions */}
      <div className="mt-auto flex flex-col gap-2 p-4">
        <div className="flex gap-2">
          {canPause && (
            <button
              type="button"
              onClick={() => onPause(task.id)}
              className="tdm-btn-outline flex flex-1 items-center justify-center gap-1.5 rounded-md py-1.5 text-[12px] font-medium"
            >
              <Pause className="h-3.5 w-3.5" />
              暫停
            </button>
          )}
          {canResume && (
            <button
              type="button"
              onClick={() => onResume(task.id)}
              className="tdm-btn-primary flex flex-1 items-center justify-center gap-1.5 rounded-md py-1.5 text-[12px] font-medium"
            >
              {isFailed ? (
                <RotateCw className="h-3.5 w-3.5" />
              ) : (
                <Play className="h-3.5 w-3.5" />
              )}
              {isFailed ? "重試" : "繼續"}
            </button>
          )}
          {task.output_path && (
            <button
              type="button"
              onClick={() => onOpenFolder(task.output_path!)}
              className="tdm-btn-outline flex flex-1 items-center justify-center gap-1.5 rounded-md py-1.5 text-[12px] font-medium"
            >
              <FolderOpen className="h-3.5 w-3.5" />
              開啟資料夾
            </button>
          )}
        </div>
        <button
          type="button"
          onClick={() => onDelete(task.id)}
          className="tdm-btn-danger-outline flex w-full items-center justify-center gap-1.5 rounded-md py-1.5 text-[12px] font-medium"
        >
          <Trash2 className="h-3.5 w-3.5" />
          移除任務
        </button>
      </div>
    </div>
  );
}

function SpecRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <dt style={{ color: "var(--fg-muted)" }}>{label}</dt>
      <dd
        className="tabular-nums font-medium"
        style={{ color: "var(--fg-primary)" }}
      >
        {value}
      </dd>
    </div>
  );
}
