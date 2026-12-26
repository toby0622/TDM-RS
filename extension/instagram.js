// TDM-RS Instagram One-Click Pill & In-Tab Coordinator (Apache-2.0-NC / De-Claude)
// Clean, zero-drawer 1-step UX:
// - Automatically appears ONLY on Instagram user profiles (`instagram.com/{username}/`) and single posts (`/p/{code}/`, `/reel/{code}/`).
// - Clicking ONCE runs authenticated multi-page API pagination directly inside the logged-in tab (using the user's real session,
//   zero manual scrolling, zero second selection modal) and streams every page into TDM-RS's Rust download engine.
// - Displays live progress + exact destination folder + 1-click "開啟資料夾" button right in place.

(function () {
  if (window.__TDM_RS_IG_UI__) return;
  window.__TDM_RS_IG_UI__ = true;

  const IG_APP_ID = "936619743392459";
  const IG_ASBD_ID = "129477";

  const RESERVED_SEGMENTS = new Set([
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

  function isValidUsername(s) {
    return (
      Boolean(s) &&
      s.length <= 30 &&
      /^[A-Za-z0-9._]+$/.test(s) &&
      !RESERVED_SEGMENTS.has(s.toLowerCase())
    );
  }

  function parseInstagramUrl(href) {
    try {
      const u = new URL(href);
      const segs = u.pathname.split("/").filter(Boolean);
      if (segs.length === 0) return { mode: "feed" };

      const first = segs[0];
      const firstLower = first.toLowerCase();

      if (["p", "reel", "reels", "tv"].includes(firstLower)) {
        const shortcode = segs[1] || "";
        if (shortcode && /^[A-Za-z0-9_-]{5,64}$/.test(shortcode)) {
          return { mode: "post", shortcode, username: null };
        }
        return { mode: "feed" };
      }

      if (segs.length >= 3) {
        const secondLower = segs[1].toLowerCase();
        if (
          ["p", "reel", "reels", "tv"].includes(secondLower) &&
          /^[A-Za-z0-9_-]{5,64}$/.test(segs[2])
        ) {
          return {
            mode: "post",
            shortcode: segs[2],
            username: isValidUsername(first) ? first : null,
          };
        }
      }

      if (isValidUsername(first)) {
        const sub = (segs[1] || "").toLowerCase();
        if (!sub || sub === "reels" || sub === "tagged") {
          return { mode: "profile", username: first, tab: sub || "posts" };
        }
      }

      return { mode: "feed" };
    } catch (_) {
      return { mode: "feed" };
    }
  }

  function readCookie(name) {
    for (const part of (document.cookie || "").split(";")) {
      const eq = part.indexOf("=");
      if (eq < 0) continue;
      if (part.slice(0, eq).trim() === name) {
        try {
          return decodeURIComponent(part.slice(eq + 1).trim());
        } catch (_) {
          return part.slice(eq + 1).trim();
        }
      }
    }
    return "";
  }

  function readWwwClaim() {
    try {
      const ss = sessionStorage.getItem("www-claim-v2");
      if (ss && ss.trim()) return ss.trim();
    } catch (_) {}
    return capturedTokens.wwwClaim || "0";
  }

  let currentRoute = parseInstagramUrl(location.href);
  const totalCountByUsername = new Map();
  const capturedTokens = {
    lsd: "",
    fb_dtsg: "",
    postsDocId: "",
    reelsDocId: "",
    wwwClaim: "",
  };

  // UI state: "idle" | "running" | "done" | "error"
  let uiPhase = "idle";
  let progressLabel = "";
  let savedOutputDir = "";
  let savedSubDir = "";
  let errorMessage = "";
  let activeJobId = null;
  let dismissedForRoute = false;
  let confirmBulkArmed = false;
  const REQUIRED_HOOK_VERSION = 5;
  let hookVersion = 0;

  function sanitizeUsername(raw) {
    const s = String(raw || "").trim().replace(/^@/, "");
    return /^[A-Za-z0-9._]{1,30}$/.test(s) ? s : "instagram";
  }

  function bgMessage(action, payload) {
    return new Promise((resolve) => {
      chrome.runtime.sendMessage({ action, payload }, (res) => {
        if (chrome.runtime.lastError) {
          resolve({ ok: false, error: chrome.runtime.lastError.message });
        } else {
          resolve(res || { ok: false, error: "擴充套件無回應" });
        }
      });
    });
  }

  function sendHookAck(ackId, cancelled) {
    if (!ackId) return;
    window.postMessage(
      {
        source: "tdm-rs-ig-cmd",
        cmd: "crawl_ack",
        ackId,
        cancelled: Boolean(cancelled),
      },
      window.location.origin
    );
  }

  async function ensureMainHookReady() {
    if (hookVersion === REQUIRED_HOOK_VERSION) return true;

    const pingOnce = () =>
      new Promise((resolve) => {
        let settled = false;
        const onMsg = (ev) => {
          if (ev.source !== window || ev.origin !== window.location.origin) return;
          if (
            ev.data?.source === "tdm-rs-ig-hook" &&
            ev.data?.kind === "hook_pong" &&
            ev.data?.version === REQUIRED_HOOK_VERSION
          ) {
            settled = true;
            hookVersion = REQUIRED_HOOK_VERSION;
            window.removeEventListener("message", onMsg);
            resolve(true);
          }
        };
        window.addEventListener("message", onMsg);
        window.postMessage(
          { source: "tdm-rs-ig-cmd", cmd: "ping_hook" },
          window.location.origin
        );
        setTimeout(() => {
          if (!settled) {
            window.removeEventListener("message", onMsg);
            resolve(false);
          }
        }, 140);
      });

    if (await pingOnce()) return true;
    await bgMessage("ensure_ig_main_hook");
    return pingOnce();
  }

  async function fetchProfileCount(username) {
    const lower = username.toLowerCase();
    if (totalCountByUsername.has(lower)) return;
    try {
      const csrf = readCookie("csrftoken");
      const headers = {
        Accept: "*/*",
        "X-IG-App-ID": IG_APP_ID,
        "X-ASBD-ID": IG_ASBD_ID,
        "X-IG-WWW-Claim": readWwwClaim(),
        "X-Requested-With": "XMLHttpRequest",
      };
      if (csrf) headers["X-CSRFToken"] = csrf;
      const resp = await fetch(
        `https://www.instagram.com/api/v1/users/web_profile_info/?username=${encodeURIComponent(username)}`,
        { credentials: "include", headers }
      );
      if (!resp.ok) return;
      const json = await resp.json();
      const cnt =
        json?.data?.user?.edge_owner_to_timeline_media?.count ??
        json?.data?.user?.media_count;
      if (typeof cnt === "number" && Number.isFinite(cnt) && cnt >= 0) {
        totalCountByUsername.set(lower, cnt);
        render();
      }
    } catch (_) {}
  }

  function buildHintHeaders() {
    const h = {
      "User-Agent": navigator.userAgent,
      Referer: location.href,
      "X-IG-WWW-Claim": readWwwClaim(),
    };
    const csrf = readCookie("csrftoken");
    if (csrf) h["X-CSRFToken"] = csrf;
    if (capturedTokens.postsDocId) h["X-TDM-IG-DocId"] = capturedTokens.postsDocId;
    if (capturedTokens.reelsDocId) {
      h["X-TDM-IG-Reels-DocId"] = capturedTokens.reelsDocId;
    }
    if (capturedTokens.lsd) h["X-TDM-IG-Lsd"] = capturedTokens.lsd;
    if (capturedTokens.fb_dtsg) h["X-TDM-IG-Dtsg"] = capturedTokens.fb_dtsg;
    return h;
  }

  async function triggerOneClickDownload(filter = "all") {
    if (uiPhase === "running") return { ok: true, alreadyRunning: true };
    confirmBulkArmed = false;
    dismissedForRoute = false;

    const initName =
      currentRoute.mode === "profile"
        ? sanitizeUsername(currentRoute.username)
        : sanitizeUsername(currentRoute.username || currentRoute.shortcode);
    const initTotal =
      currentRoute.mode === "profile" && currentRoute.username
        ? totalCountByUsername.get(currentRoute.username.toLowerCase()) ?? null
        : currentRoute.mode === "post"
          ? 1
          : null;

    uiPhase = "running";
    errorMessage = "";
    savedSubDir = initName;
    progressLabel =
      currentRoute.mode === "profile"
        ? `正在讀取 @${initName} 貼文...`
        : `正在解析貼文 #${currentRoute.shortcode}...`;
    render();

    const beginRes = await bgMessage("begin_ig_job", {
      username: initName,
      is_profile: currentRoute.mode === "profile",
      total_posts: initTotal,
    });
    if (!beginRes?.ok) {
      uiPhase = "error";
      errorMessage = beginRes?.error || "請先啟動 TDM-RS 桌面主程式";
      render();
      return { ok: false, error: errorMessage };
    }
    if (beginRes.status?.output_dir) {
      savedOutputDir = beginRes.status.output_dir;
    }

    const hookOk = await ensureMainHookReady();
    if (!hookOk) {
      // Fallback to Rust crawler if MAIN-world script is blocked by browser policy
      const res = await bgMessage("start_rust_ig_crawl", {
        url: location.href,
        filter,
        headers: buildHintHeaders(),
      });
      if (!res.ok) {
        uiPhase = "error";
        errorMessage = res.error || "啟動下載失敗";
        render();
        return res;
      }
      return { ok: true, status: res.status };
    }

    const jobId = `ig-${Date.now()}`;
    activeJobId = jobId;
    window.postMessage(
      {
        source: "tdm-rs-ig-cmd",
        cmd: "start_crawl",
        jobId,
        url: location.href,
        filter,
      },
      window.location.origin
    );
    return { ok: true, started: true, status: beginRes.status };
  }

  async function handleStopClick(e) {
    if (e) e.stopPropagation();
    activeJobId = null;
    window.postMessage(
      { source: "tdm-rs-ig-cmd", cmd: "stop_crawl" },
      window.location.origin
    );
    await bgMessage("cancel_rust_ig_crawl");
    uiPhase = "done";
    progressLabel = "已停止後續翻頁";
    render();
  }

  async function handleOpenFolderClick(e) {
    if (e) e.stopPropagation();
    await bgMessage("open_tdm_folder", { subDir: savedSubDir || null });
  }

  function handleRouteUpdate(nextHref) {
    const next = parseInstagramUrl(nextHref);
    const changed =
      next.mode !== currentRoute.mode ||
      next.username !== currentRoute.username ||
      next.shortcode !== currentRoute.shortcode ||
      next.tab !== currentRoute.tab;
    currentRoute = next;

    if (changed) {
      dismissedForRoute = false;
      confirmBulkArmed = false;
      if (uiPhase !== "running") {
        uiPhase = "idle";
        errorMessage = "";
        progressLabel = "";
      }
    }

    if (next.mode === "profile" && next.username) {
      window.postMessage(
        { source: "tdm-rs-ig-cmd", cmd: "scan_ssr" },
        window.location.origin
      );
      void fetchProfileCount(next.username);
    }
    render();
  }

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.origin !== window.location.origin) return;
    const msg = event.data;
    if (!msg || msg.source !== "tdm-rs-ig-hook") return;

    if (typeof msg.version === "number") {
      hookVersion = msg.version;
    }

    if (msg.kind === "route_change") {
      handleRouteUpdate(msg.href || location.href);
      return;
    }

    if ((msg.kind === "page_tokens" || msg.kind === "hook_pong") && msg.tokens) {
      if (msg.tokens.lsd) capturedTokens.lsd = msg.tokens.lsd;
      if (msg.tokens.fb_dtsg) capturedTokens.fb_dtsg = msg.tokens.fb_dtsg;
      if (msg.tokens.postsDocId) capturedTokens.postsDocId = msg.tokens.postsDocId;
      if (msg.tokens.reelsDocId) capturedTokens.reelsDocId = msg.tokens.reelsDocId;
      if (msg.tokens.wwwClaim) capturedTokens.wwwClaim = msg.tokens.wwwClaim;
      return;
    }

    if (msg.kind === "crawl_begin") {
      (async () => {
        if (activeJobId && msg.jobId !== activeJobId) {
          sendHookAck(msg.ackId, true);
          return;
        }
        const safeUser = sanitizeUsername(msg.username || savedSubDir);
        savedSubDir = safeUser;
        if (msg.total_posts != null && msg.username) {
          totalCountByUsername.set(safeUser.toLowerCase(), msg.total_posts);
        }
        const res = await bgMessage("push_ig_batch", {
          username: safeUser,
          is_profile: msg.is_profile !== false,
          pages_fetched: 0,
          posts_discovered: 0,
          total_posts: msg.total_posts ?? null,
          files: [],
        });
        if (res?.status?.output_dir) {
          savedOutputDir = res.status.output_dir;
        }
        uiPhase = "running";
        const totPart = msg.total_posts ? ` / ${msg.total_posts}` : "";
        progressLabel = `正在抓取 @${safeUser}（0${totPart} 則）...`;
        render();
        sendHookAck(msg.ackId, Boolean(res?.cancelled));
      })();
      return;
    }

    if (msg.kind === "crawl_batch") {
      (async () => {
        if (activeJobId && msg.jobId !== activeJobId) {
          sendHookAck(msg.ackId, true);
          return;
        }
        const safeUser = sanitizeUsername(msg.username || savedSubDir);
        const res = await bgMessage("push_ig_batch", {
          username: safeUser,
          is_profile: msg.is_profile !== false,
          pages_fetched: msg.pages_fetched || 0,
          posts_discovered: msg.posts_discovered || 0,
          total_posts: msg.total_posts ?? null,
          files: Array.isArray(msg.files) ? msg.files : [],
        });

        const st = res?.status;
        if (st?.output_dir) savedOutputDir = st.output_dir;
        if (st?.username) savedSubDir = sanitizeUsername(st.username);

        if (res?.cancelled) {
          activeJobId = null;
          uiPhase = "done";
          progressLabel = "已停止後續翻頁";
          render();
          sendHookAck(msg.ackId, true);
          return;
        }

        uiPhase = "running";
        const totPart = st?.total_posts ? ` / ${st.total_posts}` : "";
        const disc = st?.posts_discovered ?? msg.posts_discovered ?? 0;
        const enq = st?.files_enqueued ?? 0;
        progressLabel = `正在下載 @${safeUser}：${disc}${totPart} 則（已排入 ${enq} 檔）`;
        render();
        sendHookAck(msg.ackId, false);
      })();
      return;
    }

    if (msg.kind === "crawl_done") {
      (async () => {
        if (activeJobId && msg.jobId && msg.jobId !== activeJobId) return;
        activeJobId = null;
        const safeUser = sanitizeUsername(msg.username || savedSubDir);
        const res = await bgMessage("finish_ig_job", {
          username: safeUser,
          pages_fetched: msg.pages_fetched ?? null,
          posts_discovered: msg.posts_discovered ?? null,
          total_posts: msg.total_posts ?? null,
          error: msg.error || null,
        });

        const st = res?.status;
        if (st?.output_dir) savedOutputDir = st.output_dir;
        if (st?.username) savedSubDir = sanitizeUsername(st.username);

        if (msg.error) {
          uiPhase = "error";
          errorMessage = String(msg.error);
        } else {
          uiPhase = "done";
          const count = st?.files_enqueued ?? 0;
          const displayUser = sanitizeUsername(st?.username || safeUser);
          progressLabel = `@${displayUser} 共 ${count} 個檔案已加入下載`;
        }
        render();
      })();
    }
  });

  setInterval(() => {
    const parsed = parseInstagramUrl(location.href);
    if (
      parsed.mode !== currentRoute.mode ||
      parsed.username !== currentRoute.username ||
      parsed.shortcode !== currentRoute.shortcode ||
      parsed.tab !== currentRoute.tab
    ) {
      handleRouteUpdate(location.href);
    }
  }, 900);

  // Share live Relay tokens & allow popup.js to trigger or cancel in-tab authenticated crawl directly
  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (msg?.action === "ping_ig_cs") {
      sendResponse({ ok: true });
      return false;
    }
    if (msg?.action === "get_ig_page_hints") {
      const totalKnown =
        currentRoute.mode === "profile" && currentRoute.username
          ? totalCountByUsername.get(currentRoute.username.toLowerCase()) ?? null
          : null;
      sendResponse({
        ok: true,
        route: currentRoute,
        totalKnown,
        headers: buildHintHeaders(),
      });
      return false;
    }
    if (msg?.action === "start_in_tab_ig_crawl") {
      triggerOneClickDownload(msg.filter || "all").then((res) => {
        sendResponse(res);
      });
      return true;
    }
    if (msg?.action === "stop_in_tab_ig_crawl") {
      handleStopClick(null).then(() => {
        sendResponse({ ok: true });
      });
      return true;
    }
    return false;
  });

  // ---- Minimal Single-Bar Obsidian/Paper Pill (No Second Selection Widget!) ----
  const hostEl = document.createElement("div");
  hostEl.id = "tdm-rs-ig-root";
  hostEl.style.cssText =
    "position:fixed;right:20px;bottom:20px;z-index:2147483641;font-family:'Segoe UI Variable','Segoe UI','Microsoft JhengHei UI',system-ui,sans-serif;";
  const shadow = hostEl.attachShadow({ mode: "open" });

  shadow.innerHTML = `
    <style>
      :host {
        all: initial;
        font-family: "Segoe UI Variable", "Segoe UI", "Microsoft JhengHei UI", system-ui, sans-serif;
        color-scheme: dark;
        --bg-bar: #161618;
        --fg-bar: #ededef;
        --fg-muted: #92929c;
        --border-bar: rgba(255, 255, 255, 0.14);
        --sep: rgba(255, 255, 255, 0.14);
        --btn-primary-bg: #ededef;
        --btn-primary-hover: #ffffff;
        --btn-primary-fg: #111113;
        --pill-bg: rgba(17, 17, 19, 0.14);
        --sub-hover: rgba(255, 255, 255, 0.08);
        --accent: #3b82f6;
        --ok: #22c55e;
        --err: #f87171;
        --shadow: 0 12px 32px rgba(0, 0, 0, 0.52);
      }
      @media (prefers-color-scheme: light) {
        :host {
          color-scheme: light;
          --bg-bar: #ffffff;
          --fg-bar: #141416;
          --fg-muted: #5d5d67;
          --border-bar: rgba(0, 0, 0, 0.16);
          --sep: rgba(0, 0, 0, 0.12);
          --btn-primary-bg: #141416;
          --btn-primary-hover: #27272a;
          --btn-primary-fg: #ffffff;
          --pill-bg: rgba(255, 255, 255, 0.22);
          --sub-hover: rgba(0, 0, 0, 0.06);
          --accent: #2563eb;
          --ok: #15803d;
          --err: #b91c1c;
          --shadow: 0 10px 28px rgba(0, 0, 0, 0.18);
        }
      }
      * { box-sizing: border-box; }
      button:focus-visible {
        outline: 2px solid var(--accent);
        outline-offset: -2px;
      }
      .bar {
        display: inline-flex; align-items: center;
        max-width: calc(100vw - 40px);
        height: 38px; border-radius: 9px; overflow: hidden;
        background: var(--bg-bar); color: var(--fg-bar);
        border: 1px solid var(--border-bar);
        box-shadow: var(--shadow);
        font-size: 12.5px; font-variant-numeric: tabular-nums;
      }
      .bar.hidden { display: none; }
      .main-btn {
        display: inline-flex; align-items: center; gap: 8px;
        min-width: 0; max-width: 100%;
        height: 38px; padding: 0 14px; border: none;
        background: var(--btn-primary-bg); color: var(--btn-primary-fg);
        font-family: inherit; font-size: 12.5px; font-weight: 600;
        cursor: pointer; transition: background-color 140ms ease;
      }
      .main-btn:hover { background: var(--btn-primary-hover); }
      .main-btn.running {
        background: var(--bg-bar); color: var(--fg-bar); font-weight: 500; cursor: default;
      }
      .main-btn.done {
        background: var(--bg-bar); color: var(--ok); font-weight: 500; cursor: pointer;
      }
      .main-btn.error {
        background: var(--bg-bar); color: var(--err); font-weight: 500; cursor: pointer;
      }
      .main-btn.restore {
        background: var(--bg-bar); color: var(--fg-bar); padding: 0 10px; font-weight: 500;
      }
      .main-btn.restore:hover { background: var(--sub-hover); }
      .main-label {
        overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
      }
      .count-pill {
        height: 19px; padding: 0 6px; border-radius: 999px;
        background: var(--pill-bg); color: var(--btn-primary-fg);
        font-size: 11px; font-weight: 600; flex-shrink: 0;
        display: inline-flex; align-items: center; justify-content: center;
      }
      .sep { width: 1px; height: 20px; background: var(--sep); flex-shrink: 0; }
      .sub-btn {
        height: 38px; padding: 0 11px; border: none; flex-shrink: 0;
        background: transparent; color: var(--fg-bar);
        font-family: inherit; font-size: 12px; font-weight: 500;
        cursor: pointer; transition: background-color 140ms ease;
      }
      .sub-btn:hover { background: var(--sub-hover); }
      .sub-btn.stop { color: var(--err); }
      .sub-btn.dismiss {
        padding: 0 10px; color: var(--fg-muted); font-size: 14px; line-height: 1;
      }
      .sub-btn.dismiss:hover { color: var(--fg-bar); }
      .icon { flex-shrink: 0; }
      @keyframes spin { to { transform: rotate(360deg); } }
      .spin { animation: spin 0.9s linear infinite; }
      @media (prefers-reduced-motion: reduce) {
        *, *::before, *::after {
          transition-duration: 0.01ms !important;
          animation-duration: 0.01ms !important;
        }
      }
    </style>
    <div class="bar hidden" id="bar" role="region" aria-label="TDM-RS Instagram 下載工具列"></div>
  `;

  const barEl = shadow.getElementById("bar");
  const SVG_NS = "http://www.w3.org/2000/svg";

  function createIconSvg(kind) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("width", "14");
    svg.setAttribute("height", "14");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", kind === "spinner" ? "var(--accent)" : "currentColor");
    svg.setAttribute("stroke-width", kind === "check" ? "2.3" : "2.2");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("class", kind === "spinner" ? "icon spin" : "icon");

    const addPath = (d) => {
      const p = document.createElementNS(SVG_NS, "path");
      p.setAttribute("d", d);
      svg.appendChild(p);
    };

    if (kind === "download") {
      addPath("M12 3v12");
      addPath("m7 10 5 5 5-5");
      addPath("M5 20h14");
    } else if (kind === "spinner") {
      addPath("M21 12a9 9 0 1 1-6.219-8.56");
    } else if (kind === "check") {
      addPath("M20 6 9 17l-5-5");
    }
    return svg;
  }

  function appendDismissButton() {
    const sep = document.createElement("span");
    sep.className = "sep";
    barEl.appendChild(sep);

    const closeBtn = document.createElement("button");
    closeBtn.className = "sub-btn dismiss";
    closeBtn.type = "button";
    closeBtn.textContent = "×";
    closeBtn.title = "暫時收合 TDM-RS 浮動按鈕";
    closeBtn.setAttribute("aria-label", "暫時收合 TDM-RS 浮動按鈕");
    closeBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      confirmBulkArmed = false;
      dismissedForRoute = true;
      render();
    });
    barEl.appendChild(closeBtn);
  }

  function render() {
    const isProfile =
      currentRoute.mode === "profile" && Boolean(currentRoute.username);
    const isPost = currentRoute.mode === "post" && Boolean(currentRoute.shortcode);

    if (!isProfile && !isPost && uiPhase === "idle") {
      barEl.classList.add("hidden");
      return;
    }

    barEl.classList.remove("hidden");
    barEl.textContent = "";

    if (dismissedForRoute && uiPhase === "idle") {
      const restoreBtn = document.createElement("button");
      restoreBtn.className = "main-btn restore";
      restoreBtn.type = "button";
      restoreBtn.title = "展開 TDM-RS Instagram 下載按鈕";
      restoreBtn.appendChild(createIconSvg("download"));
      const txt = document.createElement("span");
      txt.className = "main-label";
      txt.textContent = "TDM-RS";
      restoreBtn.appendChild(txt);
      restoreBtn.addEventListener("click", () => {
        dismissedForRoute = false;
        render();
      });
      barEl.appendChild(restoreBtn);
      return;
    }

    if (uiPhase === "idle") {
      const uname = isProfile ? sanitizeUsername(currentRoute.username) : "";
      const total = isProfile ? totalCountByUsername.get(uname.toLowerCase()) : null;

      if (confirmBulkArmed && isProfile) {
        const confirmBtn = document.createElement("button");
        confirmBtn.className = "main-btn";
        confirmBtn.type = "button";
        confirmBtn.appendChild(createIconSvg("download"));
        const lbl = document.createElement("span");
        lbl.className = "main-label";
        lbl.textContent = `確認批次抓取 @${uname}（共 ${total} 則貼文）`;
        confirmBtn.appendChild(lbl);
        confirmBtn.addEventListener("click", () => void triggerOneClickDownload("all"));
        barEl.appendChild(confirmBtn);

        const sep = document.createElement("span");
        sep.className = "sep";
        barEl.appendChild(sep);

        const cancelBtn = document.createElement("button");
        cancelBtn.className = "sub-btn";
        cancelBtn.type = "button";
        cancelBtn.textContent = "取消";
        cancelBtn.addEventListener("click", () => {
          confirmBulkArmed = false;
          render();
        });
        barEl.appendChild(cancelBtn);
        return;
      }

      const btn = document.createElement("button");
      btn.className = "main-btn";
      btn.type = "button";
      btn.appendChild(createIconSvg("download"));

      const labelEl = document.createElement("span");
      labelEl.className = "main-label";
      if (isProfile) {
        labelEl.textContent =
          currentRoute.tab === "reels"
            ? `一鍵下載 @${uname} 全部 Reels`
            : currentRoute.tab === "tagged"
              ? `一鍵下載 @${uname} 被標註貼文`
              : `一鍵下載 @${uname} 全部貼文`;
        btn.appendChild(labelEl);
        if (total != null) {
          const pill = document.createElement("span");
          pill.className = "count-pill";
          pill.textContent = String(total);
          btn.appendChild(pill);
        }
      } else {
        labelEl.textContent = "下載此貼文原檔";
        btn.appendChild(labelEl);
      }

      btn.addEventListener("click", () => {
        if (isProfile && typeof total === "number" && total > 50) {
          confirmBulkArmed = true;
          render();
          return;
        }
        void triggerOneClickDownload("all");
      });
      barEl.appendChild(btn);
      appendDismissButton();
      return;
    }

    if (uiPhase === "running") {
      const info = document.createElement("div");
      info.className = "main-btn running";
      info.title = savedOutputDir ? `儲存目錄：${savedOutputDir}` : "";
      info.appendChild(createIconSvg("spinner"));
      const lbl = document.createElement("span");
      lbl.className = "main-label";
      lbl.textContent = progressLabel;
      info.appendChild(lbl);
      barEl.appendChild(info);

      const sep1 = document.createElement("span");
      sep1.className = "sep";
      barEl.appendChild(sep1);

      const openBtn = document.createElement("button");
      openBtn.className = "sub-btn";
      openBtn.type = "button";
      openBtn.textContent = "開啟資料夾";
      openBtn.title = savedOutputDir || "在檔案總管開啟下載目錄";
      openBtn.addEventListener("click", handleOpenFolderClick);
      barEl.appendChild(openBtn);

      const sep2 = document.createElement("span");
      sep2.className = "sep";
      barEl.appendChild(sep2);

      const stopBtn = document.createElement("button");
      stopBtn.className = "sub-btn stop";
      stopBtn.type = "button";
      stopBtn.textContent = "停止";
      stopBtn.addEventListener("click", handleStopClick);
      barEl.appendChild(stopBtn);
      return;
    }

    if (uiPhase === "done") {
      const doneBtn = document.createElement("button");
      doneBtn.className = "main-btn done";
      doneBtn.type = "button";
      doneBtn.title = savedOutputDir
        ? `點擊重新下載 · 儲存於 ${savedOutputDir}`
        : "點擊重新下載";
      doneBtn.appendChild(createIconSvg("check"));
      const lbl = document.createElement("span");
      lbl.className = "main-label";
      lbl.textContent = progressLabel;
      doneBtn.appendChild(lbl);
      doneBtn.addEventListener("click", () => void triggerOneClickDownload("all"));
      barEl.appendChild(doneBtn);

      const sep = document.createElement("span");
      sep.className = "sep";
      barEl.appendChild(sep);

      const openBtn = document.createElement("button");
      openBtn.className = "sub-btn";
      openBtn.type = "button";
      openBtn.textContent = "開啟資料夾";
      openBtn.title = savedOutputDir || "在檔案總管開啟下載目錄";
      openBtn.addEventListener("click", handleOpenFolderClick);
      barEl.appendChild(openBtn);

      appendDismissButton();
      return;
    }

    if (uiPhase === "error") {
      const errBtn = document.createElement("button");
      errBtn.className = "main-btn error";
      errBtn.type = "button";
      errBtn.title = `下載失敗：${errorMessage}（點此重試）`;
      const lbl = document.createElement("span");
      lbl.className = "main-label";
      lbl.textContent = `下載失敗：${errorMessage}（點此重試）`;
      errBtn.appendChild(lbl);
      errBtn.addEventListener("click", () => void triggerOneClickDownload("all"));
      barEl.appendChild(errBtn);
      appendDismissButton();
    }
  }

  function mountUi() {
    if (!document.body) {
      window.addEventListener("DOMContentLoaded", mountUi, { once: true });
      return;
    }
    const existing = document.getElementById("tdm-rs-ig-root");
    if (existing && existing !== hostEl) {
      existing.remove();
    }
    if (!hostEl.isConnected) {
      document.body.appendChild(hostEl);
      void ensureMainHookReady();
      handleRouteUpdate(location.href);
    }
  }

  mountUi();
})();
