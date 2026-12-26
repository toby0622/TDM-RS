import {
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  KeyRound,
  Loader2,
  RefreshCw,
} from "lucide-react";
import { memo, useEffect, useId, useRef, useState } from "react";
import { AppSettings, ThemeMode } from "../types";
import {
  NumberInput,
  RangeSlider,
  SecretInput,
  SegmentedControl,
  TextArea,
  TextInput,
  ToggleSwitch,
} from "./Primitives";

export type SettingsTab = "general" | "download" | "bittorrent" | "integration";

interface SettingsViewProps {
  settings: AppSettings;
  isDirty: boolean;
  initialTab?: SettingsTab;
  ffmpegAvailable: boolean;
  isRefreshingTrackers: boolean;
  onChange: (next: AppSettings) => void;
  onSave: () => void;
  onBrowseFolder: () => void;
  onBrowseFfmpeg: () => void;
  onRegenerateRpcSecret: () => void;
  onRegisterNmh: () => void;
  onOpenHotJsDir: () => void;
  onRefreshTrackers: () => void;
}

const THEME_OPTIONS: { id: ThemeMode; label: string }[] = [
  { id: "obsidian", label: "曜石深色" },
  { id: "oled", label: "純黑 OLED" },
  { id: "light", label: "淺色" },
];

const SETTINGS_TABS: { id: SettingsTab; label: string }[] = [
  { id: "general", label: "一般與外觀" },
  { id: "download", label: "下載與媒體" },
  { id: "bittorrent", label: "BitTorrent" },
  { id: "integration", label: "擴充套件與安全" },
];

export const SettingsView = memo(function SettingsView({
  settings,
  isDirty,
  initialTab = "general",
  ffmpegAvailable,
  isRefreshingTrackers,
  onChange,
  onSave,
  onBrowseFolder,
  onBrowseFfmpeg,
  onRegenerateRpcSecret,
  onRegisterNmh,
  onOpenHotJsDir,
  onRefreshTrackers,
}: SettingsViewProps) {
  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab);
  const [rpcCopied, setRpcCopied] = useState(false);
  const [secretCopied, setSecretCopied] = useState(false);
  const [nmhOpen, setNmhOpen] = useState(false);
  const [btAdvancedOpen, setBtAdvancedOpen] = useState(false);
  const timersRef = useRef<number[]>([]);

  useEffect(() => {
    setActiveTab(initialTab);
  }, [initialTab]);

  useEffect(() => {
    return () => {
      for (const t of timersRef.current) window.clearTimeout(t);
    };
  }, []);

  const rpcEndpoint = `http://127.0.0.1:${settings.rpc_port || 6800}/jsonrpc`;

  const copyText = (text: string, onDone: (v: boolean) => void) => {
    void navigator.clipboard
      ?.writeText(text)
      .then(() => {
        onDone(true);
        const id = window.setTimeout(() => onDone(false), 1800);
        timersRef.current.push(id);
      })
      .catch(() => {
        // ignore clipboard denial gracefully
      });
  };

  return (
    <main className="flex min-w-0 flex-1 flex-col overflow-hidden">
      {/* Top Bar */}
      <div
        className="flex h-12 shrink-0 items-center justify-between gap-4 border-b px-6"
        style={{ borderColor: "var(--border)" }}
      >
        <div className="flex items-center gap-3">
          <h1 className="text-[18px] font-semibold tracking-[-0.02em]">設定</h1>
          {isDirty && (
            <span
              className="inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{
                backgroundColor: "var(--bg-selected)",
                color: "var(--status-warning)",
              }}
            >
              <span
                className="h-1.5 w-1.5 rounded-full"
                style={{ backgroundColor: "var(--status-warning)" }}
              />
              尚未儲存
            </span>
          )}
        </div>
        <button
          type="button"
          disabled={!isDirty}
          onClick={onSave}
          title="儲存變更（Ctrl+S）"
          className="tdm-btn-primary rounded-md px-3.5 py-1.5 text-[12px] font-medium disabled:opacity-40"
        >
          儲存變更
        </button>
      </div>

      {/* Focused 4-Tab Sub-Navigation (eliminates flat 20-item wall) */}
      <div
        role="tablist"
        aria-label="設定分類"
        className="flex shrink-0 items-center gap-1 border-b px-6 pt-2"
        style={{
          backgroundColor: "var(--bg-chrome)",
          borderColor: "var(--border)",
        }}
      >
        {SETTINGS_TABS.map((tab) => {
          const active = activeTab === tab.id;
          return (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={active}
              onClick={() => setActiveTab(tab.id)}
              className="relative -mb-px border-b-2 px-3 pb-2.5 pt-1 text-[13px] font-medium transition-colors"
              style={{
                borderColor: active ? "var(--fg-primary)" : "transparent",
                color: active ? "var(--fg-primary)" : "var(--fg-secondary)",
              }}
            >
              {tab.label}
            </button>
          );
        })}
      </div>

      {/* Tab Content */}
      <div role="tabpanel" className="flex-1 overflow-y-auto px-6 py-6">
        <div className="mx-auto flex max-w-2xl flex-col pb-8">
          {activeTab === "general" && (
            <>
              <SettingsGroup title="外觀與儲存位置">
                <SettingRow
                  label="介面主題"
                  description="套用桌面配色（點擊標題列圖示可快速循環切換）。"
                >
                  {(id, descId) => (
                    <SegmentedControl
                      id={id}
                      ariaLabel="介面主題"
                      ariaDescribedBy={descId}
                      options={THEME_OPTIONS}
                      value={settings.theme_mode}
                      onChange={(theme_mode) =>
                        onChange({ ...settings, theme_mode })
                      }
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="預設下載目錄"
                  description="新任務預設儲存的位置（同時套用於 HTTP、Instagram 與 BT 任務，點選「瀏覽」即會即時儲存）。"
                  stacked
                >
                  {() => (
                    <div className="flex items-center gap-2">
                      <div
                        className="flex h-8 flex-1 items-center truncate rounded-md border px-3 font-mono text-[12px] select-text"
                        style={{
                          backgroundColor: "var(--bg-input)",
                          borderColor: "var(--border-strong)",
                          color: "var(--fg-primary)",
                        }}
                      >
                        {settings.default_output_dir}
                      </div>
                      <button
                        type="button"
                        onClick={onBrowseFolder}
                        className="tdm-btn-outline h-8 shrink-0 rounded-md px-3 text-[12px] font-medium"
                      >
                        瀏覽
                      </button>
                    </div>
                  )}
                </SettingRow>
              </SettingsGroup>

              <SettingsGroup title="系統監聽" last>
                <SettingRow
                  label="剪貼簿網址與磁力偵測"
                  description="複製 HTTP/HTTPS 或 magnet:? 連結時即時提示；關閉後系統不會讀取剪貼簿。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.clipboard_watch}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          clipboard_watch: !settings.clipboard_watch,
                        })
                      }
                    />
                  )}
                </SettingRow>
              </SettingsGroup>
            </>
          )}

          {activeTab === "download" && (
            <>
              <SettingsGroup title="HTTP 引擎與代理">
                <SettingRow
                  label="單檔最大併發連線數"
                  description="每個 HTTP 任務同時開啟的分塊抓取執行緒上限（1–64）。"
                >
                  {(id, descId) => (
                    <RangeSlider
                      id={id}
                      ariaDescribedBy={descId}
                      min={1}
                      max={64}
                      value={settings.max_connections}
                      onChange={(max_connections) =>
                        onChange({ ...settings, max_connections })
                      }
                      unit=" 條"
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="下載速率上限"
                  description="留空代表不限制頻寬（點擊 +/- 每次調整 512 KB/s）。"
                >
                  {(id, descId) => (
                    <NumberInput
                      id={id}
                      ariaDescribedBy={descId}
                      value={settings.speed_limit_kbps}
                      onChange={(speed_limit_kbps) =>
                        onChange({ ...settings, speed_limit_kbps })
                      }
                      min={0}
                      max={10_000_000}
                      step={512}
                      nullable
                      placeholder="不限速"
                      unit="KB/s"
                      widthClass="w-48"
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="HTTP / SOCKS5 全域代理"
                  description="套用於網址解析、HTTP 多執行緒下載與 Tracker 同步（支援 http://、socks5://、socks5h://）。"
                  stacked
                >
                  {(id, descId) => (
                    <TextInput
                      id={id}
                      aria-describedby={descId}
                      mono
                      value={settings.proxy}
                      onChange={(proxy) => onChange({ ...settings, proxy })}
                      placeholder="例如 http://127.0.0.1:7890 或 socks5h://127.0.0.1:7891"
                    />
                  )}
                </SettingRow>
              </SettingsGroup>

              <SettingsGroup title="影音合併（FFmpeg）" last>
                <SettingRow
                  label="FFmpeg 執行檔路徑"
                  description={
                    ffmpegAvailable
                      ? "狀態：已就緒，可無損合併 DASH 視音軌。"
                      : "狀態：未偵測到 ffmpeg.exe，留空將自動搜尋 PATH、tools/ffmpeg 或主程式同目錄。"
                  }
                  stacked
                >
                  {(id, descId) => (
                    <div className="flex items-center gap-2">
                      <TextInput
                        id={id}
                        aria-describedby={descId}
                        mono
                        value={settings.ffmpeg_path}
                        onChange={(ffmpeg_path) =>
                          onChange({ ...settings, ffmpeg_path })
                        }
                        placeholder="留空自動搜尋"
                        className="flex-1"
                      />
                      <button
                        type="button"
                        onClick={onBrowseFfmpeg}
                        className="tdm-btn-outline h-8 shrink-0 rounded-md px-3 text-[12px] font-medium"
                      >
                        瀏覽
                      </button>
                      <span
                        className="inline-flex shrink-0 items-center gap-1.5 text-[12px]"
                        style={{ color: "var(--fg-secondary)" }}
                      >
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{
                            backgroundColor: ffmpegAvailable
                              ? "var(--status-success)"
                              : "var(--status-warning)",
                          }}
                        />
                        {ffmpegAvailable ? "已就緒" : "未偵測"}
                      </span>
                    </div>
                  )}
                </SettingRow>
              </SettingsGroup>
            </>
          )}

          {activeTab === "bittorrent" && (
            <>
              <SettingsGroup title="節點探索與傳輸控制">
                <SettingRow
                  label="DHT 分散式節點探索"
                  description="支援無 Tracker 的磁力連結與公網節點自動探索。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.bt_enable_dht}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          bt_enable_dht: !settings.bt_enable_dht,
                        })
                      }
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="區網節點發現（LSD）"
                  description="自動搜尋同一區域網路內的節點以加速傳輸。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.bt_enable_lsd}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          bt_enable_lsd: !settings.bt_enable_lsd,
                        })
                      }
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="自動埠轉發（UPnP）"
                  description="向路由器申請埠轉發以接受入站連線，提升 NAT 環境連線率。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.bt_enable_upnp}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          bt_enable_upnp: !settings.bt_enable_upnp,
                        })
                      }
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="BT 上傳速率上限"
                  description="留空代表不限制上傳頻寬（點擊 +/- 每次調整 256 KB/s）。"
                >
                  {(id, descId) => (
                    <NumberInput
                      id={id}
                      ariaDescribedBy={descId}
                      value={settings.bt_upload_limit_kbps}
                      onChange={(bt_upload_limit_kbps) =>
                        onChange({ ...settings, bt_upload_limit_kbps })
                      }
                      min={0}
                      max={10_000_000}
                      step={256}
                      nullable
                      placeholder="不限速"
                      unit="KB/s"
                      widthClass="w-48"
                    />
                  )}
                </SettingRow>
              </SettingsGroup>

              <SettingsGroup title="加速 Tracker 與進階網路" last>
                <SettingRow
                  label="自動注入公共加速 Tracker"
                  description="加入公開磁力或種子時自動附加高可用節點（私密種子會自動跳過）。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.bt_auto_trackers}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          bt_auto_trackers: !settings.bt_auto_trackers,
                        })
                      }
                    />
                  )}
                </SettingRow>

                <div>
                  <button
                    type="button"
                    aria-expanded={btAdvancedOpen}
                    onClick={() => setBtAdvancedOpen((v) => !v)}
                    className="tdm-btn-ghost flex items-center gap-1.5 rounded-md px-2 py-1 text-[12px] font-medium"
                  >
                    {btAdvancedOpen ? (
                      <ChevronDown className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronRight className="h-3.5 w-3.5" />
                    )}
                    進階 BT 網路選項（SOCKS5 代理、黑名單、Tracker 清單{" "}
                    {settings.bt_extra_trackers.length} 條）
                  </button>

                  {btAdvancedOpen && (
                    <div className="mt-4 flex flex-col gap-5 pl-2">
                      <SettingRow
                        label="BT 專用 SOCKS5 代理"
                        description="留空時若全域代理為 SOCKS5 會自動沿用。"
                        stacked
                      >
                        {(id, descId) => (
                          <TextInput
                            id={id}
                            aria-describedby={descId}
                            mono
                            value={settings.bt_socks_proxy}
                            onChange={(bt_socks_proxy) =>
                              onChange({ ...settings, bt_socks_proxy })
                            }
                            placeholder="例如 socks5h://127.0.0.1:7890"
                          />
                        )}
                      </SettingRow>

                      <SettingRow
                        label="IP 黑名單訂閱網址"
                        description="支援 P2P IP Blocklist（gzip / 純文字），自動封鎖異常節點。"
                        stacked
                      >
                        {(id, descId) => (
                          <TextInput
                            id={id}
                            aria-describedby={descId}
                            mono
                            value={settings.bt_blocklist_url}
                            onChange={(bt_blocklist_url) =>
                              onChange({ ...settings, bt_blocklist_url })
                            }
                            placeholder="選填，例如 https://.../blocklist.p2p.gz"
                          />
                        )}
                      </SettingRow>

                      <SettingRow
                        label={`公共加速 Tracker 清單（目前 ${settings.bt_extra_trackers.length} 條）`}
                        description="每行一條 announce 網址，可一鍵同步最新最佳節點清單。"
                        stacked
                      >
                        {(id, descId) => (
                          <div className="flex flex-col gap-2">
                            <div className="flex justify-end">
                              <button
                                type="button"
                                disabled={isRefreshingTrackers}
                                onClick={onRefreshTrackers}
                                className="tdm-btn-outline flex h-7 items-center gap-1.5 rounded-md px-3 text-[12px] font-medium disabled:opacity-45"
                              >
                                {isRefreshingTrackers ? (
                                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                ) : (
                                  <RefreshCw className="h-3.5 w-3.5" />
                                )}
                                {isRefreshingTrackers
                                  ? "更新中..."
                                  : "同步最新清單"}
                              </button>
                            </div>
                            <TextArea
                              id={id}
                              aria-describedby={descId}
                              mono
                              rows={5}
                              value={settings.bt_extra_trackers.join("\n")}
                              onChange={(raw) => {
                                const lines = raw
                                  .split(/\r?\n/)
                                  .map((l) => l.trim())
                                  .filter(Boolean);
                                onChange({ ...settings, bt_extra_trackers: lines });
                              }}
                            />
                          </div>
                        )}
                      </SettingRow>
                    </div>
                  )}
                </div>
              </SettingsGroup>
            </>
          )}

          {activeTab === "integration" && (
            <>
              <SettingsGroup title="本機 JSON-RPC 與瀏覽器安全配對">
                <SettingRow
                  label="啟用本機 JSON-RPC 服務"
                  description="僅監聽 127.0.0.1 並封鎖公開網頁跨來源存取，供 TDM-RS 瀏覽器擴充套件安全連線。"
                >
                  {(id, descId) => (
                    <ToggleSwitch
                      id={id}
                      ariaDescribedBy={descId}
                      checked={settings.rpc_enabled}
                      onToggle={() =>
                        onChange({
                          ...settings,
                          rpc_enabled: !settings.rpc_enabled,
                        })
                      }
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="RPC 監聽埠號"
                  description="預設 6800；修改後請在瀏覽器擴充套件彈窗同步填入相同埠號。"
                >
                  {(id, descId) => (
                    <NumberInput
                      id={id}
                      ariaDescribedBy={descId}
                      value={settings.rpc_port}
                      onChange={(next) =>
                        onChange({ ...settings, rpc_port: next ?? 6800 })
                      }
                      min={1024}
                      max={65535}
                      step={1}
                      defaultValue={6800}
                      widthClass="w-36"
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="RPC 安全驗證金鑰（必填）"
                  description="系統預設自動產生隨機金鑰並以 Windows DPAPI 加密保存。請複製此金鑰貼入瀏覽器擴充套件彈窗完成安全配對。"
                  stacked
                >
                  {(id, descId) => (
                    <div className="flex flex-wrap items-center gap-2">
                      <SecretInput
                        id={id}
                        aria-describedby={descId}
                        value={settings.rpc_secret}
                        onChange={(rpc_secret) =>
                          onChange({ ...settings, rpc_secret })
                        }
                        placeholder="自動產生 32 碼隨機金鑰"
                        className="min-w-[200px] flex-1"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          copyText(settings.rpc_secret, setSecretCopied)
                        }
                        className="tdm-btn-outline flex h-8 shrink-0 items-center gap-1.5 rounded-md px-3 text-[12px] font-medium"
                      >
                        {secretCopied ? (
                          <Check
                            className="h-3.5 w-3.5"
                            style={{ color: "var(--status-success)" }}
                          />
                        ) : (
                          <Copy className="h-3.5 w-3.5" />
                        )}
                        {secretCopied ? "已複製" : "複製金鑰"}
                      </button>
                      <button
                        type="button"
                        onClick={onRegenerateRpcSecret}
                        title="重新產生隨機金鑰並立即生效"
                        className="tdm-btn-outline flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12px] font-medium"
                      >
                        <KeyRound className="h-3.5 w-3.5" />
                        重設
                      </button>
                    </div>
                  )}
                </SettingRow>

                <SettingRow
                  label="RPC 端點網址"
                  description="內建支援瀏覽器全域下載接管、Instagram 批量抓取與 10 家大陸網盤直鏈推送。"
                  stacked
                >
                  {() => (
                    <div className="flex items-center gap-2">
                      <div
                        className="flex h-8 flex-1 items-center truncate rounded-md border px-3 font-mono text-[12px] select-text"
                        style={{
                          backgroundColor: "var(--bg-input)",
                          borderColor: "var(--border-strong)",
                          color: settings.rpc_enabled
                            ? "var(--fg-primary)"
                            : "var(--fg-muted)",
                        }}
                      >
                        {rpcEndpoint}
                      </div>
                      <button
                        type="button"
                        onClick={() => copyText(rpcEndpoint, setRpcCopied)}
                        className="tdm-btn-outline flex h-8 shrink-0 items-center gap-1.5 rounded-md px-3 text-[12px] font-medium"
                      >
                        {rpcCopied ? (
                          <Check
                            className="h-3.5 w-3.5"
                            style={{ color: "var(--status-success)" }}
                          />
                        ) : (
                          <Copy className="h-3.5 w-3.5" />
                        )}
                        {rpcCopied ? "已複製" : "複製端點"}
                      </button>
                    </div>
                  )}
                </SettingRow>
              </SettingsGroup>

              <SettingsGroup title="Instagram 憑證與外掛規則" last>
                <SettingRow
                  label="Instagram 登入憑證（選填）"
                  description="以 Windows DPAPI 加密本機儲存。可透過擴充套件自動同步，或手動貼入 sessionid=... 供桌面端直接抓取個人主頁。"
                  stacked
                >
                  {(id, descId) => (
                    <SecretInput
                      id={id}
                      aria-describedby={descId}
                      allowClear
                      value={settings.instagram_cookie}
                      onChange={(instagram_cookie) =>
                        onChange({ ...settings, instagram_cookie })
                      }
                      placeholder="由擴充套件自動同步，或貼上 sessionid=..."
                    />
                  )}
                </SettingRow>

                <SettingRow
                  label="外部 JS 解析規則目錄"
                  description="放入自訂 .js 腳本即可熱載入，無需重新編譯主程式。"
                >
                  {() => (
                    <button
                      type="button"
                      onClick={onOpenHotJsDir}
                      className="tdm-btn-outline h-8 rounded-md px-3 text-[12px] font-medium"
                    >
                      開啟資料夾
                    </button>
                  )}
                </SettingRow>

                <div>
                  <button
                    type="button"
                    aria-expanded={nmhOpen}
                    onClick={() => setNmhOpen((v) => !v)}
                    className="tdm-btn-ghost flex items-center gap-1.5 rounded-md px-2 py-1 text-[12px] font-medium"
                  >
                    {nmhOpen ? (
                      <ChevronDown className="h-3.5 w-3.5" />
                    ) : (
                      <ChevronRight className="h-3.5 w-3.5" />
                    )}
                    進階：未開啟主程式時自動喚醒（Native Messaging）
                  </button>

                  {nmhOpen && (
                    <div className="mt-4 pl-2">
                      <SettingRow
                        label="瀏覽器擴充套件 ID"
                        description="填入 chrome://extensions 顯示的 32 碼小寫 ID 後註冊，未開主程式也能冷啟動喚醒，並同時鎖定本機 RPC 來源。"
                        stacked
                      >
                        {(id, descId) => (
                          <div className="flex flex-wrap items-center gap-2">
                            <TextInput
                              id={id}
                              aria-describedby={descId}
                              mono
                              value={settings.extension_id}
                              onChange={(extension_id) =>
                                onChange({ ...settings, extension_id })
                              }
                              placeholder="32 碼擴充套件 ID（a-p）"
                              className="min-w-[220px] flex-1"
                            />
                            <button
                              type="button"
                              onClick={onRegisterNmh}
                              className="tdm-btn-outline h-8 shrink-0 rounded-md px-3 text-[12px] font-medium"
                            >
                              註冊 Chrome / Edge / Brave
                            </button>
                          </div>
                        )}
                      </SettingRow>
                    </div>
                  )}
                </div>
              </SettingsGroup>
            </>
          )}
        </div>
      </div>
    </main>
  );
});

function SettingsGroup({
  title,
  last = false,
  children,
}: {
  title: string;
  last?: boolean;
  children: React.ReactNode;
}) {
  return (
    <section
      className={last ? "pt-6 first:pt-0" : "border-b py-6 first:pt-0"}
      style={{ borderColor: "var(--border)" }}
    >
      <h2
        className="mb-4 text-[15px] font-semibold"
        style={{ color: "var(--fg-primary)" }}
      >
        {title}
      </h2>
      <div className="flex flex-col gap-5">{children}</div>
    </section>
  );
}

function SettingRow({
  label,
  description,
  stacked = false,
  children,
}: {
  label: string;
  description: string;
  stacked?: boolean;
  children: (controlId: string, descId: string) => React.ReactNode;
}) {
  const controlId = useId();
  const descId = useId();

  if (stacked) {
    return (
      <div className="flex flex-col gap-2">
        <div>
          <label
            htmlFor={controlId}
            className="block text-[13px] font-medium"
            style={{ color: "var(--fg-primary)" }}
          >
            {label}
          </label>
          <div
            id={descId}
            className="mt-0.5 text-[12px]"
            style={{ color: "var(--fg-muted)" }}
          >
            {description}
          </div>
        </div>
        {children(controlId, descId)}
      </div>
    );
  }

  return (
    <div className="flex items-center justify-between gap-6">
      <div className="min-w-0">
        <label
          htmlFor={controlId}
          className="block text-[13px] font-medium"
          style={{ color: "var(--fg-primary)" }}
        >
          {label}
        </label>
        <div
          id={descId}
          className="mt-0.5 text-[12px]"
          style={{ color: "var(--fg-muted)" }}
        >
          {description}
        </div>
      </div>
      <div className="shrink-0">{children(controlId, descId)}</div>
    </div>
  );
}
