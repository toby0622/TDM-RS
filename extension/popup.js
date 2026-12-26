const RESERVED_IG = new Set([
  "p",
  "reel",
  "reels",
  "tv",
  "stories",
  "explore",
  "direct",
  "accounts",
  "challenge",
  "about",
  "legal",
  "developer",
  "graphql",
  "api",
  "static",
  "aclick",
  "sem",
  "directory",
  "topics",
  "web",
  "session",
  "oauth",
  "emails",
  "privacy",
  "safety",
  "press",
  "jobs",
  "archive",
  "your_activity",
  "settings",
]);

function parseInstagramTabUrl(rawUrl) {
  if (!rawUrl) return null;
  try {
    const u = new URL(rawUrl);
    const h = u.hostname.toLowerCase();
    if (h !== "instagram.com" && !h.endsWith(".instagram.com")) return null;
    const segs = u.pathname.split("/").filter(Boolean);
    if (segs.length === 0) return null;

    const first = segs[0];
    const firstLower = first.toLowerCase();
    if (["p", "reel", "reels", "tv"].includes(firstLower) && segs[1]) {
      return { mode: "post", shortcode: segs[1], username: null };
    }
    if (
      segs.length >= 3 &&
      ["p", "reel", "reels", "tv"].includes(segs[1].toLowerCase())
    ) {
      return { mode: "post", shortcode: segs[2], username: first };
    }
    if (
      first.length <= 30 &&
      /^[A-Za-z0-9._]+$/.test(first) &&
      !RESERVED_IG.has(firstLower)
    ) {
      const sub = (segs[1] || "").toLowerCase();
      if (!sub || sub === "reels" || sub === "tagged") {
        return { mode: "profile", username: first, tab: sub || "posts" };
      }
    }
  } catch (_) {}
  return null;
}

function formatBytes(bytes) {
  if (!bytes || bytes <= 0) return "未知大小";
  const units = ["B", "KB", "MB", "GB"];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

function bgCall(action, payload) {
  return new Promise((resolve) => {
    chrome.runtime.sendMessage({ action, payload }, (res) => {
      if (chrome.runtime.lastError) {
        resolve({ ok: false, error: chrome.runtime.lastError.message });
      } else {
        resolve(res || { ok: false });
      }
    });
  });
}

async function getActiveTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  return tab;
}

function setFeedback(text, isError = false) {
  const el = document.getElementById("feedback");
  el.textContent = text;
  el.style.color = isError ? "var(--err)" : "var(--ok)";
}

async function openFolderWithFeedback(subDir) {
  const res = await bgCall("open_tdm_folder", { subDir: subDir || null });
  if (!res?.ok) {
    setFeedback(res?.error || "無法開啟資料夾，請確認 TDM-RS 已連線", true);
  }
}

function setSettingsOpen(open) {
  const panel = document.getElementById("settings-panel");
  const toggleBtn = document.getElementById("settings-toggle-btn");
  panel.hidden = !open;
  toggleBtn.setAttribute("aria-expanded", String(open));
  toggleBtn.classList.toggle("active-toggle", open);
}

async function refreshHostStatus(autoOpenSettingsOnAuthError = false) {
  const hostStatus = document.getElementById("host-status");
  const res = await bgCall("ping_tdm");
  if (res?.ok) {
    hostStatus.textContent = `已連線 TDM-RS（${res.mode}）`;
    hostStatus.className = "status ok";
    if (res.rpcAuthRequired && autoOpenSettingsOnAuthError) {
      setSettingsOpen(true);
    }
    return res;
  }

  if (res?.authRequired) {
    hostStatus.textContent = "需配對金鑰：請點「設定」貼上 TDM-RS RPC 金鑰";
    hostStatus.className = "status err";
    if (autoOpenSettingsOnAuthError) {
      setSettingsOpen(true);
    }
  } else {
    hostStatus.textContent = "未連線：請先啟動 TDM-RS 桌面主程式";
    hostStatus.className = "status err";
  }
  return res;
}

async function initSettingsPanel(onSettingsSaved) {
  const toggleBtn = document.getElementById("settings-toggle-btn");
  const panel = document.getElementById("settings-panel");
  const portInput = document.getElementById("rpc-port-input");
  const secretInput = document.getElementById("rpc-secret-input");
  const toggleSecretBtn = document.getElementById("toggle-secret-btn");
  const interceptToggle = document.getElementById("intercept-toggle");
  const minSizeInput = document.getElementById("min-size-input");
  const excludedInput = document.getElementById("excluded-domains-input");
  const lastTakeoverLine = document.getElementById("last-takeover-line");
  const saveBtn = document.getElementById("save-settings-btn");

  const loaded = await bgCall("get_ext_settings");
  if (loaded?.ok && loaded.settings) {
    const s = loaded.settings;
    portInput.value = String(s.rpcPort ?? 6800);
    secretInput.value = s.rpcSecret || "";
    interceptToggle.checked = s.interceptDownloads !== false;
    minSizeInput.value = String(s.minInterceptSizeMB ?? 1);
    excludedInput.value = Array.isArray(s.excludedDomains)
      ? s.excludedDomains.join(", ")
      : "";
  }
  if (loaded?.lastTakeover?.filename) {
    lastTakeoverLine.hidden = false;
    lastTakeoverLine.textContent = `最近接管：${loaded.lastTakeover.filename}`;
    lastTakeoverLine.title = loaded.lastTakeover.url || "";
  }

  toggleBtn.addEventListener("click", () => {
    setSettingsOpen(panel.hidden);
  });

  toggleSecretBtn.addEventListener("click", () => {
    const showing = secretInput.type === "text";
    secretInput.type = showing ? "password" : "text";
    toggleSecretBtn.textContent = showing ? "顯示" : "隱藏";
  });

  saveBtn.addEventListener("click", async () => {
    saveBtn.disabled = true;
    saveBtn.textContent = "儲存中...";
    const res = await bgCall("save_ext_settings", {
      rpcPort: Number.parseInt(portInput.value, 10) || 6800,
      rpcSecret: secretInput.value.trim(),
      interceptDownloads: interceptToggle.checked,
      minInterceptSizeMB: Number(minSizeInput.value) || 0,
      excludedDomains: excludedInput.value,
    });
    saveBtn.disabled = false;
    saveBtn.textContent = "儲存並測試";

    if (!res?.ok) {
      setFeedback("儲存設定失敗", true);
      return;
    }

    const ping = await refreshHostStatus(false);
    if (ping?.ok && ping.rpcOk) {
      setFeedback("設定已儲存，本機 RPC 配對成功");
      setSettingsOpen(false);
      if (typeof onSettingsSaved === "function") {
        void onSettingsSaved();
      }
    } else if (ping?.authRequired || ping?.rpcAuthRequired) {
      setFeedback("金鑰不符：請從 TDM-RS 設定頁複製最新金鑰", true);
    } else {
      setFeedback("設定已儲存，但尚未偵測到 TDM-RS 主程式", true);
    }
  });
}

function renderStreams(streams) {
  const listEl = document.getElementById("stream-list");
  const emptyEl = document.getElementById("empty-state");
  listEl.innerHTML = "";

  if (!streams.length) {
    emptyEl.style.display = "block";
    return;
  }

  emptyEl.style.display = "none";
  for (const stream of streams) {
    const li = document.createElement("li");
    li.className = "item";

    const meta = document.createElement("div");
    meta.className = "item-meta";

    const title = document.createElement("div");
    title.className = "item-title";
    const displayName =
      stream.suggested_filename ||
      stream.url.split("?")[0].split("/").pop() ||
      stream.url;
    title.textContent = displayName;
    title.title = stream.url;

    const sub = document.createElement("div");
    sub.className = "item-sub";

    const badge = document.createElement("span");
    badge.className = "badge";
    badge.textContent = stream.kind;

    const infoText = document.createTextNode(
      `${stream.mime_type || "media"} · ${formatBytes(stream.size_hint)}`
    );
    sub.appendChild(badge);
    sub.appendChild(infoText);

    meta.appendChild(title);
    meta.appendChild(sub);

    const btn = document.createElement("button");
    btn.className = "btn-primary";
    btn.type = "button";
    btn.textContent = "下載";
    btn.addEventListener("click", async () => {
      btn.disabled = true;
      btn.textContent = "送出中";
      const res = await bgCall("send_native", {
        type: "enqueue_url",
        url: stream.url,
        headers: stream.headers || {},
        suggested_filename: stream.suggested_filename || null,
        page_title: stream.page_title || null,
        mime_type: stream.mime_type || null,
        auto_start: true,
      });
      if (res?.ok) {
        setFeedback("已直接加入 TDM-RS 下載佇列");
        btn.textContent = "已加入";
      } else {
        setFeedback(res?.error || "傳送失敗", true);
        if (res?.authRequired) setSettingsOpen(true);
        btn.disabled = false;
        btn.textContent = "重試";
      }
    });

    li.appendChild(meta);
    li.appendChild(btn);
    listEl.appendChild(li);
  }
}

async function initInstagramCard(tab, igRoute) {
  const card = document.getElementById("ig-card");
  const snifferSection = document.getElementById("sniffer-section");
  const sendPageBtn = document.getElementById("send-page-btn");
  const clearBtn = document.getElementById("clear-btn");
  const openDirBtn = document.getElementById("open-dir-btn");
  const titleEl = document.getElementById("ig-title");
  const badgeEl = document.getElementById("ig-count-badge");
  const pathEl = document.getElementById("ig-path-line");
  const filterRow = document.getElementById("ig-filter-row");
  const dlBtn = document.getElementById("ig-dl-btn");
  const stopBtn = document.getElementById("ig-stop-btn");
  const liveStatus = document.getElementById("ig-live-status");
  const segBtns = Array.from(document.querySelectorAll(".seg-btn"));

  card.hidden = false;
  sendPageBtn.hidden = true;
  snifferSection.hidden = true;
  clearBtn.hidden = true;

  let selectedFilter = "all";
  let activeSubDir = igRoute.mode === "profile" ? igRoute.username : null;
  let hintHeaders = {
    "User-Agent": navigator.userAgent,
    Referer: tab.url,
  };

  if (igRoute.mode === "profile") {
    titleEl.textContent =
      igRoute.tab === "reels"
        ? `Instagram @${igRoute.username} · Reels`
        : igRoute.tab === "tagged"
          ? `Instagram @${igRoute.username} · 被標註`
          : `Instagram @${igRoute.username}`;
    dlBtn.textContent =
      igRoute.tab === "reels"
        ? "一鍵下載全部 Reels"
        : igRoute.tab === "tagged"
          ? "一鍵下載被標註貼文"
          : "一鍵下載全部貼文";
  } else {
    titleEl.textContent = `Instagram 貼文 #${igRoute.shortcode}`;
    dlBtn.textContent = "一鍵下載此貼文全部媒體";
    filterRow.hidden = true;
  }

  for (const b of segBtns) {
    b.addEventListener("click", () => {
      selectedFilter = b.getAttribute("data-filter") || "all";
      for (const other of segBtns) {
        const active = other === b;
        other.classList.toggle("active", active);
        other.setAttribute("aria-pressed", String(active));
      }
    });
  }

  if (tab.id != null) {
    chrome.tabs.sendMessage(tab.id, { action: "get_ig_page_hints" }, (hints) => {
      if (chrome.runtime.lastError || !hints?.ok) return;
      if (hints.headers) {
        hintHeaders = { ...hintHeaders, ...hints.headers };
      }
      if (hints.totalKnown != null) {
        badgeEl.hidden = false;
        badgeEl.textContent = `共 ${hints.totalKnown} 則貼文`;
      }
    });
  }

  const refreshDownloadPath = async () => {
    const dlInfo = await bgCall("get_tdm_download_info");
    if (dlInfo?.ok && dlInfo.default_output_dir) {
      const targetFolder = activeSubDir
        ? `${dlInfo.default_output_dir.replace(/[\\/]$/, "")}\\${activeSubDir}`
        : dlInfo.default_output_dir;
      pathEl.textContent = `儲存位置：${targetFolder}`;
    } else if (dlInfo?.authRequired) {
      pathEl.textContent = "儲存位置：請先於右上角「設定」貼上 RPC 金鑰";
    } else {
      pathEl.textContent = "儲存位置：請先開啟 TDM-RS 桌面主程式";
    }
    return dlInfo;
  };

  openDirBtn.onclick = () => {
    void openFolderWithFeedback(activeSubDir);
  };

  let pollTimer = null;
  const applyCrawlStatus = (st) => {
    if (!st) return;
    if (st.output_dir) {
      pathEl.textContent = `儲存位置：${st.output_dir}`;
    }
    if (st.username) {
      activeSubDir = st.username;
    }
    liveStatus.hidden = false;
    const tot = st.total_posts ? ` / ${st.total_posts}` : "";
    if (st.running) {
      dlBtn.disabled = true;
      dlBtn.textContent = "正在背景翻頁抓取中...";
      stopBtn.hidden = false;
      liveStatus.className = "ig-live-status";
      liveStatus.textContent = `第 ${st.pages_fetched} 頁 · 已解析 ${st.posts_discovered}${tot} 則貼文 · 已加入 ${st.files_enqueued} 個下載任務`;
    } else {
      dlBtn.disabled = false;
      dlBtn.textContent =
        igRoute.mode === "profile" ? "重新下載全部貼文" : "重新下載此貼文";
      stopBtn.hidden = true;
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
      if (st.error) {
        liveStatus.className = "ig-live-status err";
        liveStatus.textContent = `錯誤：${st.error}`;
      } else if (st.files_enqueued > 0) {
        liveStatus.className = "ig-live-status ok";
        liveStatus.textContent = `已完成！共排入 ${st.files_enqueued} 個檔案（點擊右上角「開啟資料夾」查看）`;
      } else {
        liveStatus.className = "ig-live-status";
        liveStatus.textContent = `已完成掃描 @${st.username || "instagram"}（目前無符合篩選條件的貼文）`;
      }
    }
  };

  const startPolling = () => {
    if (pollTimer) clearInterval(pollTimer);
    pollTimer = setInterval(async () => {
      const res = await bgCall("get_rust_ig_crawl_status");
      if (res?.ok && res.status) applyCrawlStatus(res.status);
    }, 650);
  };

  const dlInfo = await refreshDownloadPath();
  if (dlInfo?.crawl?.running) {
    applyCrawlStatus(dlInfo.crawl);
    startPolling();
  }

  dlBtn.addEventListener("click", async () => {
    dlBtn.disabled = true;
    dlBtn.textContent = "正在啟動下載...";
    liveStatus.hidden = false;
    liveStatus.className = "ig-live-status";
    liveStatus.textContent = "正在使用瀏覽器已登入憑證啟動全量翻頁下載...";

    const res = await bgCall("trigger_tab_ig_crawl", {
      tabId: tab.id,
      cookieStoreId: tab.cookieStoreId,
      url: tab.url,
      filter: selectedFilter,
      headers: hintHeaders,
    });

    if (!res?.ok) {
      dlBtn.disabled = false;
      dlBtn.textContent = "重試一鍵下載";
      liveStatus.className = "ig-live-status err";
      liveStatus.textContent = res?.error || "請確認 TDM-RS 主程式已開啟";
      if (res?.authRequired) setSettingsOpen(true);
      return;
    }

    if (res.status) {
      applyCrawlStatus(res.status);
    }
    startPolling();
  });

  stopBtn.addEventListener("click", async () => {
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    const res = await bgCall("cancel_rust_ig_crawl", { tabId: tab.id });
    if (res?.status) applyCrawlStatus(res.status);
  });

  return refreshDownloadPath;
}

async function init() {
  const openDirBtn = document.getElementById("open-dir-btn");
  const tab = await getActiveTab();
  let onSettingsSaved = null;

  openDirBtn.onclick = () => {
    void openFolderWithFeedback(null);
  };

  const igRoute = parseInstagramTabUrl(tab?.url);
  if (tab && igRoute) {
    onSettingsSaved = await initInstagramCard(tab, igRoute);
  } else if (tab?.id != null) {
    const netStreams = await bgCall("get_tab_streams", { tabId: tab.id }).then(
      (r) => r?.streams || []
    );
    const domStreams = await new Promise((resolve) => {
      chrome.tabs.sendMessage(tab.id, { action: "scan_dom_media" }, (res) => {
        if (chrome.runtime.lastError) resolve([]);
        else resolve(res?.streams || []);
      });
    });

    const merged = [...netStreams];
    const seenUrls = new Set(merged.map((s) => s.url));
    for (const d of domStreams) {
      if (!seenUrls.has(d.url)) {
        seenUrls.add(d.url);
        merged.push(d);
      }
    }
    renderStreams(merged);

    document.getElementById("clear-btn").addEventListener("click", () => {
      chrome.runtime.sendMessage(
        { action: "clear_tab_streams", tabId: tab.id },
        () => {
          renderStreams([]);
          setFeedback("已清除此分頁嗅探紀錄");
        }
      );
    });
  }

  document
    .getElementById("send-page-btn")
    .addEventListener("click", async () => {
      if (!tab?.url) return;
      const res = await bgCall("send_native", {
        type: "enqueue_url",
        url: tab.url,
        headers: { referer: tab.url },
        suggested_filename: null,
        page_title: tab.title || null,
        mime_type: "text/html",
        auto_start: false,
      });
      if (res?.ok && res.response?.type === "accepted") {
        setFeedback("已送交桌面解析器");
      } else {
        setFeedback(res?.response?.message || res?.error || "連線失敗", true);
        if (res?.authRequired) setSettingsOpen(true);
      }
    });

  await initSettingsPanel(onSettingsSaved);
  await refreshHostStatus(true);
}

init();
