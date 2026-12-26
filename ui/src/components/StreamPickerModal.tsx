import { useEffect, useId, useMemo, useRef, useState } from "react";
import { AlertTriangle, Check, X } from "lucide-react";
import {
  ExtractionResult,
  formatBitrate,
  formatBytes,
  formatEta,
  isInstagramProfileUrl,
  MediaStream,
  PlaylistEntry,
} from "../types";
import { TextInput } from "./Primitives";

interface StreamPickerModalProps {
  extraction: ExtractionResult;
  headers: Record<string, string>;
  ffmpegAvailable: boolean;
  onClose: () => void;
  onOpenFfmpegSettings: () => void;
  onStartSplitDash: (
    title: string,
    filename: string,
    video: MediaStream,
    audio: MediaStream
  ) => void;
  onStartSingle: (title: string, filename: string, stream: MediaStream) => void;
  onEnqueuePlaylistEntry: (
    entry: PlaylistEntry,
    headers: Record<string, string>
  ) => Promise<void>;
  onEnqueueAllPlaylist: (
    entries: PlaylistEntry[],
    headers: Record<string, string>
  ) => void;
  onStartInstagramFullCrawl?: (
    webpageUrl: string,
    headers: Record<string, string>
  ) => void;
}

export function StreamPickerModal({
  extraction,
  headers,
  ffmpegAvailable,
  onClose,
  onOpenFfmpegSettings,
  onStartSplitDash,
  onStartSingle,
  onEnqueuePlaylistEntry,
  onEnqueueAllPlaylist,
  onStartInstagramFullCrawl,
}: StreamPickerModalProps) {
  const titleId = useId();
  const filenameId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);

  const isSingle = "Single" in extraction;
  const singleData = isSingle ? extraction.Single : null;
  const playlistData = !isSingle ? extraction.Playlist : null;

  const [filename, setFilename] = useState(() => {
    if (singleData) {
      return singleData.suggested_filename ?? `${singleData.title}.mp4`;
    }
    return "playlist.mp4";
  });

  const videoStreams = useMemo(
    () =>
      singleData
        ? singleData.streams
            .map((s, idx) => ({ s, idx }))
            .filter(({ s }) => s.media_type === "VideoOnly")
        : [],
    [singleData]
  );

  const audioStreams = useMemo(
    () =>
      singleData
        ? singleData.streams
            .map((s, idx) => ({ s, idx }))
            .filter(({ s }) => s.media_type === "AudioOnly")
        : [],
    [singleData]
  );

  const [selectedVideoIdx, setSelectedVideoIdx] = useState<number>(
    videoStreams[0]?.idx ?? 0
  );
  const [selectedAudioIdx, setSelectedAudioIdx] = useState<number>(
    audioStreams[0]?.idx ?? 0
  );
  const [selectedSingleIdx, setSelectedSingleIdx] = useState<number>(0);

  // Playlist multi-select & per-item added status (without forcing modal close)
  const [checkedPlaylist, setCheckedPlaylist] = useState<Set<number>>(() => {
    if (!playlistData) return new Set();
    return new Set(playlistData.entries.map((e) => e.index));
  });
  const [addedEntries, setAddedEntries] = useState<Set<number>>(
    () => new Set()
  );

  const hasSplitDash = videoStreams.length > 0 && audioStreams.length > 0;

  // Focus trap + focus restoration + Escape close (owned solely by this modal)
  useEffect(() => {
    const previouslyFocused = document.activeElement as HTMLElement | null;
    const dialog = dialogRef.current;
    const getFocusable = () =>
      dialog
        ? Array.from(
            dialog.querySelectorAll<HTMLElement>(
              'button:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])'
            )
          )
        : [];

    const firstFocusable = getFocusable()[0];
    firstFocusable?.focus();

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
        return;
      }
      if (e.key === "Tab") {
        const focusables = getFocusable();
        if (focusables.length === 0) return;
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        if (e.shiftKey) {
          if (document.activeElement === first || !dialog?.contains(document.activeElement)) {
            e.preventDefault();
            last.focus();
          }
        } else if (
          document.activeElement === last ||
          !dialog?.contains(document.activeElement)
        ) {
          e.preventDefault();
          first.focus();
        }
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      previouslyFocused?.focus?.();
    };
  }, [onClose]);

  const togglePlaylistItem = (index: number) => {
    setCheckedPlaylist((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  };

  const allPlaylistChecked =
    !!playlistData &&
    playlistData.entries.length > 0 &&
    checkedPlaylist.size === playlistData.entries.length;

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ backgroundColor: "var(--modal-backdrop)" }}
      onClick={onClose}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex max-h-[82vh] w-full max-w-xl flex-col overflow-hidden rounded-xl border"
        style={{
          backgroundColor: "var(--bg-elevated)",
          borderColor: "var(--border-strong)",
          boxShadow: "var(--modal-shadow)",
        }}
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div
          className="flex items-start justify-between gap-4 border-b px-5 py-3.5"
          style={{ borderColor: "var(--border)" }}
        >
          <div className="min-w-0">
            <h2 id={titleId} className="text-[15px] font-semibold">
              {isSingle ? "選擇畫質與串流軌道" : "播放清單項目"}
            </h2>
            <p
              className="mt-0.5 truncate text-[12px]"
              style={{ color: "var(--fg-secondary)" }}
            >
              {singleData?.title ?? playlistData?.title}
              {singleData?.duration_secs
                ? ` · ${formatEta(singleData.duration_secs)}`
                : ""}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="關閉視窗"
            className="tdm-btn-ghost flex h-7 w-7 shrink-0 items-center justify-center rounded-md"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Single Stream Picker */}
        {singleData && (
          <div className="flex flex-1 flex-col gap-5 overflow-y-auto px-5 py-4">
            {hasSplitDash && !ffmpegAvailable && (
              <div
                role="alert"
                className="flex items-start justify-between gap-3 rounded-lg border px-3.5 py-2.5 text-[12px]"
                style={{
                  backgroundColor: "var(--status-danger-bg)",
                  borderColor: "var(--status-danger-border)",
                  color: "var(--fg-primary)",
                }}
              >
                <div className="flex items-start gap-2">
                  <AlertTriangle
                    className="mt-0.5 h-4 w-4 shrink-0"
                    style={{ color: "var(--status-warning)" }}
                  />
                  <span>
                    未偵測到 FFmpeg，無法無損合併視音分離軌道。請先至設定指定
                    ffmpeg.exe，或改為僅下載音訊。
                  </span>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    onClose();
                    onOpenFfmpegSettings();
                  }}
                  className="tdm-btn-outline shrink-0 rounded-md px-2.5 py-1 text-[12px] font-medium"
                >
                  前往設定
                </button>
              </div>
            )}

            <div>
              <label
                htmlFor={filenameId}
                className="mb-1.5 block text-[12px] font-medium"
                style={{ color: "var(--fg-secondary)" }}
              >
                輸出檔名
              </label>
              <TextInput
                id={filenameId}
                value={filename}
                onChange={setFilename}
                placeholder="output.mp4"
                className="text-[13px]"
              />
            </div>

            {hasSplitDash ? (
              <>
                <TrackTable
                  heading={`視訊軌（${videoStreams.length}）`}
                  items={videoStreams}
                  initialLimit={8}
                  selectedIdx={selectedVideoIdx}
                  onSelect={setSelectedVideoIdx}
                />
                <TrackTable
                  heading={`音訊軌（${audioStreams.length}）`}
                  items={audioStreams}
                  initialLimit={6}
                  selectedIdx={selectedAudioIdx}
                  onSelect={setSelectedAudioIdx}
                />
              </>
            ) : (
              <TrackTable
                heading={`可用串流（${singleData.streams.length}）`}
                items={singleData.streams.map((s, idx) => ({ s, idx }))}
                initialLimit={10}
                selectedIdx={selectedSingleIdx}
                onSelect={setSelectedSingleIdx}
              />
            )}
          </div>
        )}

        {/* Playlist Picker */}
        {playlistData && (
          <div className="flex flex-1 flex-col overflow-hidden">
            <div
              className="flex flex-wrap items-center justify-between gap-2 border-b px-5 py-2.5 text-[12px]"
              style={{ borderColor: "var(--border)" }}
            >
              <div className="flex items-center gap-3">
                <label className="flex cursor-pointer items-center gap-1.5 select-none">
                  <input
                    type="checkbox"
                    checked={allPlaylistChecked}
                    onChange={() => {
                      if (allPlaylistChecked) {
                        setCheckedPlaylist(new Set());
                      } else {
                        setCheckedPlaylist(
                          new Set(playlistData.entries.map((e) => e.index))
                        );
                      }
                    }}
                  />
                  <span style={{ color: "var(--fg-secondary)" }}>
                    全選（已選 {checkedPlaylist.size} /{" "}
                    {playlistData.entries.length}）
                  </span>
                </label>
              </div>
              <div className="flex items-center gap-2">
                {onStartInstagramFullCrawl &&
                isInstagramProfileUrl(playlistData.webpage_url) ? (
                  <>
                    <button
                      type="button"
                      disabled={checkedPlaylist.size === 0}
                      onClick={() =>
                        onEnqueueAllPlaylist(
                          playlistData.entries.filter((e) =>
                            checkedPlaylist.has(e.index)
                          ),
                          headers
                        )
                      }
                      className="tdm-btn-outline rounded-md px-2.5 py-1 text-[12px] font-medium disabled:opacity-40"
                    >
                      下載所選 ({checkedPlaylist.size})
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        onStartInstagramFullCrawl(
                          playlistData.webpage_url,
                          headers
                        )
                      }
                      className="tdm-btn-primary rounded-md px-3 py-1 text-[12px] font-medium"
                    >
                      背景抓取全部貼文
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    disabled={checkedPlaylist.size === 0}
                    onClick={() =>
                      onEnqueueAllPlaylist(
                        playlistData.entries.filter((e) =>
                          checkedPlaylist.has(e.index)
                        ),
                        headers
                      )
                    }
                    className="tdm-btn-primary rounded-md px-3 py-1 text-[12px] font-medium disabled:opacity-40"
                  >
                    下載所選 ({checkedPlaylist.size})
                  </button>
                )}
              </div>
            </div>
            <div className="flex-1 overflow-y-auto">
              {playlistData.entries.map((entry) => {
                const isAdded = addedEntries.has(entry.index);
                return (
                  <div
                    key={entry.index}
                    className="tdm-row flex items-center justify-between gap-3 border-b px-5 py-2.5"
                    style={{ borderColor: "var(--border)" }}
                  >
                    <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5">
                      <input
                        type="checkbox"
                        checked={checkedPlaylist.has(entry.index)}
                        onChange={() => togglePlaylistItem(entry.index)}
                      />
                      <span
                        className="shrink-0 tabular-nums text-[11px]"
                        style={{ color: "var(--fg-muted)" }}
                      >
                        {entry.index + 1}.
                      </span>
                      <span className="truncate text-[13px]">{entry.title}</span>
                    </label>
                    <button
                      type="button"
                      disabled={isAdded}
                      onClick={async () => {
                        await onEnqueuePlaylistEntry(entry, headers);
                        setAddedEntries((prev) => new Set(prev).add(entry.index));
                      }}
                      className="tdm-btn-outline min-h-6 shrink-0 rounded-md px-2.5 py-1 text-[12px] disabled:opacity-50"
                    >
                      {isAdded ? "已加入" : "加入佇列"}
                    </button>
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {/* Footer — Single unambiguous primary CTA honoring user's track selection */}
        {singleData && (
          <div
            className="flex flex-wrap items-center justify-end gap-2 border-t px-5 py-3"
            style={{
              backgroundColor: "var(--bg-chrome)",
              borderColor: "var(--border)",
            }}
          >
            {hasSplitDash ? (
              <>
                <button
                  type="button"
                  onClick={() => {
                    const audio = singleData.streams[selectedAudioIdx];
                    if (!audio) return;
                    const stem = filename.includes(".")
                      ? filename.slice(0, filename.lastIndexOf("."))
                      : filename;
                    onStartSingle(
                      singleData.title,
                      `${stem || "audio"}.${audio.container}`,
                      audio
                    );
                  }}
                  className="tdm-btn-outline rounded-md px-3 py-1.5 text-[12px] font-medium"
                >
                  僅下載音訊
                </button>
                <button
                  type="button"
                  disabled={!ffmpegAvailable}
                  onClick={() => {
                    const v = singleData.streams[selectedVideoIdx];
                    const a = singleData.streams[selectedAudioIdx];
                    if (v && a) {
                      onStartSplitDash(singleData.title, filename, v, a);
                    }
                  }}
                  className="tdm-btn-primary rounded-md px-3.5 py-1.5 text-[12px] font-medium disabled:opacity-40"
                >
                  下載所選（無損合併）
                </button>
              </>
            ) : (
              <button
                type="button"
                onClick={() => {
                  const chosen =
                    singleData.streams[selectedSingleIdx] ??
                    singleData.streams[0];
                  if (chosen) {
                    onStartSingle(singleData.title, filename, chosen);
                  }
                }}
                className="tdm-btn-primary rounded-md px-3.5 py-1.5 text-[12px] font-medium"
              >
                開始下載
              </button>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

function TrackTable({
  heading,
  items,
  initialLimit,
  selectedIdx,
  onSelect,
}: {
  heading: string;
  items: { s: MediaStream; idx: number }[];
  initialLimit: number;
  selectedIdx: number;
  onSelect: (idx: number) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const groupId = useId();
  const visibleItems = expanded ? items : items.slice(0, initialLimit);
  const hiddenCount = Math.max(0, items.length - visibleItems.length);

  return (
    <div>
      <div
        id={groupId}
        className="mb-1.5 text-[12px] font-medium"
        style={{ color: "var(--fg-secondary)" }}
      >
        {heading}
      </div>
      <div
        role="radiogroup"
        aria-labelledby={groupId}
        className="overflow-hidden rounded-lg border"
        style={{ borderColor: "var(--border)" }}
      >
        {visibleItems.map(({ s, idx }) => {
          const active = selectedIdx === idx;
          const res = s.resolution
            ? `${s.resolution[0]}×${s.resolution[1]}${s.fps ? ` ${Math.round(s.fps)}fps` : ""}`
            : s.container.toUpperCase();
          const bitrate = formatBitrate(s.bitrate_bps);
          return (
            <button
              key={s.id + idx}
              type="button"
              role="radio"
              aria-checked={active}
              onClick={() => onSelect(idx)}
              className={`tdm-row flex w-full items-center justify-between gap-3 border-b px-3 py-2 text-left text-[12px] last:border-b-0 ${
                active ? "tdm-row-selected" : ""
              }`}
              style={{ borderColor: "var(--border)" }}
            >
              <div className="flex min-w-0 items-center gap-2">
                <span
                  aria-hidden="true"
                  className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full border"
                  style={{
                    borderColor: active ? "var(--accent)" : "var(--border-strong)",
                    backgroundColor: active ? "var(--accent)" : "transparent",
                    color: "#ffffff",
                  }}
                >
                  {active && <Check className="h-2.5 w-2.5" strokeWidth={3} />}
                </span>
                <span className="truncate font-medium">{s.label}</span>
              </div>

              <div
                className="flex shrink-0 items-center gap-3 tabular-nums text-[12px]"
                style={{ color: "var(--fg-muted)" }}
              >
                <span>{res}</span>
                {bitrate && <span>{bitrate}</span>}
                {s.codecs && (
                  <span className="hidden font-mono sm:inline">{s.codecs}</span>
                )}
                {s.estimated_size && <span>{formatBytes(s.estimated_size)}</span>}
              </div>
            </button>
          );
        })}
      </div>
      {hiddenCount > 0 && (
        <button
          type="button"
          onClick={() => setExpanded(true)}
          className="tdm-btn-ghost mt-1.5 rounded-md px-2 py-1 text-[12px]"
        >
          顯示其餘 {hiddenCount} 條軌道
        </button>
      )}
    </div>
  );
}
