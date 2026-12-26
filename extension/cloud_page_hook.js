// TDM-RS Cloud Page Hook (Apache-2.0-NC / De-Claude)
// Runs passively in MAIN world on supported cloud-drive web pages to observe
// JSON responses from the page's own file-list and download-URL API calls.
// Never mutates page requests or sends data to external servers.

(function () {
  if (window.__TDM_RS_CLOUD_HOOK__) return;
  window.__TDM_RS_CLOUD_HOOK__ = true;

  const INTERESTING_PATTERNS = [
    // Baidu
    "/api/list",
    "/api/search",
    "/share/list",
    "/api/filemetas",
    "/xpan/multimedia",
    // Aliyun
    "/adrive/v3/file/list",
    "/adrive/v2/file/list",
    "/file/get_download_url",
    "/file/get_share_link_download_url",
    // Quark & UC
    "/clouddrive/file/sort",
    "/clouddrive/file/search",
    "/clouddrive/file/download",
    "/clouddrive/share/sharepage/detail",
    // 123pan
    "/b/api/file/list",
    "/b/api/share/get",
    "/b/api/file/download_info",
    "/b/api/share/download/info",
    // Tianyi
    "listFiles",
    "listShareDir",
    "getFileDownloadUrl",
    // China Mobile (139)
    "getDisk",
    "downloadRequest",
    "getDownloadUrl",
    "batchDownload",
    // Xunlei
    "api-pan.xunlei.com/drive/v1/files",
    // Guangya
    "guangyapan",
    "/file/list",
    "/file/download",
  ];

  function isInterestingUrl(urlStr) {
    if (!urlStr || typeof urlStr !== "string") return false;
    return INTERESTING_PATTERNS.some((p) => urlStr.includes(p));
  }

  function extractAuthHeaders(rawHeaders) {
    const out = {};
    if (!rawHeaders) return out;
    const capture = (k, v) => {
      const lower = String(k || "").toLowerCase();
      if (
        lower === "authorization" ||
        lower === "x-captcha-token" ||
        lower === "x-device-id" ||
        lower === "x-client-id"
      ) {
        if (v) out[lower] = String(v);
      }
    };
    if (typeof Headers !== "undefined" && rawHeaders instanceof Headers) {
      rawHeaders.forEach((v, k) => capture(k, v));
    } else if (Array.isArray(rawHeaders)) {
      for (const pair of rawHeaders) {
        if (Array.isArray(pair) && pair.length >= 2) capture(pair[0], pair[1]);
      }
    } else if (typeof rawHeaders === "object") {
      for (const [k, v] of Object.entries(rawHeaders)) capture(k, v);
    }
    return out;
  }

  function emitPayload(url, data, authHeaders) {
    try {
      window.postMessage(
        {
          source: "tdm-rs-cloud-hook",
          url: String(url || ""),
          data,
          authHeaders: authHeaders || {},
        },
        window.location.origin
      );
    } catch (_) {
      // ignore non-cloneable edge cases
    }
  }

  // Passive fetch observer
  const origFetch = window.fetch;
  if (typeof origFetch === "function") {
    window.fetch = function (input, init) {
      const reqUrl =
        typeof input === "string"
          ? input
          : input && typeof input.url === "string"
            ? input.url
            : "";
      const authHeaders = extractAuthHeaders(
        (init && init.headers) || (input && input.headers)
      );
      const promise = origFetch.apply(this, arguments);

      if (isInterestingUrl(reqUrl)) {
        promise
          .then((resp) => {
            if (!resp || !resp.ok) return;
            const ct = (resp.headers.get("content-type") || "").toLowerCase();
            if (!ct.includes("json") && !ct.includes("text")) return;
            resp
              .clone()
              .text()
              .then((txt) => {
                if (!txt || txt.length > 4 * 1024 * 1024) return;
                const parsed = JSON.parse(txt);
                emitPayload(resp.url || reqUrl, parsed, authHeaders);
              })
              .catch(() => {});
          })
          .catch(() => {});
      }
      return promise;
    };
  }

  // Passive XMLHttpRequest observer
  const origOpen = XMLHttpRequest.prototype.open;
  const origSetHeader = XMLHttpRequest.prototype.setRequestHeader;
  const origSend = XMLHttpRequest.prototype.send;

  XMLHttpRequest.prototype.open = function (method, url) {
    this.__tdmUrl = typeof url === "string" ? url : String(url || "");
    this.__tdmHeaders = {};
    return origOpen.apply(this, arguments);
  };

  XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
    if (this.__tdmHeaders && name) {
      const lower = String(name).toLowerCase();
      if (
        lower === "authorization" ||
        lower === "x-captcha-token" ||
        lower === "x-device-id" ||
        lower === "x-client-id"
      ) {
        this.__tdmHeaders[lower] = String(value || "");
      }
    }
    return origSetHeader.apply(this, arguments);
  };

  XMLHttpRequest.prototype.send = function () {
    const reqUrl = this.__tdmUrl || "";
    if (isInterestingUrl(reqUrl)) {
      this.addEventListener("load", () => {
        try {
          if (this.status < 200 || this.status >= 300) return;
          if (this.responseType && this.responseType !== "" && this.responseType !== "text" && this.responseType !== "json") {
            return;
          }
          const data =
            this.responseType === "json"
              ? this.response
              : this.responseText && this.responseText.length <= 4 * 1024 * 1024
                ? JSON.parse(this.responseText)
                : null;
          if (data && typeof data === "object") {
            emitPayload(this.responseURL || reqUrl, data, this.__tdmHeaders);
          }
        } catch (_) {
          // ignore non-JSON responses
        }
      });
    }
    return origSend.apply(this, arguments);
  };
})();
