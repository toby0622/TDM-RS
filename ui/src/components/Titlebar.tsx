import { getCurrentWindow } from "@tauri-apps/api/window";
import { Contrast, Minus, Moon, Square, Sun, X } from "lucide-react";
import { memo } from "react";
import { ThemeMode } from "../types";
import { BrandMark } from "./BrandMark";

interface TitlebarProps {
  themeMode: ThemeMode;
  onCycleTheme: () => void;
}

export const Titlebar = memo(function Titlebar({
  themeMode,
  onCycleTheme,
}: TitlebarProps) {
  const isTauri = "__TAURI_INTERNALS__" in window;

  const handleMinimize = () => {
    if (isTauri) void getCurrentWindow().minimize();
  };
  const handleToggleMax = () => {
    if (isTauri) void getCurrentWindow().toggleMaximize();
  };
  const handleCloseToTray = () => {
    if (isTauri) void getCurrentWindow().close();
  };

  const themeLabel =
    themeMode === "obsidian"
      ? "曜石深色"
      : themeMode === "oled"
        ? "純黑 OLED"
        : "淺色";

  return (
    <header
      data-tauri-drag-region
      className="flex h-[38px] shrink-0 items-center justify-between border-b pl-3"
      style={{
        backgroundColor: "var(--bg-chrome)",
        borderColor: "var(--border)",
      }}
    >
      {/* Unified Pixel-Aligned Brand Mark + Wordmark */}
      <div data-tauri-drag-region className="flex items-center gap-2">
        <BrandMark size={18} />
        <span
          className="text-[13px] font-semibold tracking-[-0.015em]"
          style={{ color: "var(--fg-primary)" }}
        >
          TDM-RS
        </span>
      </div>

      {/* Right Theme Switch & Windows-Native Window Controls */}
      <div className="flex h-full items-center">
        <button
          type="button"
          onClick={onCycleTheme}
          title={`切換主題（目前：${themeLabel}）`}
          aria-label={`切換主題，目前為${themeLabel}`}
          className="tdm-btn-ghost flex h-7 w-7 items-center justify-center rounded-md"
        >
          {themeMode === "light" ? (
            <Sun className="h-3.5 w-3.5" />
          ) : themeMode === "oled" ? (
            <Contrast className="h-3.5 w-3.5" />
          ) : (
            <Moon className="h-3.5 w-3.5" />
          )}
        </button>

        <div
          className="mx-1.5 h-3.5 w-px"
          style={{ backgroundColor: "var(--border)" }}
        />

        <button
          onClick={handleMinimize}
          aria-label="最小化"
          title="最小化"
          className="tdm-btn-ghost flex h-full w-11 items-center justify-center"
        >
          <Minus className="h-3.5 w-3.5" />
        </button>
        <button
          onClick={handleToggleMax}
          aria-label="最大化"
          title="最大化 / 還原"
          className="tdm-btn-ghost flex h-full w-11 items-center justify-center"
        >
          <Square className="h-3 w-3" />
        </button>
        <button
          type="button"
          onClick={handleCloseToTray}
          aria-label="縮至系統匣"
          title="最小化至系統匣"
          className="tdm-btn-close flex h-full w-11 items-center justify-center"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>
    </header>
  );
});
