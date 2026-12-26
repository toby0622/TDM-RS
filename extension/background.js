const HOST_NAME = "com.tdmfast.host";
const EXT_SETTINGS_KEY = "tdm_ext_settings";
const LAST_TAKEOVER_KEY = "tdm_last_takeover";
const MAX_PENDING_REQUESTS = 600;
const MAX_STREAMS_PER_TAB = 60;
const MAX_RPC_BATCH_ITEMS = 200;
const MIN_BINARY_SIZE_BYTES = 2 * 1024 * 1024;

const DEFAULT_INTERCEPT_EXTENSIONS = [
  "zip", "7z", "rar", "tar", "gz", "tgz", "xz", "bz2", "zst",
  "exe", "msi", "msix", "iso", "img", "dmg", "pkg", "deb", "rpm", "apk", "appimage",
  "mp4", "mkv", "webm", "mov", "avi", "flv", "m4v",
  "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus",
  "pdf", "epub", "safetensors", "gguf", "onnx", "pt", "ckpt", "bin", "torrent",
];

const DEFAULT_EXT_SETTINGS = {
  rpcPort: 6800,
  rpcSecret: "",
  interceptDownloads: true,
  minInterceptSizeMB: 1,
  interceptExtensions: DEFAULT_INTERCEPT_EXTENSIONS,
  excludedDomains: [],
};

const NON_DOWNLOADABLE_MIMES = new Set([
  "text/html",
  "application/xhtml+xml",
  "text/plain",
  "text/css",
  "text/javascript",
  "application/javascript",
  "application/json",
  "image/svg+xml",
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/avif",
]);

const CLOUD_DRIVE_CDN_SUFFIXES = [
  "baidupcs.com",
  "pcs.baidu.com",
  "aliyundrive.net",
  "alicloudccp.com",
  "aliyundrive.cloud",
  "dl-pc.quark.cn",
  "pds.quark.cn",
  "uc.cn",
  "cjjd19.com",
  "123pan.com",
  "123pan.cn",
  "ctyunxs.cn",
  "cmecloud.cn",
  "vip-lixian.xunlei.com",
  "guangyacdn.com",
  "woozooo.com",
];

let cachedSettings = null;
const tabWriteQueues = new Map();
const tabLastOriginPath = new Map();
const handledDownloadIds = new Set();

function normalizeSettings(raw) {
  const src = raw && typeof raw === "object" ? raw : {};
  const portNum = Number.parseInt(String(src.rpcPort ?? DEFAULT_EXT_SETTINGS.rpcPort), 10);
  const rpcPort =
    Number.isFinite(portNum) && portNum >= 1024 && portNum <= 65535
      ? portNum
      : DEFAULT_EXT_SETTINGS.rpcPort;

  const rpcSecret =
    typeof src.rpcSecret === "string" ? src.rpcSecret.trim() : "";

  const interceptDownloads =
    typeof src.interceptDownloads === "boolean"
      ? src.interceptDownloads
      : DEFAULT_EXT_SETTINGS.interceptDownloads;

  const minMbNum = Number(src.minInterceptSizeMB ?? DEFAULT_EXT_SETTINGS.minInterceptSizeMB);
  const minInterceptSizeMB =
    Number.isFinite(minMbNum) && minMbNum >= 0
      ? Math.min(10240, Math.round(minMbNum * 10) / 10)
      : DEFAULT_EXT_SETTINGS.minInterceptSizeMB;

  const rawExts = Array.isArray(src.interceptExtensions)
    ? src.interceptExtensions
    : typeof src.interceptExtensions === "string"
      ? src.interceptExtensions.split(/[\s,;]+/)
      : DEFAULT_INTERCEPT_EXTENSIONS;
  const interceptExtensions = Array.from(
    new Set(
      rawExts
        .map((e) => String(e || "").trim().replace(/^\.+/, "").toLowerCase())
        .filter((e) => e && /^[a-z0-9]{1,16}$/.test(e))
    )
  );

  const rawDomains = Array.isArray(src.excludedDomains)
    ? src.excludedDomains
    : typeof src.excludedDomains === "string"
      ? src.excludedDomains.split(/[\s,;]+/)
      : [];
  const excludedDomains = Array.from(
    new Set(
      rawDomains
        .map((d) =>
          String(d || "")
            .trim()
            .replace(/^https?:\/\//i, "")
            .replace(/\/.*$/, "")
            .replace(/^\.+/, "")
            .toLowerCase()
        )
        .filter(Boolean)
    )
  );

  return {
    rpcPort,
    rpcSecret,
    interceptDownloads,
    minInterceptSizeMB,
    interceptExtensions:
      interceptExtensions.length > 0
        ? interceptExtensions
        : DEFAULT_INTERCEPT_EXTENSIONS,
    excludedDomains,
  };
}

async function getExtSettings() {
  if (cachedSettings) return cachedSettings;
  const stored = await chrome.storage.local.get(EXT_SETTINGS_KEY);
  cachedSettings = normalizeSettings(stored[EXT_SETTINGS_KEY]);
  return cachedSettings;
}

async function saveExtSettings(partial) {
  const current = await getExtSettings();
  const next = normalizeSettings({ ...current, ...(partial || {}) });
  cachedSettings = next;
  await chrome.storage.local.set({ [EXT_SETTINGS_KEY]: next });
  return next;
}

chrome.storage.onChanged.addListener((changes, areaName) => {
  if (areaName === "local" && changes[EXT_SETTINGS_KEY]) {
    cachedSettings = normalizeSettings(changes[EXT_SETTINGS_KEY].newValue);
  }
});

function isCloudDriveCdn(urlStr) {
  try {
    const parsed = new URL(urlStr);
    const host = parsed.hostname.toLowerCase();
    return CLOUD_DRIVE_CDN_SUFFIXES.some(
      (suffix) => host === suffix || host.endsWith(`.${suffix}`)
    );
  } catch (_) {
    return false;
  }
}

function inferCloudQueryFilename(urlStr) {
  try {
    const parsed = new URL(urlStr);
    for (const key of ["fin", "filename", "fn", "name"]) {
      const val = parsed.searchParams.get(key);
      if (val && val.trim()) return val.trim();
    }
    const rcd = parsed.searchParams.get("response-content-disposition");
    if (rcd) {
      const parsedName = parseDispositionFilename(rcd);
      if (parsedName) return parsedName;
    }
  } catch (_) {}
  return null;
}

// Transient per-request header cache (short-lived between onBeforeSendHeaders and onHeadersReceived).
const requestHeaderCache = new Map();

function rememberHeaders(requestId, headersArray) {
  if (requestHeaderCache.size >= MAX_PENDING_REQUESTS) {
    const oldestKey = requestHeaderCache.keys().next().value;
    requestHeaderCache.delete(oldestKey);
  }
  const map = {};
  for (const h of headersArray || []) {
    const k = h.name.toLowerCase();
    if (
      k === "cookie" ||
      k === "referer" ||
      k === "user-agent" ||
      k === "origin" ||
      k === "authorization"
    ) {
      if (h.value) map[k] = h.value;
    }
  }
  requestHeaderCache.set(requestId, map);
}

function getHeader(headers, name) {
  const lower = name.toLowerCase();
  for (const h of headers || []) {
    if (h.name.toLowerCase() === lower) return h.value || "";
  }
  return "";
}

function parseDispositionFilename(disposition) {
  if (!disposition) return null;
  const utf8Match = /filename\*\s*=\s*UTF-8''([^;]+)/i.exec(disposition);
  if (utf8Match) {
    try {
      return decodeURIComponent(utf8Match[1].trim().replace(/^["']|["']$/g, ""));
    } catch (_) {}
  }
  const basicMatch = /filename\s*=\s*("?)([^";]+)\1/i.exec(disposition);
  return basicMatch ? basicMatch[2].trim() : null;
}

function isMseChunkRequest(urlStr, lowerPath, disposition) {
  if (disposition.toLowerCase().includes("attachment")) return false;
  if (
    lowerPath.endsWith(".ts") ||
    lowerPath.endsWith(".m4s") ||
    lowerPath.endsWith(".cmfv") ||
    lowerPath.endsWith(".cmfa")
  ) {
    return true;
  }
  try {
    const parsed = new URL(urlStr);
    const hasRangeParam =
      parsed.searchParams.has("range") ||
      parsed.searchParams.has("sq") ||
      parsed.searchParams.has("bytestart");
    if (
      hasRangeParam &&
      (lowerPath.includes("/videoplayback") ||
        lowerPath.endsWith(".m4v") ||
        lowerPath.endsWith(".m4a") ||
        lowerPath.endsWith(".mp4") ||
        lowerPath.endsWith(".webm"))
    ) {
      return true;
    }
  } catch (_) {}
  return false;
}

function classifyResponse(details) {
  const url = details.url || "";
  if (!url.startsWith("http://") && !url.startsWith("https://")) return null;

  const lowerUrl = url.split("?")[0].toLowerCase();
  const contentType = getHeader(details.responseHeaders, "content-type")
    .split(";")[0]
    .trim()
    .toLowerCase();
  const disposition = getHeader(details.responseHeaders, "content-disposition");
  const lenRaw = getHeader(details.responseHeaders, "content-length");
  const sizeHint = lenRaw ? Number.parseInt(lenRaw, 10) : null;

  // Skip raw HLS/DASH/MSE range chunk segments so they don't flood the sniffer list.
  if (isMseChunkRequest(url, lowerUrl, disposition)) {
    return null;
  }

  const cloudCdn = isCloudDriveCdn(url);
  let kind = null;
  if (
    lowerUrl.endsWith(".m3u8") ||
    contentType === "application/vnd.apple.mpegurl" ||
    contentType === "application/x-mpegurl"
  ) {
    kind = "HLS";
  } else if (lowerUrl.endsWith(".mpd") || contentType === "application/dash+xml") {
    kind = "DASH";
  } else if (
    cloudCdn &&
    (disposition.toLowerCase().includes("attachment") ||
      contentType === "application/octet-stream" ||
      contentType.startsWith("video/") ||
      contentType.startsWith("audio/") ||
      (Number.isFinite(sizeHint) && sizeHint >= 256 * 1024))
  ) {
    kind = "CLOUD";
  } else if (contentType.startsWith("video/") || contentType.startsWith("audio/")) {
    // Ignore tiny media probe fragments under 64 KiB unless streaming manifest.
    if (Number.isFinite(sizeHint) && sizeHint > 0 && sizeHint < 65536) {
      return null;
    }
    kind = contentType.startsWith("audio/") ? "AUDIO" : "VIDEO";
  } else if (
    disposition.toLowerCase().includes("attachment") ||
    (Number.isFinite(sizeHint) &&
      sizeHint >= MIN_BINARY_SIZE_BYTES &&
      (contentType === "application/octet-stream" ||
        contentType === "application/zip" ||
        contentType === "application/x-msdownload" ||
        contentType === "application/pdf"))
  ) {
    kind = "FILE";
  }

  if (!kind) return null;

  return {
    kind,
    mimeType: contentType || null,
    sizeHint: Number.isFinite(sizeHint) && sizeHint > 0 ? sizeHint : null,
    suggestedFilename:
      parseDispositionFilename(disposition) ||
      (cloudCdn ? inferCloudQueryFilename(url) : null),
  };
}

function tabStorageKey(tabId) {
  return `streams_tab_${tabId}`;
}

function enqueueTabWrite(tabId, fn) {
  const prev = tabWriteQueues.get(tabId) || Promise.resolve();
  const next = prev
    .catch(() => {})
    .then(fn)
    .finally(() => {
      if (tabWriteQueues.get(tabId) === next) {
        tabWriteQueues.delete(tabId);
      }
    });
  tabWriteQueues.set(tabId, next);
  return next;
}

function appendStreamToTab(tabId, item) {
  if (tabId < 0) return Promise.resolve();
  return enqueueTabWrite(tabId, async () => {
    const key = tabStorageKey(tabId);
    const existing = (await chrome.storage.session.get(key))[key] || [];

    // Deduplicate by URL, keeping the newest headers.
    const filtered = existing.filter((entry) => entry.url !== item.url);
    filtered.unshift(item);
    if (filtered.length > MAX_STREAMS_PER_TAB) {
      filtered.length = MAX_STREAMS_PER_TAB;
    }

    await chrome.storage.session.set({ [key]: filtered });
    try {
      await chrome.action.setBadgeBackgroundColor({ tabId, color: "#0ea5e9" });
      await chrome.action.setBadgeText({ tabId, text: String(filtered.length) });
    } catch (_) {}
  });
}

function clearTabStreams(tabId) {
  if (tabId < 0) return Promise.resolve();
  return enqueueTabWrite(tabId, async () => {
    await chrome.storage.session.remove(tabStorageKey(tabId));
    try {
      await chrome.action.setBadgeText({ tabId, text: "" });
    } catch (_) {}
  });
}

chrome.webRequest.onBeforeSendHeaders.addListener(
  (details) => {
    if (details.tabId >= 0) {
      rememberHeaders(details.requestId, details.requestHeaders);
    }
  },
  { urls: ["<all_urls>"] },
  ["requestHeaders", "extraHeaders"]
);

chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    const headers = requestHeaderCache.get(details.requestId) || {};
    requestHeaderCache.delete(details.requestId);

    if (details.tabId < 0) return;
    if (details.statusCode < 200 || details.statusCode >= 300) return;

    const match = classifyResponse(details);
    if (!match) return;

    chrome.tabs.get(details.tabId, (tab) => {
      const pageTitle = chrome.runtime.lastError ? null : tab?.title || null;
      const item = {
        url: details.url,
        kind: match.kind,
        mime_type: match.mimeType,
        size_hint: match.sizeHint,
        suggested_filename: match.suggestedFilename,
        page_title: pageTitle,
        headers,
        captured_at: Date.now(),
      };
      void appendStreamToTab(details.tabId, item);
    });
  },
  { urls: ["<all_urls>"] },
  ["responseHeaders", "extraHeaders"]
);

chrome.webRequest.onErrorOccurred.addListener(
  (details) => {
    requestHeaderCache.delete(details.requestId);
  },
  { urls: ["<all_urls>"] }
);

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (!changeInfo.url) return;
  try {
    const parsed = new URL(changeInfo.url);
    const sig = `${parsed.origin}${parsed.pathname}`;
    const prev = tabLastOriginPath.get(tabId);
    tabLastOriginPath.set(tabId, sig);
    if (prev && prev !== sig) {
      void clearTabStreams(tabId);
    }
  } catch (_) {}
});

chrome.tabs.onRemoved.addListener((tabId) => {
  tabLastOriginPath.delete(tabId);
  void clearTabStreams(tabId);
});

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "tdm-fast-download",
      title: "使用 TDM-RS 下載",
      contexts: ["link", "video", "audio", "page"],
    });
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "tdm-fast-download") return;
  const targetUrl = info.linkUrl || info.srcUrl || info.pageUrl || tab?.url;
  if (!targetUrl) return;
  if (!targetUrl.startsWith("http://") && !targetUrl.startsWith("https://")) return;

  const headers = {};
  if (tab?.url) headers.referer = tab.url;
  // Strictly scope cookies to the target download URL (never leak cross-origin tab/referrer cookies).
  const cookieHeader = await collectCookiesHeader(
    [targetUrl],
    tab?.cookieStoreId
  );
  if (cookieHeader) headers.Cookie = cookieHeader;

  const nmhRes = await sendViaNativeHost({
    type: "enqueue_url",
    url: targetUrl,
    headers,
    suggested_filename: null,
    page_title: tab?.title || null,
    mime_type: null,
    auto_start: false,
  });

  if (!nmhRes.ok) {
    try {
      await sendViaLocalRpc({
        url: targetUrl,
        filename: null,
        headers,
      });
    } catch (_) {}
  }
});

async function collectCookiesHeader(urls, storeId) {
  if (!chrome.cookies?.getAll) return "";
  const seen = new Map();
  let wantsInstagramDomain = false;

  for (const raw of urls || []) {
    if (!raw || (!raw.startsWith("http://") && !raw.startsWith("https://"))) {
      continue;
    }
    try {
      const host = new URL(raw).hostname.toLowerCase();
      if (host === "instagram.com" || host.endsWith(".instagram.com")) {
        wantsInstagramDomain = true;
      }
      const query = storeId ? { url: raw, storeId } : { url: raw };
      const list = await chrome.cookies.getAll(query);
      for (const c of list || []) {
        if (c.name && c.value != null && !seen.has(c.name)) {
          seen.set(c.name, c.value);
        }
      }
    } catch (_) {}
  }

  if (wantsInstagramDomain) {
    try {
      const domainQuery = storeId
        ? { domain: "instagram.com", storeId }
        : { domain: "instagram.com" };
      const igCookies = await chrome.cookies.getAll(domainQuery);
      for (const c of igCookies || []) {
        if (c.name && c.value != null && !seen.has(c.name)) {
          seen.set(c.name, c.value);
        }
      }
    } catch (_) {}
  }

  return Array.from(seen.entries())
    .map(([k, v]) => `${k}=${v}`)
    .join("; ");
}

function buildAria2Options({ filename, subDir, split, headers }) {
  const opts = {};
  if (filename) opts.out = filename;
  if (subDir) opts.dir = subDir;
  if (split) opts.split = String(split);

  const extraHeaders = [];
  for (const [k, v] of Object.entries(headers || {})) {
    if (!v) continue;
    const lower = k.toLowerCase();
    if (lower === "user-agent") {
      opts["user-agent"] = v;
    } else if (lower === "referer") {
      opts.referer = v;
    } else {
      extraHeaders.push(`${k}: ${v}`);
    }
  }
  if (extraHeaders.length > 0) {
    opts.header = extraHeaders;
  }
  return opts;
}

function withRpcToken(params, secret) {
  const list = Array.isArray(params) ? [...params] : [];
  if (secret) {
    list.unshift(`token:${secret}`);
  }
  return list;
}

async function callLocalRpc(method, params = [], { timeoutMs = 8000 } = {}) {
  const settings = await getExtSettings();
  const endpoint = `http://127.0.0.1:${settings.rpcPort}/jsonrpc`;
  const secret = settings.rpcSecret;

  let finalParams;
  if (method === "system.multicall") {
    const rawCalls = Array.isArray(params[0]) ? params[0] : [];
    const authedCalls = rawCalls.map((call) => ({
      ...call,
      params: withRpcToken(call.params || [], secret),
    }));
    finalParams = [authedCalls];
  } else {
    finalParams = withRpcToken(params, secret);
  }

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);

  let resp;
  try {
    resp = await fetch(endpoint, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      signal: controller.signal,
      body: JSON.stringify({
        id: `tdm-ext-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        jsonrpc: "2.0",
        method,
        params: finalParams,
      }),
    });
  } catch (err) {
    clearTimeout(timer);
    if (err?.name === "AbortError") {
      throw new Error(`本機 RPC 連線逾時 (127.0.0.1:${settings.rpcPort})`);
    }
    throw new Error(
      `無法連線至 TDM-RS 本機服務 (127.0.0.1:${settings.rpcPort})`
    );
  } finally {
    clearTimeout(timer);
  }

  let json = null;
  try {
    json = await resp.json();
  } catch (_) {}

  if (resp.status === 403) {
    const err = new Error(
      "TDM-RS 拒絕擴充套件連線（請確認 TDM-RS 設定中的擴充套件 ID）"
    );
    err.code = 403;
    throw err;
  }

  if (!resp.ok && !json?.error) {
    throw new Error(`RPC HTTP ${resp.status}`);
  }

  if (json?.error) {
    const rawMsg = String(json.error.message || "RPC rejected request");
    const isAuthErr =
      rawMsg.toLowerCase().includes("unauthorized") ||
      rawMsg.toLowerCase().includes("rpc secret");
    const err = new Error(
      isAuthErr
        ? "RPC 安全金鑰未配對或無效：請點右上角「設定」貼上 TDM-RS 金鑰"
        : rawMsg
    );
    err.code = json.error.code;
    err.authRequired = isAuthErr;
    throw err;
  }

  return {
    result: json?.result,
    port: settings.rpcPort,
  };
}

async function sendViaLocalRpc({ url, filename, subDir, split, headers }) {
  const opts = buildAria2Options({ filename, subDir, split, headers });
  const { result } = await callLocalRpc("aria2.addUri", [[url], opts]);
  if (result) {
    return { ok: true, gid: result, transport: "rpc" };
  }
  throw new Error("RPC rejected request");
}

async function sendBatchViaLocalRpc(items, subDir = null) {
  let okCount = 0;
  let lastError = null;

  for (let start = 0; start < items.length; start += MAX_RPC_BATCH_ITEMS) {
    const chunk = items.slice(start, start + MAX_RPC_BATCH_ITEMS);
    const calls = chunk.map((item) => ({
      methodName: "aria2.addUri",
      params: [
        [item.url],
        buildAria2Options({
          filename: item.filename || null,
          subDir: item.subDir ?? subDir ?? null,
          split: item.split || 4,
          headers: item.headers || {},
        }),
      ],
    }));

    const { result } = await callLocalRpc("system.multicall", [calls], {
      timeoutMs: 12000,
    });
    if (Array.isArray(result)) {
      for (const entry of result) {
        if (Array.isArray(entry)) {
          okCount += 1;
        } else if (entry?.message) {
          lastError = entry.message;
        }
      }
    }
  }

  if (okCount > 0) {
    return { ok: true, count: okCount, transport: "rpc" };
  }
  throw new Error(lastError || "RPC batch rejected");
}

function sendViaNativeHost(payload) {
  return new Promise((resolve) => {
    chrome.runtime.sendNativeMessage(HOST_NAME, payload, (response) => {
      if (chrome.runtime.lastError) {
        resolve({ ok: false, error: chrome.runtime.lastError.message });
      } else if (response?.type === "error") {
        resolve({
          ok: false,
          response,
          error: response.message || "TDM-RS rejected native message",
          transport: "nmh",
        });
      } else {
        resolve({ ok: true, response, transport: "nmh" });
      }
    });
  });
}

// ---- Phase 3: Browser Download Takeover (`chrome.downloads`) ----

function extractExtension(filename, urlStr) {
  const tryName = (name) => {
    if (!name) return "";
    const base = name.split(/[\\/]/).pop() || "";
    const dot = base.lastIndexOf(".");
    if (dot <= 0 || dot >= base.length - 1) return "";
    const ext = base.slice(dot + 1).toLowerCase();
    return /^[a-z0-9]{1,16}$/.test(ext) ? ext : "";
  };

  const fromName = tryName(filename);
  if (fromName) return fromName;

  try {
    const parsed = new URL(urlStr);
    return tryName(parsed.pathname);
  } catch (_) {
    return "";
  }
}

function hostMatchesExcluded(rawUrl, excludedDomains) {
  if (!rawUrl || !excludedDomains?.length) return false;
  try {
    const host = new URL(rawUrl).hostname.toLowerCase();
    return excludedDomains.some(
      (domain) => host === domain || host.endsWith(`.${domain}`)
    );
  } catch (_) {
    return false;
  }
}

function shouldInterceptDownload(item, settings) {
  if (!settings.interceptDownloads) return false;
  if (!item || item.byExtensionId) return false;
  if (item.state && item.state !== "in_progress") return false;

  const url = item.finalUrl || item.url || "";
  if (!url.startsWith("http://") && !url.startsWith("https://")) return false;

  if (
    hostMatchesExcluded(url, settings.excludedDomains) ||
    hostMatchesExcluded(item.referrer, settings.excludedDomains)
  ) {
    return false;
  }

  const ext = extractExtension(item.filename, url);
  const extAllowed = Boolean(ext && settings.interceptExtensions.includes(ext));

  // Always allow .torrent takeover when torrent is in extension list (typically < 1 MB)
  if (ext === "torrent" && extAllowed) {
    return true;
  }

  const mime = String(item.mime || "")
    .split(";")[0]
    .trim()
    .toLowerCase();
  const minBytes = Math.max(0, settings.minInterceptSizeMB) * 1024 * 1024;
  const knownSize = Number.isFinite(item.fileSize) && item.fileSize > 0;

  if (knownSize) {
    if (item.fileSize < minBytes) return false;
    if (extAllowed) return true;
    return !NON_DOWNLOADABLE_MIMES.has(mime);
  }

  // Unknown Content-Length: only intercept recognized downloadable file extensions
  return extAllowed;
}

async function checkTdmReachableFast() {
  try {
    await callLocalRpc("aria2.getVersion", [], { timeoutMs: 850 });
    return { reachable: true, transport: "rpc" };
  } catch (_) {}

  const nmh = await sendViaNativeHost({ type: "ping" });
  if (nmh.ok && nmh.response?.type === "pong") {
    return { reachable: true, transport: "nmh" };
  }
  return { reachable: false, transport: null };
}

if (chrome.downloads?.onDeterminingFilename) {
  chrome.downloads.onDeterminingFilename.addListener((item, suggest) => {
    if (!item || handledDownloadIds.has(item.id)) {
      suggest();
      return false;
    }

    let settled = false;
    const finishNative = () => {
      if (settled) return;
      settled = true;
      try {
        suggest();
      } catch (_) {}
    };

    (async () => {
      try {
        const settings = await getExtSettings();
        if (!shouldInterceptDownload(item, settings)) {
          finishNative();
          return;
        }

        // Preflight check: NEVER swallow a download if TDM-RS isn't running or paired.
        const probe = await checkTdmReachableFast();
        if (!probe.reachable) {
          finishNative();
          return;
        }

        const downloadUrl = item.finalUrl || item.url;
        const baseFilename =
          (item.filename || "").split(/[\\/]/).pop()?.trim() || null;

        const headers = {
          "User-Agent": navigator.userAgent,
        };
        if (
          item.referrer &&
          (item.referrer.startsWith("http://") ||
            item.referrer.startsWith("https://"))
        ) {
          headers.Referer = item.referrer;
        }
        // Strictly scope cookies to downloadUrl only (prevents cross-origin referrer cookie exfiltration;
        // formally proven in `TdmFormal.Security.cross_origin_referrer_cookie_blocked`).
        const cookieHeader = await collectCookiesHeader([downloadUrl]);
        if (cookieHeader) {
          headers.Cookie = cookieHeader;
        }

        let handedOff = false;
        if (probe.transport === "rpc") {
          try {
            const rpcRes = await sendViaLocalRpc({
              url: downloadUrl,
              filename: baseFilename,
              headers,
            });
            handedOff = Boolean(rpcRes?.ok);
          } catch (_) {}
        }

        if (!handedOff) {
          const nmhRes = await sendViaNativeHost({
            type: "enqueue_url",
            url: downloadUrl,
            headers,
            suggested_filename: baseFilename,
            page_title: baseFilename,
            mime_type: item.mime || null,
            auto_start: true,
          });
          handedOff = Boolean(nmhRes?.ok);
        }

        if (!handedOff) {
          finishNative();
          return;
        }

        handledDownloadIds.add(item.id);
        if (handledDownloadIds.size > 200) {
          const firstId = handledDownloadIds.values().next().value;
          handledDownloadIds.delete(firstId);
        }

        try {
          await chrome.downloads.cancel(item.id);
        } catch (_) {}
        try {
          await chrome.downloads.erase({ id: item.id });
        } catch (_) {}

        await chrome.storage.session.set({
          [LAST_TAKEOVER_KEY]: {
            filename: baseFilename || downloadUrl,
            url: downloadUrl,
            at: Date.now(),
          },
        });
      } catch (_) {
        // Any unexpected error falls back safely to Chrome's native download.
      } finally {
        finishNative();
      }
    })();

    return true;
  });
}

// ---- Runtime Message Handlers ----

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg?.action === "get_ext_settings") {
    (async () => {
      const settings = await getExtSettings();
      const sessionData = await chrome.storage.session.get(LAST_TAKEOVER_KEY);
      sendResponse({
        ok: true,
        settings,
        lastTakeover: sessionData[LAST_TAKEOVER_KEY] || null,
      });
    })();
    return true;
  }

  if (msg?.action === "save_ext_settings") {
    (async () => {
      const settings = await saveExtSettings(msg.payload || {});
      sendResponse({ ok: true, settings });
    })();
    return true;
  }

  if (msg?.action === "get_tab_streams") {
    const key = tabStorageKey(msg.tabId);
    chrome.storage.session.get(key).then((res) => {
      sendResponse({ streams: res[key] || [] });
    });
    return true;
  }

  if (msg?.action === "clear_tab_streams") {
    clearTabStreams(msg.tabId).then(() => {
      sendResponse({ ok: true });
    });
    return true;
  }

  if (msg?.action === "send_cloud_download") {
    (async () => {
      const payload = msg.payload || {};
      const headers = { ...(payload.headers || {}) };
      const hasCookie = Object.keys(headers).some(
        (k) => k.toLowerCase() === "cookie"
      );
      if (!hasCookie) {
        const cookieUrls = [
          payload.url,
          ...(Array.isArray(payload.cookieUrls) ? payload.cookieUrls : []),
        ];
        const cookieHeader = await collectCookiesHeader(
          cookieUrls,
          sender?.tab?.cookieStoreId
        );
        if (cookieHeader) {
          headers.Cookie = cookieHeader;
        }
      }

      try {
        const rpcRes = await sendViaLocalRpc({
          url: payload.url,
          filename: payload.filename || null,
          subDir: payload.subDir || null,
          headers,
        });
        sendResponse(rpcRes);
        return;
      } catch (rpcErr) {
        const nmhRes = await sendViaNativeHost({
          type: "enqueue_url",
          url: payload.url,
          headers,
          suggested_filename: payload.filename || null,
          page_title: payload.pageTitle || payload.filename || null,
          mime_type: null,
          auto_start: true,
        });
        if (nmhRes.ok) {
          sendResponse(nmhRes);
        } else {
          sendResponse({
            ok: false,
            authRequired: Boolean(rpcErr?.authRequired),
            error: rpcErr?.message || nmhRes.error || "無法連線至 TDM-RS",
          });
        }
      }
    })();
    return true;
  }

  if (msg?.action === "ping_tdm") {
    (async () => {
      let rpcAuthRequired = false;
      let rpcError = null;
      try {
        const { result, port } = await callLocalRpc("aria2.getVersion", [], {
          timeoutMs: 1200,
        });
        if (result) {
          sendResponse({
            ok: true,
            mode: `本機 RPC :${port}`,
            port,
            rpcOk: true,
          });
          return;
        }
      } catch (err) {
        rpcAuthRequired = Boolean(err?.authRequired);
        rpcError = err?.message || null;
      }

      const nmh = await sendViaNativeHost({ type: "ping" });
      if (nmh.ok && nmh.response?.type === "pong") {
        sendResponse({
          ok: true,
          mode: rpcAuthRequired
            ? "Native Host（建議配對 RPC 金鑰）"
            : "Native Host",
          version: nmh.response.version,
          rpcOk: false,
          rpcAuthRequired,
        });
        return;
      }

      sendResponse({
        ok: false,
        authRequired: rpcAuthRequired,
        error: rpcAuthRequired
          ? rpcError
          : nmh.error || rpcError || "請確認 TDM-RS 桌面主程式已啟動",
      });
    })();
    return true;
  }

  if (msg?.action === "get_tdm_download_info") {
    (async () => {
      try {
        const { result } = await callLocalRpc("tdm.getDownloadInfo", [], {
          timeoutMs: 2500,
        });
        if (result) {
          sendResponse({ ok: true, ...result });
          return;
        }
      } catch (err) {
        sendResponse({
          ok: false,
          authRequired: Boolean(err?.authRequired),
          error: err?.message,
        });
        return;
      }
      sendResponse({ ok: false });
    })();
    return true;
  }

  if (msg?.action === "open_tdm_folder") {
    (async () => {
      try {
        const { result } = await callLocalRpc("tdm.openFolder", [
          { subDir: msg.payload?.subDir || null },
        ]);
        sendResponse({ ok: Boolean(result), result: result || null });
      } catch (err) {
        sendResponse({
          ok: false,
          authRequired: Boolean(err?.authRequired),
          error: err?.message || "開啟資料夾失敗",
        });
      }
    })();
    return true;
  }

  if (msg?.action === "ensure_ig_main_hook") {
    (async () => {
      const tabId = msg.payload?.tabId ?? sender?.tab?.id;
      if (tabId == null) {
        sendResponse({ ok: false });
        return;
      }
      try {
        await chrome.scripting.executeScript({
          target: { tabId },
          files: ["instagram_page_hook.js"],
          world: "MAIN",
        });
        sendResponse({ ok: true });
      } catch (err) {
        sendResponse({ ok: false, error: err?.message || "inject failed" });
      }
    })();
    return true;
  }

  if (msg?.action === "begin_ig_job") {
    (async () => {
      try {
        const { result } = await callLocalRpc("tdm.beginInstagramJob", [
          msg.payload || {},
        ]);
        if (result) {
          sendResponse({ ok: true, status: result });
          return;
        }
        sendResponse({ ok: false, error: "TDM-RS 無法建立下載工作" });
      } catch (err) {
        if (err?.code === -32601) {
          sendResponse({
            ok: true,
            status: {
              running: true,
              username: msg.payload?.username || "instagram",
              pages_fetched: 0,
              posts_discovered: 0,
              total_posts: msg.payload?.total_posts ?? null,
              files_enqueued: 0,
              output_dir: "",
            },
          });
          return;
        }
        sendResponse({
          ok: false,
          authRequired: Boolean(err?.authRequired),
          error: err?.message || "請先啟動 TDM-RS 桌面主程式",
        });
      }
    })();
    return true;
  }

  if (msg?.action === "push_ig_batch") {
    (async () => {
      const payload = { ...(msg.payload || {}) };
      const files = Array.isArray(payload.files) ? [...payload.files] : [];
      const storeId = sender?.tab?.cookieStoreId;

      if (files.length > 0) {
        const igCookie = await collectCookiesHeader(
          ["https://www.instagram.com/"],
          storeId
        );
        if (igCookie) {
          // Rust `push_instagram_batch` syncs this cookie into settings and strips it from CDN downloads.
          files[0] = {
            ...files[0],
            headers: { ...(files[0].headers || {}), Cookie: igCookie },
          };
        }
      }
      payload.files = files;

      try {
        const { result } = await callLocalRpc(
          "tdm.pushInstagramBatch",
          [payload],
          { timeoutMs: 12000 }
        );
        if (result) {
          sendResponse({
            ok: true,
            status: result.status,
            cancelled: Boolean(result.cancelled),
          });
          return;
        }
        sendResponse({ ok: false, error: "批次寫入失敗" });
      } catch (rpcErr) {
        if (rpcErr?.code === -32601) {
          if (files.length > 0) {
            try {
              await sendBatchViaLocalRpc(
                files.map((f) => ({
                  url: f.url,
                  filename: f.filename || null,
                  headers: f.headers || {},
                })),
                payload.username || null
              );
            } catch (_) {}
          }
          sendResponse({
            ok: true,
            status: {
              running: true,
              username: payload.username || "instagram",
              pages_fetched: payload.pages_fetched || 0,
              posts_discovered: payload.posts_discovered || 0,
              total_posts: payload.total_posts ?? null,
              files_enqueued: files.length,
            },
            cancelled: false,
          });
          return;
        }

        if (files.length > 0 && !rpcErr?.authRequired) {
          const nmhRes = await sendViaNativeHost({
            type: "enqueue_batch",
            auto_start: true,
            items: files.map((f) => ({
              url: f.url,
              headers: f.headers || {},
              suggested_filename: f.filename || null,
              page_title: f.filename || null,
              mime_type: null,
              size_hint: null,
              sub_dir: payload.username || null,
            })),
          });
          if (nmhRes.ok) {
            sendResponse({ ok: true, cancelled: false });
            return;
          }
        }

        sendResponse({
          ok: false,
          authRequired: Boolean(rpcErr?.authRequired),
          error: rpcErr?.message || "無法連線至 TDM-RS",
        });
      }
    })();
    return true;
  }

  if (msg?.action === "finish_ig_job") {
    (async () => {
      try {
        const { result } = await callLocalRpc("tdm.finishInstagramJob", [
          msg.payload || {},
        ]);
        sendResponse({ ok: Boolean(result), status: result || null });
      } catch (err) {
        sendResponse({ ok: false, error: err?.message || "結束通知失敗" });
      }
    })();
    return true;
  }

  if (msg?.action === "trigger_tab_ig_crawl") {
    (async () => {
      const payload = msg.payload || {};
      const tabId = payload.tabId;
      const filter = payload.filter || "all";

      if (tabId != null) {
        const pingTab = () =>
          new Promise((resolve) => {
            chrome.tabs.sendMessage(tabId, { action: "ping_ig_cs" }, (res) => {
              if (chrome.runtime.lastError || !res?.ok) resolve(false);
              else resolve(true);
            });
          });

        let csReady = await pingTab();
        if (!csReady) {
          try {
            await chrome.scripting.executeScript({
              target: { tabId },
              files: ["instagram_page_hook.js"],
              world: "MAIN",
            });
            await chrome.scripting.executeScript({
              target: { tabId },
              files: ["instagram.js"],
              world: "ISOLATED",
            });
            csReady = await pingTab();
          } catch (_) {}
        }

        if (csReady) {
          const tabRes = await new Promise((resolve) => {
            chrome.tabs.sendMessage(
              tabId,
              { action: "start_in_tab_ig_crawl", filter },
              (res) => {
                if (chrome.runtime.lastError) {
                  resolve({ ok: false, error: chrome.runtime.lastError.message });
                } else {
                  resolve(res || { ok: false });
                }
              }
            );
          });
          if (tabRes?.ok || tabRes?.error) {
            sendResponse(tabRes);
            return;
          }
        }
      }

      // Fallback to Rust network crawler only if tab script could not run
      const cookieHeader = await collectCookiesHeader(
        ["https://www.instagram.com/", payload.url || null],
        payload.cookieStoreId
      );
      const headers = { ...(payload.headers || {}) };
      if (cookieHeader) headers.Cookie = cookieHeader;

      try {
        const { result } = await callLocalRpc("tdm.crawlInstagram", [
          { url: payload.url, filter, headers },
        ]);
        if (result) {
          sendResponse({ ok: true, status: result });
          return;
        }
        sendResponse({ ok: false, error: "TDM-RS 拒絕了爬蟲請求" });
      } catch (err) {
        sendResponse({
          ok: false,
          authRequired: Boolean(err?.authRequired),
          error: err?.message || "無法連線至 TDM-RS 本機服務",
        });
      }
    })();
    return true;
  }

  if (msg?.action === "start_rust_ig_crawl") {
    (async () => {
      const payload = msg.payload || {};
      const cookieHeader = await collectCookiesHeader(
        ["https://www.instagram.com/", payload.url || null],
        sender?.tab?.cookieStoreId
      );
      const headers = { ...(payload.headers || {}) };
      if (cookieHeader) {
        headers.Cookie = cookieHeader;
      }

      try {
        const { result } = await callLocalRpc("tdm.crawlInstagram", [
          {
            url: payload.url,
            filter: payload.filter || "all",
            headers,
          },
        ]);
        if (result) {
          sendResponse({ ok: true, status: result });
          return;
        }
        sendResponse({ ok: false, error: "TDM-RS 拒絕了爬蟲請求" });
      } catch (err) {
        sendResponse({
          ok: false,
          authRequired: Boolean(err?.authRequired),
          error: err?.message || "無法連線至 TDM-RS 本機服務",
        });
      }
    })();
    return true;
  }

  if (msg?.action === "get_rust_ig_crawl_status") {
    (async () => {
      try {
        const { result } = await callLocalRpc("tdm.getInstagramCrawlStatus", [], {
          timeoutMs: 2500,
        });
        if (result) {
          sendResponse({ ok: true, status: result });
          return;
        }
      } catch (_) {}
      sendResponse({ ok: false });
    })();
    return true;
  }

  if (msg?.action === "cancel_rust_ig_crawl") {
    (async () => {
      if (msg.payload?.tabId != null) {
        chrome.tabs.sendMessage(
          msg.payload.tabId,
          { action: "stop_in_tab_ig_crawl" },
          () => void chrome.runtime.lastError
        );
      }
      try {
        const { result } = await callLocalRpc("tdm.cancelInstagramCrawl", []);
        sendResponse({ ok: true, status: result || null });
      } catch (err) {
        sendResponse({ ok: false, error: err?.message || "取消失敗" });
      }
    })();
    return true;
  }

  if (msg?.action === "send_batch_downloads") {
    (async () => {
      const payload = msg.payload || {};
      const rawItems = Array.isArray(payload.items) ? payload.items : [];
      if (rawItems.length === 0) {
        sendResponse({ ok: true, count: 0 });
        return;
      }

      const subDir = payload.subDir || null;
      const cookieHeader = await collectCookiesHeader(
        Array.isArray(payload.cookieUrls) ? payload.cookieUrls : [],
        sender?.tab?.cookieStoreId
      );

      const enriched = rawItems.map((entry) => {
        const headers = { ...(entry.headers || {}) };
        const hasCookie = Object.keys(headers).some(
          (k) => k.toLowerCase() === "cookie"
        );
        if (!hasCookie && cookieHeader) {
          headers.Cookie = cookieHeader;
        }
        return {
          ...entry,
          headers,
        };
      });

      try {
        const rpcRes = await sendBatchViaLocalRpc(enriched, subDir);
        sendResponse(rpcRes);
        return;
      } catch (rpcErr) {
        const nmhRes = await sendViaNativeHost({
          type: "enqueue_batch",
          auto_start: true,
          items: enriched.map((e) => ({
            url: e.url,
            headers: e.headers,
            suggested_filename: e.filename || null,
            page_title: e.pageTitle || e.filename || null,
            mime_type: null,
            size_hint: null,
            sub_dir: subDir,
          })),
        });
        if (nmhRes.ok) {
          sendResponse({ ok: true, count: enriched.length, transport: "nmh" });
        } else {
          sendResponse({
            ok: false,
            authRequired: Boolean(rpcErr?.authRequired),
            error: rpcErr?.message || nmhRes.error || "無法連線至 TDM-RS",
          });
        }
      }
    })();
    return true;
  }

  if (msg?.action === "send_native") {
    (async () => {
      const payload = { ...(msg.payload || {}) };
      if (payload.type === "enqueue_url" && payload.url) {
        const headers = { ...(payload.headers || {}) };
        const hasCookie = Object.keys(headers).some(
          (k) => k.toLowerCase() === "cookie"
        );
        if (!hasCookie) {
          // Only attach cookies belonging to payload.url (never cross-origin Referer cookies).
          const cookieHeader = await collectCookiesHeader(
            [payload.url],
            sender?.tab?.cookieStoreId
          );
          if (cookieHeader) headers.Cookie = cookieHeader;
        }
        payload.headers = headers;
      }

      const nmhRes = await sendViaNativeHost(payload);
      if (nmhRes.ok) {
        sendResponse(nmhRes);
        return;
      }
      // Graceful fallback to local RPC for direct media/file links when NMH isn't registered yet
      if (
        payload?.type === "enqueue_url" &&
        payload?.url &&
        payload?.mime_type !== "text/html"
      ) {
        try {
          const rpcRes = await sendViaLocalRpc({
            url: payload.url,
            filename: payload.suggested_filename || null,
            headers: payload.headers || {},
          });
          sendResponse({ ok: true, response: { type: "accepted" }, ...rpcRes });
          return;
        } catch (rpcErr) {
          sendResponse({
            ok: false,
            authRequired: Boolean(rpcErr?.authRequired),
            error: rpcErr?.message || nmhRes.error || "連線失敗",
          });
          return;
        }
      }
      sendResponse(nmhRes);
    })();
    return true;
  }
});
