// TDM-RS Instagram Page Hook & Authenticated Non-Scrolling Paginator (Apache-2.0-NC / De-Claude)
// Runs in MAIN world on instagram.com so API pagination uses the browser's real logged-in
// session (`credentials: "include"`, `X-IG-WWW-Claim`, `X-CSRFToken`, `window.require` Relay `doc_id`s,
// exact TLS & proxy) without requiring any manual page scrolling.

(function () {
  const HOOK_VERSION = 5;
  if (window.__TDM_RS_IG_HOOK_VER__ === HOOK_VERSION) return;
  window.__TDM_RS_IG_HOOK_VER__ = HOOK_VERSION;

  const IG_DEFAULT_APP_ID = "936619743392459";
  const IG_ASBD_ID = "129477";
  const IG_ALPHABET =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  const MAX_CRAWL_PAGES = 500;

  const INTERESTING_URLS = [
    "/api/v1/feed/user/",
    "/api/v1/users/web_profile_info/",
    "/api/v1/clips/user/",
    "/api/v1/usertags/",
    "/api/v1/media/",
    "/graphql/query",
    "/api/graphql",
  ];

  if (!window.__TDM_RS_RAW_FETCH__ && typeof window.fetch === "function") {
    window.__TDM_RS_RAW_FETCH__ = window.fetch.bind(window);
  }
  const rawFetch = window.__TDM_RS_RAW_FETCH__ || null;

  let latestWwwClaim = "";
  let observedAppId = "";
  const observedDocIds = {
    posts: "",
    reels: "",
    tagged: "",
    postSingle: "",
  };
  const observedPvFlags = {};
  const recentApiPayloads = [];
  let activeJob = null;
  const pendingAcks = new Map();

  function isInterestingIgUrl(urlStr) {
    if (!urlStr || typeof urlStr !== "string") return false;
    return INTERESTING_URLS.some((p) => urlStr.includes(p));
  }

  function postToIsolated(kind, payload) {
    try {
      window.postMessage(
        {
          source: "tdm-rs-ig-hook",
          kind,
          ...payload,
        },
        window.location.origin
      );
    } catch (_) {}
  }

  function stripForLoopPrefix(text) {
    if (!text) return "";
    return text.startsWith("for (;;);") ? text.slice(9).trim() : text.trim();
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

  function getWwwClaim() {
    try {
      const ss = sessionStorage.getItem("www-claim-v2");
      if (ss && ss.trim()) return ss.trim();
    } catch (_) {}
    try {
      const ls = localStorage.getItem("www-claim-v2");
      if (ls && ls.trim()) return ls.trim();
    } catch (_) {}
    return latestWwwClaim || "0";
  }

  function recordObservedDocId(friendlyName, docId, variablesStr) {
    if (!docId || !/^\d{10,26}$/.test(String(docId))) return;
    const lower = String(friendlyName || "").toLowerCase();
    if (lower.includes("profile") && lower.includes("posts")) {
      if (lower.includes("connection") || !observedDocIds.posts) {
        observedDocIds.posts = String(docId);
      }
    } else if (lower.includes("profile") && lower.includes("reels")) {
      if (lower.includes("connection") || !observedDocIds.reels) {
        observedDocIds.reels = String(docId);
      }
    } else if (lower.includes("profile") && lower.includes("tagged")) {
      if (lower.includes("connection") || !observedDocIds.tagged) {
        observedDocIds.tagged = String(docId);
      }
    } else if (lower.includes("postactionloadpostquery")) {
      observedDocIds.postSingle = String(docId);
    }

    if (variablesStr) {
      try {
        const parsed = JSON.parse(variablesStr);
        if (parsed && typeof parsed === "object") {
          for (const [k, v] of Object.entries(parsed)) {
            if (k.startsWith("__relay_internal__pv__")) {
              observedPvFlags[k] = v;
            }
          }
        }
      } catch (_) {}
    }
  }

  function extractHeaderMap(rawHeaders) {
    const out = {};
    if (!rawHeaders) return out;
    const keep = (k, v) => {
      const lower = String(k || "").toLowerCase();
      if (
        lower === "x-ig-app-id" ||
        lower === "x-fb-lsd" ||
        lower === "x-csrftoken" ||
        lower === "x-asbd-id" ||
        lower === "x-ig-www-claim"
      ) {
        if (v) out[lower] = String(v);
        if (lower === "x-ig-www-claim" && v && v !== "0") {
          latestWwwClaim = String(v);
        }
        if (lower === "x-ig-app-id" && v) {
          observedAppId = String(v);
        }
      }
    };
    if (typeof Headers !== "undefined" && rawHeaders instanceof Headers) {
      rawHeaders.forEach((v, k) => keep(k, v));
    } else if (Array.isArray(rawHeaders)) {
      for (const pair of rawHeaders) {
        if (Array.isArray(pair) && pair.length >= 2) keep(pair[0], pair[1]);
      }
    } else if (typeof rawHeaders === "object") {
      for (const [k, v] of Object.entries(rawHeaders)) keep(k, v);
    }
    return out;
  }

  function parseBodyParams(body) {
    const meta = {};
    if (!body) return meta;
    try {
      let params = null;
      if (typeof URLSearchParams !== "undefined" && body instanceof URLSearchParams) {
        params = body;
      } else if (typeof body === "string" && body.includes("=")) {
        params = new URLSearchParams(body);
      }
      if (params) {
        for (const key of [
          "doc_id",
          "fb_api_req_friendly_name",
          "variables",
          "lsd",
          "fb_dtsg",
          "av",
          "__d",
        ]) {
          const val = params.get(key);
          if (val) meta[key] = val;
        }
        if (meta.doc_id) {
          recordObservedDocId(
            meta.fb_api_req_friendly_name || "",
            meta.doc_id,
            meta.variables || ""
          );
        }
      }
    } catch (_) {}
    return meta;
  }

  function rememberApiPayload(url, data) {
    if (!data || typeof data !== "object") return;
    recentApiPayloads.unshift({ url: url || "", data, at: Date.now() });
    if (recentApiPayloads.length > 24) {
      recentApiPayloads.length = 24;
    }
  }

  function probeInMemoryRelayModules() {
    const tokens = {
      wwwClaim: getWwwClaim(),
    };
    const csrf = readCookie("csrftoken");
    if (csrf) tokens.csrftoken = csrf;
    const dsUser = readCookie("ds_user_id");
    if (dsUser) tokens.dsUserId = dsUser;

    if (observedDocIds.posts) tokens.postsDocId = observedDocIds.posts;
    if (observedDocIds.reels) tokens.reelsDocId = observedDocIds.reels;
    if (observedDocIds.tagged) tokens.taggedDocId = observedDocIds.tagged;
    if (observedDocIds.postSingle) tokens.postSingleDocId = observedDocIds.postSingle;

    if (typeof window.require === "function") {
      const tryDocId = (names) => {
        for (const name of names) {
          try {
            const mod = window.require(name);
            if (typeof mod === "string" && /^\d{10,26}$/.test(mod)) return mod;
            if (mod && typeof mod.id === "string" && /^\d{10,26}$/.test(mod.id)) {
              return mod.id;
            }
            if (
              mod?.params &&
              typeof mod.params.id === "string" &&
              /^\d{10,26}$/.test(mod.params.id)
            ) {
              return mod.params.id;
            }
          } catch (_) {}
        }
        return null;
      };

      const postsDocId = tryDocId([
        "PolarisProfilePostsTabContentQuery_connection_instagramRelayOperation",
        "PolarisProfilePostsTabContentQuery_connection$Parameters",
        "PolarisProfilePostsQuery_instagramRelayOperation",
        "PolarisProfilePostsTabContentQuery_instagramRelayOperation",
      ]);
      if (postsDocId) tokens.postsDocId = postsDocId;

      const reelsDocId = tryDocId([
        "PolarisProfileReelsTabContentQuery_connection_instagramRelayOperation",
        "PolarisProfileReelsTabContentQuery_connection$Parameters",
        "PolarisProfileReelsTabContentQuery_instagramRelayOperation",
      ]);
      if (reelsDocId) tokens.reelsDocId = reelsDocId;

      const taggedDocId = tryDocId([
        "PolarisProfileTaggedTabContentQuery_connection_instagramRelayOperation",
        "PolarisProfileTaggedTabContentQuery_connection$Parameters",
        "PolarisProfileTaggedTabContentQuery_instagramRelayOperation",
      ]);
      if (taggedDocId) tokens.taggedDocId = taggedDocId;

      const postSingleDocId = tryDocId([
        "PolarisPostActionLoadPostQueryQuery_instagramRelayOperation",
        "PolarisPostActionLoadPostQueryQuery$Parameters",
      ]);
      if (postSingleDocId) tokens.postSingleDocId = postSingleDocId;

      try {
        const lsdMod = window.require("LSD");
        if (lsdMod && typeof lsdMod.token === "string" && lsdMod.token) {
          tokens.lsd = lsdMod.token;
        }
      } catch (_) {}

      try {
        const dtsgMod = window.require("DTSGInitialData");
        if (dtsgMod && typeof dtsgMod.token === "string" && dtsgMod.token) {
          tokens.fb_dtsg = dtsgMod.token;
        }
      } catch (_) {}

      try {
        const secCfg = window.require("InstagramSecurityConfig");
        if (!tokens.csrftoken && secCfg?.csrf_token) {
          tokens.csrftoken = String(secCfg.csrf_token);
        }
      } catch (_) {}

      try {
        const viewer = window.require("CurrentUserInitialData");
        if (!tokens.dsUserId && viewer?.USER_ID && viewer.USER_ID !== "0") {
          tokens.dsUserId = String(viewer.USER_ID);
        }
      } catch (_) {}
    }

    // Fallback scan from inline <script type="application/json">
    if (!tokens.lsd || !tokens.fb_dtsg) {
      const scripts = document.querySelectorAll('script[type="application/json"]');
      for (const s of scripts) {
        const txt = s.textContent || "";
        if (!txt || txt.length > 8 * 1024 * 1024) continue;
        if (!tokens.lsd && txt.includes('"LSD"')) {
          const m = /"LSD"\s*,\s*\[\]\s*,\s*\{\s*"token"\s*:\s*"([^"]+)"/.exec(txt);
          if (m) tokens.lsd = m[1];
        }
        if (!tokens.fb_dtsg && txt.includes("DTSGInit")) {
          const m =
            /"DTSGInit(?:ial)?Data"\s*,\s*\[\]\s*,\s*\{\s*"token"\s*:\s*"([^"]+)"/.exec(
              txt
            );
          if (m) tokens.fb_dtsg = m[1];
        }
        if (tokens.lsd && tokens.fb_dtsg) break;
      }
    }

    return tokens;
  }

  // ---- SPA History & Passive Network Observers (Installed once per page) ----
  window.__TDM_RS_ON_ROUTE__ = () => {
    const runtimeTokens = probeInMemoryRelayModules();
    postToIsolated("page_tokens", { tokens: runtimeTokens });
    postToIsolated("route_change", { href: location.href });
  };
  window.__TDM_RS_ON_CLAIM__ = (c) => {
    if (c && c !== "0") latestWwwClaim = String(c);
  };
  window.__TDM_RS_ON_APP_ID__ = (id) => {
    if (id) observedAppId = String(id);
  };
  window.__TDM_RS_ON_BODY__ = (body) => parseBodyParams(body);
  window.__TDM_RS_ON_HEADERS__ = (h) => extractHeaderMap(h);
  window.__TDM_RS_ON_PAYLOAD__ = (u, d) => rememberApiPayload(u, d);

  if (!window.__TDM_RS_NET_WRAPPED__) {
    window.__TDM_RS_NET_WRAPPED__ = true;
    let lastHref = location.href;
    const checkRouteChange = () => {
      if (location.href !== lastHref) {
        lastHref = location.href;
        window.__TDM_RS_ON_ROUTE__?.();
      }
    };

    const origPushState = history.pushState;
    const origReplaceState = history.replaceState;
    if (typeof origPushState === "function") {
      history.pushState = function () {
        const ret = origPushState.apply(this, arguments);
        checkRouteChange();
        return ret;
      };
    }
    if (typeof origReplaceState === "function") {
      history.replaceState = function () {
        const ret = origReplaceState.apply(this, arguments);
        checkRouteChange();
        return ret;
      };
    }
    window.addEventListener("popstate", checkRouteChange);
    window.addEventListener("hashchange", checkRouteChange);

    if (typeof window.fetch === "function") {
      const prevFetch = window.fetch;
      window.fetch = function (input, init) {
        const reqUrl =
          typeof input === "string"
            ? input
            : input && typeof input.url === "string"
              ? input.url
              : "";
        window.__TDM_RS_ON_HEADERS__?.(
          (init && init.headers) || (input && input.headers)
        );
        window.__TDM_RS_ON_BODY__?.(init && init.body);
        const promise = prevFetch.apply(this, arguments);

        if (isInterestingIgUrl(reqUrl)) {
          promise
            .then((resp) => {
              if (!resp) return;
              const setClaim = resp.headers?.get?.("x-ig-set-www-claim");
              if (setClaim) window.__TDM_RS_ON_CLAIM__?.(setClaim);
              if (!resp.ok) return;
              resp
                .clone()
                .text()
                .then((raw) => {
                  const cleaned = stripForLoopPrefix(raw);
                  if (!cleaned || cleaned.length > 8 * 1024 * 1024) return;
                  if (cleaned[0] !== "{" && cleaned[0] !== "[") return;
                  const parsed = JSON.parse(cleaned);
                  window.__TDM_RS_ON_PAYLOAD__?.(resp.url || reqUrl, parsed);
                })
                .catch(() => {});
            })
            .catch(() => {});
        }
        return promise;
      };
    }

    const origOpen = XMLHttpRequest.prototype.open;
    const origSetHeader = XMLHttpRequest.prototype.setRequestHeader;
    const origSend = XMLHttpRequest.prototype.send;

    XMLHttpRequest.prototype.open = function (_method, url) {
      this.__tdmIgUrl = typeof url === "string" ? url : String(url || "");
      return origOpen.apply(this, arguments);
    };

    XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
      if (name) {
        const lower = String(name).toLowerCase();
        if (lower === "x-ig-www-claim" && value && value !== "0") {
          window.__TDM_RS_ON_CLAIM__?.(value);
        } else if (lower === "x-ig-app-id" && value) {
          window.__TDM_RS_ON_APP_ID__?.(value);
        }
      }
      return origSetHeader.apply(this, arguments);
    };

    XMLHttpRequest.prototype.send = function (body) {
      const reqUrl = this.__tdmIgUrl || "";
      if (isInterestingIgUrl(reqUrl)) {
        window.__TDM_RS_ON_BODY__?.(body);
        this.addEventListener("load", () => {
          try {
            const setClaim = this.getResponseHeader("x-ig-set-www-claim");
            if (setClaim) window.__TDM_RS_ON_CLAIM__?.(setClaim);
            if (this.status < 200 || this.status >= 300) return;
            if (
              this.responseType &&
              this.responseType !== "" &&
              this.responseType !== "text" &&
              this.responseType !== "json"
            ) {
              return;
            }
            let data = null;
            if (this.responseType === "json") {
              data = this.response;
            } else if (
              typeof this.responseText === "string" &&
              this.responseText.length <= 8 * 1024 * 1024
            ) {
              const cleaned = stripForLoopPrefix(this.responseText);
              if (cleaned[0] === "{" || cleaned[0] === "[") {
                data = JSON.parse(cleaned);
              }
            }
            if (data && typeof data === "object") {
              window.__TDM_RS_ON_PAYLOAD__?.(this.responseURL || reqUrl, data);
            }
          } catch (_) {}
        });
      }
      return origSend.apply(this, arguments);
    };
  }

  // ---- Media Node & Route Helpers (Matches Rust `instagram.rs` 1:1) ----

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

  function parseRoute(href) {
    try {
      const u = new URL(href);
      const segs = u.pathname.split("/").filter(Boolean);
      if (segs.length === 0) return null;
      const slideIdxRaw = Number.parseInt(u.searchParams.get("img_index") || "", 10);
      const slideIndex = Number.isFinite(slideIdxRaw) && slideIdxRaw >= 1 ? slideIdxRaw : null;

      const first = segs[0];
      const firstLower = first.toLowerCase();
      if (["p", "reel", "reels", "tv"].includes(firstLower) && segs[1]) {
        return { mode: "post", shortcode: segs[1], slideIndex, username: null };
      }
      if (
        segs.length >= 3 &&
        ["p", "reel", "reels", "tv"].includes(segs[1].toLowerCase()) &&
        segs[2]
      ) {
        return { mode: "post", shortcode: segs[2], slideIndex, username: first };
      }
      if (
        first.length <= 30 &&
        /^[A-Za-z0-9._]+$/.test(first) &&
        !RESERVED_SEGMENTS.has(firstLower)
      ) {
        const sub = (segs[1] || "").toLowerCase();
        if (!sub || sub === "reels" || sub === "tagged") {
          return { mode: "profile", username: first, tab: sub || "posts" };
        }
      }
    } catch (_) {}
    return null;
  }

  function shortcodeToMediaId(shortcode) {
    const trimmed = String(shortcode || "").trim().slice(0, 11);
    if (!trimmed) return null;
    let id = 0n;
    for (let i = 0; i < trimmed.length; i += 1) {
      const pos = IG_ALPHABET.indexOf(trimmed[i]);
      if (pos < 0) return null;
      id = id * 64n + BigInt(pos);
    }
    return id > 0n ? id.toString() : null;
  }

  function formatUnixYmd(tsSecs) {
    if (!tsSecs || !Number.isFinite(tsSecs) || tsSecs <= 0) return "00000000";
    const d = new Date(tsSecs * 1000);
    const yyyy = d.getUTCFullYear();
    const mm = String(d.getUTCMonth() + 1).padStart(2, "0");
    const dd = String(d.getUTCDate()).padStart(2, "0");
    return `${yyyy}${mm}${dd}`;
  }

  function inferExtFromUrl(rawUrl, isVideo) {
    if (isVideo) return "mp4";
    try {
      const u = new URL(rawUrl);
      const last = (u.pathname.split("/").pop() || "").toLowerCase();
      const dot = last.lastIndexOf(".");
      if (dot > 0) {
        const ext = last.slice(dot + 1);
        if (["jpg", "jpeg", "png", "webp", "heic", "mp4"].includes(ext)) {
          return ext === "jpeg" ? "jpg" : ext;
        }
      }
    } catch (_) {}
    return "jpg";
  }

  function pickBestVideoUrl(node) {
    let bestUrl = "";
    let bestArea = -1;
    if (Array.isArray(node?.video_versions)) {
      for (const v of node.video_versions) {
        if (!v?.url) continue;
        const area = Number(v.width || 0) * Number(v.height || 0);
        if (area > bestArea) {
          bestArea = area;
          bestUrl = v.url;
        }
      }
    }
    if (!bestUrl && typeof node?.video_url === "string" && node.video_url) {
      bestUrl = node.video_url;
    }
    return bestUrl || null;
  }

  function pickBestImageUrl(node) {
    let bestUrl = "";
    let bestArea = -1;
    if (Array.isArray(node?.image_versions2?.candidates)) {
      for (const c of node.image_versions2.candidates) {
        if (!c?.url) continue;
        const area = Number(c.width || 0) * Number(c.height || 0);
        if (area > bestArea) {
          bestArea = area;
          bestUrl = c.url;
        }
      }
    }
    if (Array.isArray(node?.display_resources)) {
      for (const r of node.display_resources) {
        if (!r?.src) continue;
        const area = Number(r.config_width || 0) * Number(r.config_height || 0);
        if (area > bestArea) {
          bestArea = area;
          bestUrl = r.src;
        }
      }
    }
    if (!bestUrl && typeof node?.display_url === "string" && node.display_url) {
      bestUrl = node.display_url;
    }
    if (!bestUrl && typeof node?.thumbnail_src === "string" && node.thumbnail_src) {
      bestUrl = node.thumbnail_src;
    }
    return bestUrl || null;
  }

  function isVideoNode(node) {
    if (!node || typeof node !== "object") return false;
    if (node.media_type === 2 || node.is_video === true) return true;
    if (node.product_type === "clips") return true;
    const tn = String(node.__typename || "");
    return tn === "GraphVideo" || tn === "XDTGraphVideo";
  }

  function parseIgMediaNode(node) {
    if (!node || typeof node !== "object") return null;
    const shortcode = String(node.code || node.shortcode || "").trim();
    if (!shortcode || !/^[A-Za-z0-9_-]{5,64}$/.test(shortcode)) return null;

    const hasMediaSignal =
      node.image_versions2 ||
      node.video_versions ||
      node.carousel_media ||
      node.edge_sidecar_to_children ||
      node.display_url ||
      node.video_url ||
      node.media_type != null ||
      node.__typename;
    if (!hasMediaSignal) return null;

    let pk = String(node.pk || node.id || "").split("_")[0].trim();
    if (!/^\d+$/.test(pk)) pk = "";

    const username = node.user?.username || node.owner?.username || null;
    const coauthors = [];
    for (const arr of [node.coauthor_producers, node.invited_coauthor_producers]) {
      if (Array.isArray(arr)) {
        for (const u of arr) {
          if (u?.username) coauthors.push(String(u.username));
        }
      }
    }
    const takenAt =
      Number(node.taken_at || node.taken_at_timestamp || 0) || null;

    const slides = [];
    let needsVideoHydration = false;

    const carouselChildren = Array.isArray(node.carousel_media)
      ? node.carousel_media
      : Array.isArray(node.edge_sidecar_to_children?.edges)
        ? node.edge_sidecar_to_children.edges.map((e) => e?.node || e)
        : null;

    if (carouselChildren && carouselChildren.length > 0) {
      for (const child of carouselChildren) {
        if (!child || typeof child !== "object") continue;
        if (isVideoNode(child)) {
          const vUrl = pickBestVideoUrl(child);
          if (vUrl) {
            slides.push({ url: vUrl, isVideo: true, ext: "mp4" });
          } else {
            needsVideoHydration = true;
            const fallbackImg = pickBestImageUrl(child);
            if (fallbackImg) {
              slides.push({
                url: fallbackImg,
                isVideo: false,
                ext: inferExtFromUrl(fallbackImg, false),
              });
            }
          }
        } else {
          const iUrl = pickBestImageUrl(child);
          if (iUrl) {
            slides.push({
              url: iUrl,
              isVideo: false,
              ext: inferExtFromUrl(iUrl, false),
            });
          }
        }
      }
    } else if (isVideoNode(node)) {
      const vUrl = pickBestVideoUrl(node);
      if (vUrl) {
        slides.push({ url: vUrl, isVideo: true, ext: "mp4" });
      } else {
        needsVideoHydration = true;
        const previewImg = pickBestImageUrl(node);
        if (previewImg) {
          slides.push({
            url: previewImg,
            isVideo: false,
            ext: inferExtFromUrl(previewImg, false),
          });
        }
      }
    } else {
      const iUrl = pickBestImageUrl(node);
      if (iUrl) {
        slides.push({
          url: iUrl,
          isVideo: false,
          ext: inferExtFromUrl(iUrl, false),
        });
      }
    }

    if (slides.length === 0 && !needsVideoHydration) return null;

    return {
      shortcode,
      pk: pk || null,
      username,
      coauthors,
      takenAt,
      slides,
      needsVideoHydration,
    };
  }

  function postMatchesProfile(post, targetUsername, tab) {
    if (tab === "tagged") return true;
    if (!post.username) return true;
    const lower = targetUsername.toLowerCase();
    if (post.username.toLowerCase() === lower) return true;
    return post.coauthors.some((c) => c.toLowerCase() === lower);
  }

  function expandPostToFiles(post, fallbackUsername, filter) {
    const owner = post.username || fallbackUsername || "instagram";
    const datePrefix = formatUnixYmd(post.takenAt);
    const multi = post.slides.length > 1;
    const out = [];

    for (let idx = 0; idx < post.slides.length; idx += 1) {
      const slide = post.slides[idx];
      if (filter === "image" && slide.isVideo) continue;
      if (filter === "video" && !slide.isVideo) continue;
      const numPart = multi ? `_${String(idx + 1).padStart(2, "0")}` : "";
      const filename = `${owner}_${datePrefix}_${post.shortcode}${numPart}.${slide.ext}`;
      out.push({
        url: slide.url,
        filename,
        shortcode: post.shortcode,
        is_video: Boolean(slide.isVideo),
        headers: {
          "User-Agent": navigator.userAgent,
          Referer: "https://www.instagram.com/",
        },
      });
    }
    return out;
  }

  function walkBootstrapJson(val, targetUsername, boot, seenCodes, depth) {
    if (!val || typeof val !== "object" || depth > 18) return;
    if (Array.isArray(val)) {
      for (const item of val) {
        walkBootstrapJson(item, targetUsername, boot, seenCodes, depth + 1);
      }
      return;
    }

    for (const [k, v] of Object.entries(val)) {
      if (
        k.startsWith("__relay_internal__pv__") &&
        (typeof v === "boolean" || typeof v === "number" || typeof v === "string")
      ) {
        boot.pvFlags[k] = v;
      }
    }

    if (
      typeof val.username === "string" &&
      val.username.toLowerCase() === targetUsername.toLowerCase()
    ) {
      const rawUid = String(val.pk || val.id || "").trim();
      if (/^\d+$/.test(rawUid)) boot.userId = rawUid;
      // IMPORTANT: Never pass `null` to `Number(...)` because `Number(null) === 0` in JS!
      const rawCnt =
        val.edge_owner_to_timeline_media?.count ?? val.media_count;
      if (typeof rawCnt === "number" && Number.isFinite(rawCnt) && rawCnt >= 0) {
        if (rawCnt > 0 || boot.totalPosts == null) {
          boot.totalPosts = rawCnt;
        }
      }
      if (typeof val.is_private === "boolean") boot.isPrivate = val.is_private;
      if (typeof val.followed_by_viewer === "boolean") {
        boot.followedByViewer = val.followed_by_viewer;
      }
    }

    const conn =
      val.xdt_api__v1__feed__user_timeline_graphql_connection ||
      val.edge_owner_to_timeline_media;
    if (conn?.page_info) {
      if (typeof conn.page_info.has_next_page === "boolean") {
        boot.hasNextPage = conn.page_info.has_next_page;
      }
      if (
        typeof conn.page_info.end_cursor === "string" &&
        conn.page_info.end_cursor
      ) {
        boot.endCursor = conn.page_info.end_cursor;
      }
    }

    const post = parseIgMediaNode(val);
    if (post) {
      if (
        postMatchesProfile(post, targetUsername, "posts") &&
        !seenCodes.has(post.shortcode)
      ) {
        seenCodes.add(post.shortcode);
        boot.initialPosts.push(post);
      }
      // Never recurse into carousel children!
      return;
    }

    for (const child of Object.values(val)) {
      walkBootstrapJson(child, targetUsername, boot, seenCodes, depth + 1);
    }
  }

  function findPostByShortcodeInTree(val, targetShortcode, depth) {
    if (!val || typeof val !== "object" || depth > 18) return null;
    if (Array.isArray(val)) {
      for (const item of val) {
        const hit = findPostByShortcodeInTree(item, targetShortcode, depth + 1);
        if (hit) return hit;
      }
      return null;
    }
    const post = parseIgMediaNode(val);
    if (post && post.shortcode === targetShortcode) {
      return post;
    }
    for (const child of Object.values(val)) {
      const hit = findPostByShortcodeInTree(child, targetShortcode, depth + 1);
      if (hit) return hit;
    }
    return null;
  }

  function extractConnectionPostsAndCursor(json, targetUsername, tab) {
    const posts = [];
    const seen = new Set();
    const conn =
      json?.data?.xdt_api__v1__feed__user_timeline_graphql_connection ||
      json?.data?.xdt_api__v1__clips__user__connection_v2 ||
      json?.data?.xdt_api__v1__usertags__user_id__feed_connection ||
      json?.data?.user?.edge_owner_to_timeline_media;

    let hasNext = false;
    let endCursor = null;

    if (conn) {
      if (Array.isArray(conn.edges)) {
        for (const edge of conn.edges) {
          const target = edge?.node || edge;
          const p = parseIgMediaNode(target);
          if (p && postMatchesProfile(p, targetUsername, tab) && !seen.has(p.shortcode)) {
            seen.add(p.shortcode);
            posts.push(p);
          }
        }
      }
      if (conn.page_info) {
        hasNext = Boolean(conn.page_info.has_next_page);
        if (
          typeof conn.page_info.end_cursor === "string" &&
          conn.page_info.end_cursor
        ) {
          endCursor = conn.page_info.end_cursor;
        }
      }
    }
    return { posts, hasNext, endCursor };
  }

  function sleep(ms) {
    return new Promise((r) => setTimeout(r, ms));
  }

  function buildApiHeaders(tokens, refererUrl) {
    const h = {
      Accept: "*/*",
      "X-IG-App-ID": observedAppId || IG_DEFAULT_APP_ID,
      "X-ASBD-ID": IG_ASBD_ID,
      "X-IG-WWW-Claim": getWwwClaim(),
      "X-Requested-With": "XMLHttpRequest",
    };
    const csrf = tokens.csrftoken || readCookie("csrftoken");
    if (csrf) h["X-CSRFToken"] = csrf;
    if (tokens.lsd) h["X-FB-LSD"] = tokens.lsd;
    if (refererUrl) h.__referer = refererUrl;
    return h;
  }

  async function igFetchJson(url, options, refererUrl) {
    if (!rawFetch) throw new Error("瀏覽器不支援 fetch");
    const hdrs = { ...(options?.headers || {}) };
    delete hdrs.__referer;

    const init = {
      method: options?.method || "GET",
      credentials: "include",
      headers: hdrs,
      referrer: refererUrl || location.href,
    };
    if (options?.body != null) {
      init.body = options.body;
    }

    let resp = await rawFetch(url, init);
    const setClaim = resp.headers?.get?.("x-ig-set-www-claim");
    if (setClaim) latestWwwClaim = setClaim;

    if (resp.status === 429) {
      await sleep(2400);
      hdrs["X-IG-WWW-Claim"] = getWwwClaim();
      resp = await rawFetch(url, init);
      const retryClaim = resp.headers?.get?.("x-ig-set-www-claim");
      if (retryClaim) latestWwwClaim = retryClaim;
    }

    const rawText = await resp.text();
    const cleaned = stripForLoopPrefix(rawText);
    let json = null;
    if (cleaned && (cleaned[0] === "{" || cleaned[0] === "[")) {
      try {
        json = JSON.parse(cleaned);
      } catch (_) {}
    }

    if (
      json?.message === "checkpoint_required" ||
      json?.message === "challenge_required"
    ) {
      const err = new Error(
        "Instagram 要求帳號安全驗證（Checkpoint），請先在網頁上完成驗證後再重試"
      );
      err.isCheckpoint = true;
      throw err;
    }

    return { ok: resp.ok, status: resp.status, json };
  }

  async function hydratePostIfNeeded(post, tokens, refererUrl) {
    if (!post.needsVideoHydration && post.slides.length > 0) return;
    const mid = post.pk || shortcodeToMediaId(post.shortcode);
    if (!mid) return;
    try {
      const { ok, json } = await igFetchJson(
        `https://www.instagram.com/api/v1/media/${mid}/info/`,
        { headers: buildApiHeaders(tokens, refererUrl) },
        refererUrl
      );
      const first = ok && Array.isArray(json?.items) ? json.items[0] : null;
      const hydrated = first ? parseIgMediaNode(first) : null;
      if (hydrated && hydrated.slides.length > 0) {
        post.slides = hydrated.slides;
        post.needsVideoHydration = false;
        if (!post.takenAt && hydrated.takenAt) post.takenAt = hydrated.takenAt;
        if (!post.username && hydrated.username) post.username = hydrated.username;
      }
    } catch (_) {}
  }

  async function resolveDocIdFromBundles(tab, tokens) {
    if (tab === "posts" && tokens.postsDocId) return tokens.postsDocId;
    if (tab === "reels" && tokens.reelsDocId) return tokens.reelsDocId;
    if (tab === "tagged" && tokens.taggedDocId) return tokens.taggedDocId;

    const scripts = Array.from(
      document.querySelectorAll('script[src*="/rsrc.php/"]')
    )
      .map((s) => s.src)
      .filter((u) => u && u.includes(".js"))
      .slice(0, 42);

    const reOp =
      /__d\("([A-Za-z0-9_]*PolarisProfile(?:Posts|Reels|Tagged)[A-Za-z0-9_]*_instagramRelayOperation)"[^;]{0,200}?exports\s*=\s*"(\d{10,26})"/g;
    const reParam =
      /id\s*:\s*"(\d{10,26})"\s*,\s*metadata\s*:\s*\{[^}]{0,120}\}\s*,\s*name\s*:\s*"(PolarisProfile(?:Posts|Reels|Tagged)[A-Za-z0-9_]*)"/g;
    const rePv = /__relay_internal__pv__[A-Za-z0-9_]+/g;

    for (let i = 0; i < scripts.length; i += 6) {
      const slice = scripts.slice(i, i + 6);
      const texts = await Promise.all(
        slice.map((u) =>
          rawFetch(u)
            .then((r) => (r.ok ? r.text() : ""))
            .catch(() => "")
        )
      );
      for (const js of texts) {
        if (!js || !js.includes("PolarisProfile")) continue;
        let m;
        reOp.lastIndex = 0;
        while ((m = reOp.exec(js)) !== null) {
          recordObservedDocId(m[1], m[2], "");
        }
        reParam.lastIndex = 0;
        while ((m = reParam.exec(js)) !== null) {
          recordObservedDocId(m[2], m[1], "");
        }
        if (js.includes("PolarisProfilePosts")) {
          rePv.lastIndex = 0;
          while ((m = rePv.exec(js)) !== null) {
            if (!(m[0] in observedPvFlags)) observedPvFlags[m[0]] = true;
          }
        }
      }
      if (tab === "posts" && observedDocIds.posts) return observedDocIds.posts;
      if (tab === "reels" && observedDocIds.reels) return observedDocIds.reels;
      if (tab === "tagged" && observedDocIds.tagged) return observedDocIds.tagged;
    }
    return null;
  }

  function parseMissingGraphqlVars(jsonResp) {
    const errors = jsonResp?.errors;
    if (!Array.isArray(errors)) return null;
    const patches = {};
    let found = false;
    for (const err of errors) {
      const msg = String(err?.message || "");
      if (
        msg.includes("was not provided") ||
        msg.includes("missing_required_variable_value")
      ) {
        const m = /\$([A-Za-z0-9_]+)/.exec(msg);
        if (m) {
          const varName = m[1];
          if (/type\s+["']?(?:Int|Float)/i.test(msg)) {
            patches[varName] = 0;
          } else if (/type\s+["']?String/i.test(msg)) {
            patches[varName] = "";
          } else {
            patches[varName] = true;
          }
          found = true;
        }
      }
    }
    return found ? patches : null;
  }

  function sendStepAndWaitAck(kind, payload) {
    const ackId = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        pendingAcks.delete(ackId);
        resolve({ cancelled: false });
      }, 15000);
      pendingAcks.set(ackId, (res) => {
        clearTimeout(timer);
        resolve(res || { cancelled: false });
      });
      postToIsolated(kind, { ackId, ...payload });
    });
  }

  // ---- Main In-Tab Non-Scrolling Crawl Runner ----
  async function runInTabCrawl({ jobId, url, filter }) {
    const route = parseRoute(url || location.href);
    if (!route) {
      postToIsolated("crawl_done", {
        jobId,
        error: "請在 Instagram 個人主頁（instagram.com/{username}/）或貼文頁面執行",
      });
      return;
    }

    const job = { id: jobId, aborted: false };
    activeJob = job;
    const isAborted = () => job.aborted || activeJob !== job;

    const tokens = probeInMemoryRelayModules();
    const mediaFilter = filter || "all";

    try {
      // ======== Mode A: Single Post / Reel (`/p/{shortcode}/`, `/reel/{shortcode}/`) ========
      if (route.mode === "post") {
        const shortcode = route.shortcode;
        const referer = `https://www.instagram.com/p/${shortcode}/`;
        let post = null;

        // 1. Check cached API responses & inline SSR scripts first
        for (const entry of recentApiPayloads) {
          post = findPostByShortcodeInTree(entry.data, shortcode, 0);
          if (post && !post.needsVideoHydration && post.slides.length > 0) break;
        }
        if (!post) {
          const scripts = document.querySelectorAll('script[type="application/json"]');
          for (const s of scripts) {
            const txt = s.textContent || "";
            if (!txt || !txt.includes(shortcode)) continue;
            try {
              post = findPostByShortcodeInTree(JSON.parse(txt), shortcode, 0);
              if (post) break;
            } catch (_) {}
          }
        }

        // 2. Authenticated `/api/v1/media/{media_id}/info/`
        if (!post || post.needsVideoHydration || post.slides.length === 0) {
          const mid = post?.pk || shortcodeToMediaId(shortcode);
          if (mid) {
            const { ok, json } = await igFetchJson(
              `https://www.instagram.com/api/v1/media/${mid}/info/`,
              { headers: buildApiHeaders(tokens, referer) },
              referer
            );
            const first = ok && Array.isArray(json?.items) ? json.items[0] : null;
            const parsed = first ? parseIgMediaNode(first) : null;
            if (parsed && parsed.slides.length > 0) post = parsed;
          }
        }

        // 3. Relay `PolarisPostActionLoadPostQueryQuery` fallback
        if ((!post || post.slides.length === 0) && tokens.postSingleDocId) {
          const body = new URLSearchParams();
          body.set("av", tokens.dsUserId || "0");
          body.set("__d", "www");
          body.set("__user", "0");
          body.set("__a", "1");
          body.set("fb_api_caller_class", "RelayModern");
          body.set("fb_api_req_friendly_name", "PolarisPostActionLoadPostQueryQuery");
          body.set(
            "variables",
            JSON.stringify({
              shortcode,
              fetch_comment_count: 2,
              fetch_tagged_user_count: null,
              parent_comment_count: 2,
              child_comment_count: 1,
              fetch_like_count: 10,
              has_threaded_comments: true,
            })
          );
          body.set("doc_id", tokens.postSingleDocId);
          if (tokens.lsd) body.set("lsd", tokens.lsd);
          if (tokens.fb_dtsg) body.set("fb_dtsg", tokens.fb_dtsg);

          const gqlHeaders = {
            ...buildApiHeaders(tokens, referer),
            "Content-Type": "application/x-www-form-urlencoded",
            "X-FB-Friendly-Name": "PolarisPostActionLoadPostQueryQuery",
          };
          const { ok, json } = await igFetchJson(
            "https://www.instagram.com/graphql/query",
            { method: "POST", headers: gqlHeaders, body: body.toString() },
            referer
          );
          if (ok && json) {
            const target =
              json?.data?.xdt_shortcode_media || json?.data?.shortcode_media;
            const parsed = target ? parseIgMediaNode(target) : null;
            if (parsed && parsed.slides.length > 0) post = parsed;
          }
        }

        if (!post || post.slides.length === 0) {
          throw new Error(
            `無法讀取貼文 (${shortcode})，請確認您的帳號有權限瀏覽此貼文`
          );
        }

        await hydratePostIfNeeded(post, tokens, referer);
        const owner = post.username || route.username || shortcode;
        let files = expandPostToFiles(post, owner, mediaFilter);
        if (route.slideIndex && files[route.slideIndex - 1]) {
          files = [files[route.slideIndex - 1]];
        }

        await sendStepAndWaitAck("crawl_begin", {
          jobId,
          username: owner,
          is_profile: false,
          total_posts: 1,
        });
        await sendStepAndWaitAck("crawl_batch", {
          jobId,
          username: owner,
          is_profile: false,
          pages_fetched: 1,
          posts_discovered: 1,
          total_posts: 1,
          files,
        });
        postToIsolated("crawl_done", {
          jobId,
          username: owner,
          pages_fetched: 1,
          posts_discovered: 1,
          total_posts: 1,
          error: null,
        });
        return;
      }

      // ======== Mode B: Full User Profile (`/{username}/`, `/reels/`, `/tagged/`) ========
      const username = route.username;
      const tab = route.tab || "posts";
      const profileReferer = `https://www.instagram.com/${username}/`;

      const boot = {
        userId: null,
        totalPosts: null,
        hasNextPage: null,
        endCursor: null,
        isPrivate: false,
        followedByViewer: null,
        pvFlags: { ...observedPvFlags },
        initialPosts: [],
      };

      const bootSeen = new Set();
      // 1. Harvest passively observed API payloads (covers SPA navigation without reload!)
      for (const entry of recentApiPayloads) {
        walkBootstrapJson(entry.data, username, boot, bootSeen, 0);
      }

      // 2. Scan current DOM SSR JSON ONLY if current location matches target username
      if (location.pathname.toLowerCase().startsWith(`/${username.toLowerCase()}`)) {
        const scripts = document.querySelectorAll('script[type="application/json"]');
        for (const s of scripts) {
          const txt = s.textContent || "";
          if (!txt || txt.length > 8 * 1024 * 1024) continue;
          if (
            txt.includes("image_versions2") ||
            txt.includes("video_versions") ||
            txt.includes("edge_owner_to_timeline_media") ||
            txt.includes("xdt_api__v1__feed__") ||
            txt.toLowerCase().includes(username.toLowerCase())
          ) {
            try {
              walkBootstrapJson(JSON.parse(txt), username, boot, bootSeen, 0);
            } catch (_) {}
          }
        }
      }

      // Query authenticated `web_profile_info` for exact `userId`, `totalPosts`, privacy state & initial timeline
      if (!boot.userId || boot.totalPosts == null || boot.initialPosts.length === 0) {
        try {
          const { ok, json } = await igFetchJson(
            `https://www.instagram.com/api/v1/users/web_profile_info/?username=${encodeURIComponent(username)}`,
            { headers: buildApiHeaders(tokens, profileReferer) },
            profileReferer
          );
          const userObj = ok ? json?.data?.user : null;
          if (userObj) {
            const uid = String(userObj.id || userObj.pk || "").trim();
            if (/^\d+$/.test(uid)) boot.userId = uid;
            if (typeof userObj.is_private === "boolean") {
              boot.isPrivate = userObj.is_private;
            }
            if (typeof userObj.followed_by_viewer === "boolean") {
              boot.followedByViewer = userObj.followed_by_viewer;
            }
            const timeline = userObj.edge_owner_to_timeline_media;
            const rawCnt = timeline?.count ?? userObj.media_count;
            if (
              typeof rawCnt === "number" &&
              Number.isFinite(rawCnt) &&
              rawCnt >= 0
            ) {
              if (rawCnt > 0 || boot.totalPosts == null) {
                boot.totalPosts = rawCnt;
              }
            }
            if (!boot.endCursor && timeline?.page_info?.end_cursor) {
              boot.endCursor = timeline.page_info.end_cursor;
              boot.hasNextPage = Boolean(timeline.page_info.has_next_page);
            }
            if (boot.initialPosts.length === 0 && Array.isArray(timeline?.edges)) {
              for (const edge of timeline.edges) {
                const p = parseIgMediaNode(edge?.node || edge);
                if (p && !bootSeen.has(p.shortcode)) {
                  bootSeen.add(p.shortcode);
                  boot.initialPosts.push(p);
                }
              }
            }
          }
        } catch (err) {
          if (err?.isCheckpoint) throw err;
        }
      }

      const beginAck = await sendStepAndWaitAck("crawl_begin", {
        jobId,
        username,
        is_profile: true,
        total_posts: tab === "posts" ? boot.totalPosts : null,
      });
      if (beginAck?.cancelled || isAborted()) return;

      if (
        boot.isPrivate &&
        boot.followedByViewer === false &&
        boot.initialPosts.length === 0
      ) {
        throw new Error(
          `@${username} 為私人帳號，您目前登入的帳號尚未追蹤通過，無法存取其貼文`
        );
      }

      const seenCodes = new Set();
      let pagesFetched = 0;
      let postsDiscovered = 0;

      const reachedKnownEnd = () =>
        tab === "posts" &&
        boot.totalPosts != null &&
        boot.totalPosts > 0 &&
        postsDiscovered >= boot.totalPosts;

      const flushPosts = async (batch, pageInc) => {
        const fresh = [];
        for (const p of batch) {
          if (isAborted()) break;
          if (seenCodes.has(p.shortcode)) continue;
          seenCodes.add(p.shortcode);
          await hydratePostIfNeeded(p, tokens, profileReferer);
          postsDiscovered += 1;
          fresh.push(p);
        }
        if (pageInc > 0) pagesFetched += pageInc;
        if (fresh.length > 0 || pageInc > 0) {
          const files = [];
          for (const p of fresh) {
            files.push(...expandPostToFiles(p, username, mediaFilter));
          }
          if (files.length > 0 || pagesFetched === 1) {
            const ack = await sendStepAndWaitAck("crawl_batch", {
              jobId,
              username,
              is_profile: true,
              pages_fetched: pagesFetched,
              posts_discovered: postsDiscovered,
              total_posts: tab === "posts" ? boot.totalPosts : null,
              files,
            });
            if (ack?.cancelled) {
              job.aborted = true;
            }
          }
        }
      };

      // Emit SSR / web_profile_info Page 1 immediately for instant download start
      if (tab === "posts" && boot.initialPosts.length > 0) {
        await flushPosts(boot.initialPosts, 1);
      }

      let exhaustedCleanly =
        tab === "posts" &&
        boot.initialPosts.length > 0 &&
        boot.hasNextPage === false &&
        (boot.totalPosts == null || postsDiscovered >= boot.totalPosts);

      // ---- Engine 1: Relay `doc_id` GraphQL Cursor Pagination (`POST /graphql/query`) ----
      // Continues directly from `boot.endCursor` and includes collaborative / co-authored posts!
      if (!isAborted() && !exhaustedCleanly && !reachedKnownEnd()) {
        const docId = await resolveDocIdFromBundles(tab, tokens);
        if (docId) {
          const pvFlags = {
            __relay_internal__pv__PolarisIsLoggedInrelayprovider: Boolean(
              tokens.dsUserId || readCookie("ds_user_id")
            ),
            __relay_internal__pv__PolarisShareSheetV3relayprovider: true,
            __relay_internal__pv__PolarisFeedShareMenurelayprovider: true,
            __relay_internal__pv__PolarisMultiCaptionCarouselEnabledrelayprovider: true,
            ...observedPvFlags,
            ...boot.pvFlags,
          };
          const friendlyName =
            tab === "reels"
              ? "PolarisProfileReelsTabContentQuery_connection"
              : tab === "tagged"
                ? "PolarisProfileTaggedTabContentQuery_connection"
                : "PolarisProfilePostsTabContentQuery_connection";

          let cursor =
            tab === "posts" && postsDiscovered > 0 ? boot.endCursor : null;
          const gqlSeen = new Set();

          for (let page = 0; page < MAX_CRAWL_PAGES; page += 1) {
            if (isAborted() || reachedKnownEnd()) break;
            if (tab === "reels" && !boot.userId) break;

            let pageJson = null;
            for (let retry = 0; retry < 6; retry += 1) {
              const vars = {
                after: cursor || null,
                before: null,
                first: 12,
              };
              if (tab === "reels") {
                vars.data = {
                  include_feed_video: true,
                  page_size: 12,
                  target_user_id: boot.userId || "",
                };
              } else if (tab === "tagged") {
                vars.user_id = boot.userId || "";
                vars.count = 12;
              } else {
                vars.data = {
                  count: 12,
                  include_reel_media_seen_timestamp: true,
                  include_relationship_info: true,
                  latest_besties_reel_media: true,
                  latest_reel_media: true,
                };
                vars.username = username;
                Object.assign(vars, pvFlags);
              }

              const form = new URLSearchParams();
              form.set("av", tokens.dsUserId || "0");
              form.set("__d", "www");
              form.set("__user", "0");
              form.set("__a", "1");
              form.set("fb_api_caller_class", "RelayModern");
              form.set("fb_api_req_friendly_name", friendlyName);
              form.set("variables", JSON.stringify(vars));
              form.set("server_timestamps", "true");
              form.set("doc_id", docId);
              if (tokens.lsd) form.set("lsd", tokens.lsd);
              if (tokens.fb_dtsg) form.set("fb_dtsg", tokens.fb_dtsg);

              const { ok, json } = await igFetchJson(
                "https://www.instagram.com/graphql/query",
                {
                  method: "POST",
                  headers: {
                    ...buildApiHeaders(tokens, profileReferer),
                    "Content-Type": "application/x-www-form-urlencoded",
                    "X-FB-Friendly-Name": friendlyName,
                  },
                  body: form.toString(),
                },
                profileReferer
              );
              if (!ok || !json) break;

              const missingVars = parseMissingGraphqlVars(json);
              if (missingVars && retry < 5) {
                Object.assign(pvFlags, missingVars);
                continue;
              }
              pageJson = json;
              break;
            }

            if (!pageJson) break;
            const { posts, hasNext, endCursor } = extractConnectionPostsAndCursor(
              pageJson,
              username,
              tab
            );
            let newInGql = 0;
            for (const p of posts) {
              if (!gqlSeen.has(p.shortcode)) {
                gqlSeen.add(p.shortcode);
                newInGql += 1;
              }
            }
            if (posts.length === 0 && !hasNext) {
              if (
                page > 0 &&
                (boot.totalPosts == null || postsDiscovered >= boot.totalPosts)
              ) {
                exhaustedCleanly = true;
              }
              break;
            }
            await flushPosts(posts, 1);

            if (!hasNext || !endCursor || endCursor === cursor || newInGql === 0) {
              if (
                !hasNext &&
                posts.length > 0 &&
                (boot.totalPosts == null || postsDiscovered >= boot.totalPosts)
              ) {
                exhaustedCleanly = true;
              }
              break;
            }
            cursor = endCursor;
            await sleep(460);
          }
        }
      }

      // ---- Engine 2: Authenticated REST v1 Pagination (`/api/v1/feed/user/`, `/clips/user/`, `/usertags/`) ----
      // Sweeps full user feed with native `carousel_media` + `video_versions` if Engine 1 stopped early or missed any!
      if (!isAborted() && !exhaustedCleanly && !reachedKnownEnd()) {
        if (tab === "reels" && boot.userId) {
          let maxId = null;
          const engineSeen = new Set();
          for (let page = 0; page < MAX_CRAWL_PAGES; page += 1) {
            if (isAborted() || reachedKnownEnd()) break;
            const form = new URLSearchParams();
            form.set("target_user_id", boot.userId);
            form.set("page_size", "12");
            form.set("include_feed_video", "true");
            if (maxId) form.set("max_id", maxId);

            const { ok, json } = await igFetchJson(
              "https://www.instagram.com/api/v1/clips/user/",
              {
                method: "POST",
                headers: {
                  ...buildApiHeaders(tokens, profileReferer),
                  "Content-Type": "application/x-www-form-urlencoded",
                },
                body: form.toString(),
              },
              profileReferer
            );
            if (!ok || !json) break;

            const batch = [];
            let newInEngine = 0;
            if (Array.isArray(json.items)) {
              for (const raw of json.items) {
                const node = raw?.media || raw;
                const p = parseIgMediaNode(node);
                if (p) {
                  if (!engineSeen.has(p.shortcode)) {
                    engineSeen.add(p.shortcode);
                    newInEngine += 1;
                  }
                  batch.push(p);
                }
              }
            }
            await flushPosts(batch, 1);
            const more = Boolean(json?.paging_info?.more_available);
            const next = json?.paging_info?.max_id
              ? String(json.paging_info.max_id)
              : null;
            if (!more || !next || next === maxId || newInEngine === 0) break;
            maxId = next;
            await sleep(460);
          }
        } else if (tab === "tagged" && boot.userId) {
          let maxId = null;
          const engineSeen = new Set();
          for (let page = 0; page < MAX_CRAWL_PAGES; page += 1) {
            if (isAborted() || reachedKnownEnd()) break;
            const q = maxId ? `&max_id=${encodeURIComponent(maxId)}` : "";
            const { ok, json } = await igFetchJson(
              `https://www.instagram.com/api/v1/usertags/${boot.userId}/feed/?count=12${q}`,
              { headers: buildApiHeaders(tokens, profileReferer) },
              profileReferer
            );
            if (!ok || !json) break;

            const batch = [];
            let newInEngine = 0;
            if (Array.isArray(json.items)) {
              for (const item of json.items) {
                const p = parseIgMediaNode(item);
                if (p) {
                  if (!engineSeen.has(p.shortcode)) {
                    engineSeen.add(p.shortcode);
                    newInEngine += 1;
                  }
                  batch.push(p);
                }
              }
            }
            await flushPosts(batch, 1);
            const more = Boolean(json.more_available);
            const next = json.next_max_id != null ? String(json.next_max_id) : null;
            if (!more || !next || next === maxId || newInEngine === 0) break;
            maxId = next;
            await sleep(460);
          }
        } else if (tab === "posts") {
          let maxId = null;
          const engineSeen = new Set();
          for (let page = 0; page < MAX_CRAWL_PAGES; page += 1) {
            if (isAborted() || reachedKnownEnd()) break;
            const base = boot.userId
              ? `https://www.instagram.com/api/v1/feed/user/${boot.userId}/?count=12`
              : `https://www.instagram.com/api/v1/feed/user/${encodeURIComponent(username)}/username/?count=12`;
            const feedUrl = maxId
              ? `${base}&max_id=${encodeURIComponent(maxId)}`
              : base;

            const { ok, json } = await igFetchJson(
              feedUrl,
              { headers: buildApiHeaders(tokens, profileReferer) },
              profileReferer
            );
            if (!ok || !json) break;

            if (!boot.userId && json?.user?.pk) {
              boot.userId = String(json.user.pk);
            }

            const batch = [];
            let newInEngine = 0;
            if (Array.isArray(json.items)) {
              for (const item of json.items) {
                const p = parseIgMediaNode(item);
                if (p && postMatchesProfile(p, username, tab)) {
                  if (!engineSeen.has(p.shortcode)) {
                    engineSeen.add(p.shortcode);
                    newInEngine += 1;
                  }
                  batch.push(p);
                }
              }
            }
            const inc = page === 0 && pagesFetched > 0 ? 0 : 1;
            await flushPosts(batch, inc);

            const more = Boolean(json.more_available);
            const next = json.next_max_id != null ? String(json.next_max_id) : null;
            if (!more || !next || next === maxId || newInEngine === 0) break;
            maxId = next;
            await sleep(460);
          }
        }
      }

      if (isAborted()) return;

      if (postsDiscovered === 0 && boot.totalPosts !== 0) {
        const loggedIn = Boolean(tokens.dsUserId || readCookie("ds_user_id"));
        throw new Error(
          loggedIn
            ? `無法取得 @${username} 的貼文列表（帳號可能受年齡/地區或私人權限限制）`
            : `請先在此瀏覽器登入 Instagram 帳號後再點擊一鍵下載`
        );
      }

      postToIsolated("crawl_done", {
        jobId,
        username,
        pages_fetched: Math.max(1, pagesFetched),
        posts_discovered: postsDiscovered,
        total_posts: tab === "posts" ? boot.totalPosts : null,
        error: null,
      });
    } catch (err) {
      if (isAborted()) return;
      postToIsolated("crawl_done", {
        jobId,
        username: route.username || route.shortcode || "instagram",
        error: err?.message || "Instagram 貼文抓取失敗",
      });
    }
  }

  function scanSsrAndPublishTokens() {
    const tokens = probeInMemoryRelayModules();
    postToIsolated("page_tokens", { tokens });
  }

  if (document.readyState === "loading") {
    window.addEventListener(
      "DOMContentLoaded",
      () => {
        scanSsrAndPublishTokens();
        setTimeout(scanSsrAndPublishTokens, 1000);
      },
      { once: true }
    );
  } else {
    scanSsrAndPublishTokens();
  }

  if (window.__TDM_RS_CMD_HANDLER__) {
    window.removeEventListener("message", window.__TDM_RS_CMD_HANDLER__);
  }

  const cmdHandler = (event) => {
    if (event.source !== window || event.origin !== window.location.origin) return;
    const data = event.data;
    if (!data || data.source !== "tdm-rs-ig-cmd") return;

    if (data.cmd === "scan_ssr") {
      scanSsrAndPublishTokens();
      return;
    }
    if (data.cmd === "ping_hook") {
      postToIsolated("hook_pong", {
        version: HOOK_VERSION,
        tokens: probeInMemoryRelayModules(),
      });
      return;
    }
    if (data.cmd === "start_crawl") {
      void runInTabCrawl({
        jobId: data.jobId || String(Date.now()),
        url: data.url || location.href,
        filter: data.filter || "all",
      });
      return;
    }
    if (data.cmd === "stop_crawl") {
      if (activeJob) activeJob.aborted = true;
      return;
    }
    if (data.cmd === "crawl_ack" && data.ackId) {
      const fn = pendingAcks.get(data.ackId);
      if (fn) {
        pendingAcks.delete(data.ackId);
        fn({ cancelled: Boolean(data.cancelled) });
      }
    }
  };

  window.__TDM_RS_CMD_HANDLER__ = cmdHandler;
  window.addEventListener("message", cmdHandler);
})();
