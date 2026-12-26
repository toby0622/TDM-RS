import { memo, useMemo } from "react";
import { formatBytes } from "../types";

interface StatusBarProps {
  totalSpeedBps: number;
  speedHistory: number[];
  activeCount: number;
  completedCount: number;
  httpWorkers: number;
  btPeers: number;
  maxConnections: number;
  ffmpegAvailable: boolean;
  clipboardWatch: boolean;
  appVersion: string;
  onOpenFfmpegSettings: () => void;
}

export const StatusBar = memo(function StatusBar({
  totalSpeedBps,
  speedHistory,
  activeCount,
  completedCount,
  httpWorkers,
  btPeers,
  maxConnections,
  ffmpegAvailable,
  clipboardWatch,
  appVersion,
  onOpenFfmpegSettings,
}: StatusBarProps) {
  const tracePoints = useMemo(() => {
    const data = speedHistory.length >= 2 ? speedHistory : [0, 0];
    const w = 68;
    const h = 14;
    const maxVal = Math.max(...data, 1024);
    return data
      .map((val, i) => {
        const x = (i / (data.length - 1)) * w;
        const y = h - 1.5 - (Math.min(val, maxVal) / maxVal) * (h - 3);
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(" ");
  }, [speedHistory]);

  return (
    <footer
      className="flex h-7 shrink-0 items-center justify-between border-t px-3.5 text-[11px]"
      style={{
        backgroundColor: "var(--bg-chrome)",
        borderColor: "var(--border)",
        color: "var(--fg-muted)",
      }}
    >
      {/* Left System Readiness */}
      <div className="flex items-center gap-3">
        <button
          type="button"
          onClick={onOpenFfmpegSettings}
          title={
            ffmpegAvailable
              ? "FFmpeg 已就緒，點擊開啟設定"
              : "未偵測到 FFmpeg，點擊前往設定路徑"
          }
          className="tdm-btn-ghost flex h-6 items-center gap-1.5 rounded px-1.5"
        >
          <span
            className="h-1.5 w-1.5 rounded-full"
            style={{
              backgroundColor: ffmpegAvailable
                ? "var(--status-success)"
                : "var(--status-warning)",
            }}
          />
          <span style={{ color: "var(--fg-secondary)" }}>
            {ffmpegAvailable ? "FFmpeg 就緒" : "未偵測 FFmpeg（點此設定）"}
          </span>
        </button>

        <span aria-hidden="true" style={{ color: "var(--border-strong)" }}>
          |
        </span>

        <span>{clipboardWatch ? "剪貼簿監聽開啟" : "剪貼簿監聽關閉"}</span>

        <span
          aria-hidden="true"
          className="hidden sm:inline"
          style={{ color: "var(--border-strong)" }}
        >
          |
        </span>

        <span className="hidden tabular-nums sm:inline">
          進行中 {activeCount} · 已完成 {completedCount}
        </span>
      </div>

      {/* Right Live Transfer Telemetry */}
      <div className="flex items-center gap-3 tabular-nums">
        <div className="hidden items-center gap-2 sm:flex" title="即時速率走勢">
          <svg
            width="68"
            height="14"
            viewBox="0 0 68 14"
            aria-hidden="true"
            className="overflow-visible"
          >
            <polyline
              fill="none"
              stroke={totalSpeedBps > 0 ? "var(--accent)" : "var(--fg-muted)"}
              strokeOpacity={totalSpeedBps > 0 ? 1 : 0.45}
              strokeWidth="1.25"
              strokeLinecap="round"
              strokeLinejoin="round"
              points={tracePoints}
            />
          </svg>
          <span
            className="font-medium"
            style={{
              color:
                totalSpeedBps > 0 ? "var(--fg-primary)" : "var(--fg-secondary)",
            }}
          >
            {formatBytes(totalSpeedBps)}/s
          </span>
        </div>

        <span aria-hidden="true" style={{ color: "var(--border-strong)" }}>
          |
        </span>

        <span title={`每任務連線上限：${maxConnections}`}>
          HTTP {httpWorkers} 連線
          {btPeers > 0 ? ` · BT ${btPeers} 節點` : ""}
        </span>

        <span
          aria-hidden="true"
          className="hidden md:inline"
          style={{ color: "var(--border-strong)" }}
        >
          |
        </span>

        <span className="hidden font-mono text-[11px] md:inline">
          v{appVersion}
        </span>
      </div>
    </footer>
  );
});
