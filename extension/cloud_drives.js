// TDM-RS Native Cloud Drive Direct-Link Module (Apache-2.0-NC / De-Claude)
// 100% original Shadow-DOM UI and per-provider session resolver.
// Runs in ISOLATED world on supported Chinese cloud-drive pages and delivers
// resolved direct URLs + auth headers straight to TDM-RS (JSON-RPC / Native Host).

(function () {
  if (window.__TDM_RS_CLOUD_UI__) return;
  window.__TDM_RS_CLOUD_UI__ = true;

  const UA = {
    baidu: "pan.baidu.com",
    quark:
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 QuarkPC/6.9.7.761 QuarkCloudDrivePC/6.9.7.761 quark-cloud-drive/2.5.40",
    uc: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) uc-cloud-drive/1.8.8 Chrome/100.0.4896.160 Electron/18.3.5.16-b62cf9c50d Safari/537.36 Channel/ucpan_other_ch",
    pan123:
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) 123pan/3.2.3 Chrome/108.0.5359.215 Electron/22.3.27 Safari/537.36 WebView/1.0",
  };

  function detectProvider(host) {
    const h = host.toLowerCase();
    if (h.endsWith("baidu.com")) return { id: "baidu", name: "百度網盤" };
    if (h.endsWith("alipan.com") || h.endsWith("aliyundrive.com")) {
      return { id: "aliyun", name: "阿里雲盤" };
    }
    if (h.endsWith("quark.cn")) return { id: "quark", name: "夸克網盤" };
    if (h.endsWith("uc.cn")) return { id: "uc", name: "UC 網盤" };
    if (
      h.endsWith("123pan.com") ||
      h.endsWith("123pan.cn") ||
      h.endsWith("123684.com") ||
      h.endsWith("123865.com") ||
      h.endsWith("123952.com") ||
      h.endsWith("123912.com")
    ) {
      return { id: "pan123", name: "123 雲盤" };
    }
    if (h.endsWith("189.cn")) return { id: "tianyi", name: "天翼雲盤" };
    if (h.endsWith("139.com")) return { id: "chinamobile", name: "中國移動雲盤" };
    if (h.endsWith("xunlei.com")) return { id: "xunlei", name: "迅雷雲盤" };
    if (h.endsWith("guangyapan.com")) return { id: "guangya", name: "光鴨雲盤" };
    return null;
  }

  const provider = detectProvider(location.hostname);
  if (!provider) return;

  // In-memory state for detected files in the current tab
  const fileMap = new Map(); // key -> normalized file entry
  const selectedKeys = new Set();
  const capturedAuth = {}; // transient auth headers observed from same-tab requests
  let capturedShareKey = null;
  let capturedSharePwd = "";
  let drawerOpen = false;
  let searchFilter = "";
  let busy = false;
  let refreshing = false;
  let statusText = "瀏覽資料夾即可自動同步清單";
  let statusKind = "idle";

  function formatBytes(bytes) {
    const n = Number(bytes);
    if (!Number.isFinite(n) || n <= 0) return "--";
    const units = ["B", "KB", "MB", "GB", "TB"];
    let val = n;
    let idx = 0;
    while (val >= 1024 && idx < units.length - 1) {
      val /= 1024;
      idx += 1;
    }
    return idx === 0 ? `${Math.round(val)} B` : `${val.toFixed(1)} ${units[idx]}`;
  }

  function upsertFiles(entries, replace = false) {
    if (replace) {
      fileMap.clear();
      selectedKeys.clear();
    }
    for (const item of entries) {
      if (!item || !item.id || !item.name) continue;
      const existing = fileMap.get(item.id);
      fileMap.set(item.id, {
        ...existing,
        ...item,
        directUrl: item.directUrl || existing?.directUrl || null,
      });
    }
    render();
  }

  function parseQueryParam(urlStr, key) {
    try {
      return new URL(urlStr, location.href).searchParams.get(key);
    } catch (_) {
      return null;
    }
  }

  // Normalize API JSON payloads observed from cloud_page_hook.js
  function ingestApiPayload(url, data, authHeaders) {
    if (authHeaders && typeof authHeaders === "object") {
      Object.assign(capturedAuth, authHeaders);
    }
    if (!data || typeof data !== "object") return;

    switch (provider.id) {
      case "baidu": {
        const list = Array.isArray(data.list) ? data.list : null;
        if (list) {
          const files = list
            .filter((f) => Number(f.isdir) === 0 && f.fs_id)
            .map((f) => ({
              id: String(f.fs_id),
              name: f.server_filename || f.filename || `file_${f.fs_id}`,
              size: Number(f.size) || 0,
              directUrl: f.dlink || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, url.includes("/api/list"));
        }
        break;
      }
      case "aliyun": {
        const items = Array.isArray(data.items) ? data.items : null;
        if (items) {
          const files = items
            .filter((f) => f.type === "file" && f.file_id)
            .map((f) => ({
              id: String(f.file_id),
              name: f.name || `file_${f.file_id}`,
              size: Number(f.size) || 0,
              driveId: f.drive_id || null,
              directUrl: f.download_url || f.url || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, url.includes("/file/list"));
        }
        if (data.url && data.file_id) {
          upsertFiles([
            {
              id: String(data.file_id),
              name: data.name || fileMap.get(String(data.file_id))?.name || "aliyun_file",
              size: Number(data.size) || 0,
              directUrl: data.url,
            },
          ]);
        }
        break;
      }
      case "quark":
      case "uc": {
        const list = Array.isArray(data?.data?.list) ? data.data.list : null;
        if (list) {
          const files = list
            .filter((f) => f.file === true && f.fid)
            .map((f) => ({
              id: String(f.fid),
              name: f.file_name || `file_${f.fid}`,
              size: Number(f.size) || 0,
              directUrl: f.download_url || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, url.includes("/file/sort"));
        }
        const dlList = Array.isArray(data?.data) ? data.data : null;
        if (dlList && url.includes("/file/download")) {
          const updates = dlList
            .filter((d) => d.fid && d.download_url)
            .map((d) => ({
              id: String(d.fid),
              name: d.file_name || fileMap.get(String(d.fid))?.name || `file_${d.fid}`,
              size: Number(d.size) || 0,
              directUrl: d.download_url,
            }));
          if (updates.length > 0) upsertFiles(updates, false);
        }
        break;
      }
      case "pan123": {
        const sk = parseQueryParam(url, "shareKey");
        if (sk) capturedShareKey = sk;
        const sp = parseQueryParam(url, "SharePwd");
        if (sp !== null) capturedSharePwd = sp;

        const infoList = Array.isArray(data?.data?.InfoList)
          ? data.data.InfoList
          : null;
        if (infoList) {
          const files = infoList
            .filter((f) => Number(f.Type) === 0 && f.FileId)
            .map((f) => ({
              id: String(f.FileId),
              name: f.FileName || `file_${f.FileId}`,
              size: Number(f.Size) || 0,
              s3KeyFlag: f.S3KeyFlag || "",
              etag: f.Etag || "",
              isShare: Boolean(sk || location.pathname.startsWith("/s/")),
              directUrl: f.DownloadUrl || f.DownloadURL || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, true);
        }
        break;
      }
      case "tianyi": {
        const list = Array.isArray(data?.fileListAO?.fileList)
          ? data.fileListAO.fileList
          : null;
        if (list) {
          const files = list
            .filter((f) => f.id)
            .map((f) => ({
              id: String(f.id),
              name: f.name || `file_${f.id}`,
              size: Number(f.size) || 0,
              directUrl: f.downloadUrl || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, true);
        }
        break;
      }
      case "xunlei": {
        const list = Array.isArray(data?.files) ? data.files : null;
        if (list) {
          const files = list
            .filter((f) => f.kind === "drive#file" && f.id)
            .map((f) => ({
              id: String(f.id),
              name: f.name || `file_${f.id}`,
              size: Number(f.size) || 0,
              directUrl: f.web_content_link || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, true);
        } else if (data?.kind === "drive#file" && data.id) {
          upsertFiles(
            [
              {
                id: String(data.id),
                name: data.name || `file_${data.id}`,
                size: Number(data.size) || 0,
                directUrl: data.web_content_link || null,
                raw: data,
              },
            ],
            false
          );
        }
        break;
      }
      case "chinamobile": {
        const items =
          data?.data?.getDiskResult?.contentList ||
          data?.data?.items ||
          data?.data?.list;
        if (Array.isArray(items)) {
          const files = items
            .filter((f) => f.contentID || f.fileId || f.id)
            .map((f) => ({
              id: String(f.contentID || f.fileId || f.id),
              name: f.contentName || f.name || "cloud_file",
              size: Number(f.contentSize || f.size) || 0,
              directUrl: f.downloadUrl || f.cdnUrl || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, false);
        }
        const dlUrl =
          data?.data?.redrUrl || data?.data?.downloadUrl || data?.data?.cdnUrl;
        if (typeof dlUrl === "string" && dlUrl.startsWith("http")) {
          const id = String(data?.data?.contentID || dlUrl.slice(-16));
          upsertFiles(
            [
              {
                id,
                name: data?.data?.contentName || "139_download",
                size: Number(data?.data?.contentSize) || 0,
                directUrl: dlUrl,
              },
            ],
            false
          );
        }
        break;
      }
      case "guangya": {
        const items = Array.isArray(data?.data?.list)
          ? data.data.list
          : Array.isArray(data?.data)
            ? data.data
            : null;
        if (items) {
          const files = items
            .filter((f) => !f.is_dir && (f.id || f.file_id))
            .map((f) => ({
              id: String(f.id || f.file_id),
              name: f.name || f.file_name || "guangya_file",
              size: Number(f.size) || 0,
              directUrl: f.download_url || f.url || null,
              raw: f,
            }));
          if (files.length > 0) upsertFiles(files, false);
        }
        break;
      }
    }
  }

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.origin !== window.location.origin) return;
    const msg = event.data;
    if (!msg || msg.source !== "tdm-rs-cloud-hook") return;
    ingestApiPayload(msg.url, msg.data, msg.authHeaders);
  });

  // Active folder refresh for providers with clean REST list endpoints
  async function refreshCurrentFolder() {
    try {
      if (provider.id === "baidu") {
        const hashParams = new URLSearchParams(
          location.hash.includes("?") ? location.hash.split("?")[1] : ""
        );
        const dir =
          hashParams.get("path") ||
          new URLSearchParams(location.search).get("path") ||
          "/";
        const resp = await fetch(
          `https://pan.baidu.com/api/list?dir=${encodeURIComponent(dir)}&num=100&order=name&desc=0`,
          { credentials: "include" }
        );
        const json = await resp.json();
        ingestApiPayload("/api/list", json);
        return true;
      }

      if (provider.id === "aliyun") {
        const tokenRaw = localStorage.getItem("token");
        if (!tokenRaw) return false;
        const token = JSON.parse(tokenRaw);
        const driveId = token.default_drive_id || token.resource_drive_id;
        const pathMatch = location.pathname.match(/\/folder\/([a-zA-Z0-9]+)/);
        const parentFileId = pathMatch ? pathMatch[1] : "root";
        const resp = await fetch("https://api.aliyundrive.com/adrive/v3/file/list", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${token.access_token}`,
          },
          body: JSON.stringify({
            drive_id: driveId,
            parent_file_id: parentFileId,
            limit: 100,
            order_by: "name",
            order_direction: "ASC",
          }),
        });
        const json = await resp.json();
        ingestApiPayload("/adrive/v3/file/list", json);
        return true;
      }

      if (provider.id === "quark" || provider.id === "uc") {
        const base =
          provider.id === "quark"
            ? "https://drive-pc.quark.cn/1/clouddrive/file/sort?pr=ucpro&fr=pc"
            : "https://pc-api.uc.cn/1/clouddrive/file/sort?pr=UCBrowser&fr=pc";
        const hashParts = location.hash.split("/").filter(Boolean);
        const lastPart = hashParts[hashParts.length - 1] || "0";
        const pdir = /^[a-f0-9]{16,}$/i.test(lastPart) ? lastPart : "0";
        const resp = await fetch(
          `${base}&pdir_fid=${encodeURIComponent(pdir)}&_page=1&_size=100&_fetch_total=1&_sort=file_type:asc,file_name:asc`,
          { credentials: "include" }
        );
        const json = await resp.json();
        ingestApiPayload("/clouddrive/file/sort", json);
        return true;
      }
    } catch (_) {
      return false;
    }
    return false;
  }

  // Per-provider direct URL resolution using the user's authenticated browser session
  async function resolveDirectDownloads(items) {
    const resolved = [];

    if (provider.id === "baidu") {
      const fsids = items.map((i) => Number(i.id)).filter(Number.isFinite);
      const url = `https://pan.baidu.com/rest/2.0/xpan/multimedia?method=filemetas&dlink=1&fsids=${encodeURIComponent(JSON.stringify(fsids))}`;
      let resp = await fetch(url, { credentials: "include" });
      let json = await resp.json();
      if (!Array.isArray(json.list) || json.list.length === 0) {
        resp = await fetch(
          `https://pan.baidu.com/api/filemetas?dlink=1&target=${encodeURIComponent(JSON.stringify(fsids))}`,
          { credentials: "include" }
        );
        json = await resp.json();
      }
      const list = Array.isArray(json.list) ? json.list : Array.isArray(json.info) ? json.info : [];
      for (const meta of list) {
        if (!meta.dlink) continue;
        resolved.push({
          url: meta.dlink,
          filename: meta.filename || meta.server_filename || `baidu_${meta.fs_id}`,
          headers: {
            "User-Agent": UA.baidu,
            Referer: "https://pan.baidu.com/",
          },
          cookieUrls: ["https://pan.baidu.com/", "https://d.pcs.baidu.com/"],
        });
      }
      return resolved;
    }

    if (provider.id === "aliyun") {
      const tokenRaw = localStorage.getItem("token");
      const token = tokenRaw ? JSON.parse(tokenRaw) : null;
      const accessToken =
        token?.access_token ||
        (capturedAuth.authorization || "").replace(/^Bearer\s+/i, "");
      if (!accessToken) {
        throw new Error("未偵測到阿里雲盤登入 Token，請確認已登入網頁。");
      }
      const defaultDrive = token?.default_drive_id || token?.resource_drive_id;
      for (const item of items) {
        if (item.directUrl) {
          resolved.push({
            url: item.directUrl,
            filename: item.name,
            headers: { Referer: "https://www.alipan.com/" },
          });
          continue;
        }
        const resp = await fetch(
          "https://api.aliyundrive.com/v2/file/get_download_url",
          {
            method: "POST",
            headers: {
              "Content-Type": "application/json",
              Authorization: `Bearer ${accessToken}`,
            },
            body: JSON.stringify({
              drive_id: item.driveId || defaultDrive,
              file_id: item.id,
            }),
          }
        );
        const json = await resp.json();
        if (json.url) {
          resolved.push({
            url: json.url,
            filename: item.name,
            headers: { Referer: "https://www.alipan.com/" },
          });
        }
      }
      return resolved;
    }

    if (provider.id === "quark" || provider.id === "uc") {
      const isQuark = provider.id === "quark";
      const endpoint = isQuark
        ? "https://drive-pc.quark.cn/1/clouddrive/file/download?pr=ucpro&fr=pc"
        : "https://pc-api.uc.cn/1/clouddrive/file/download?pr=UCBrowser&fr=pc";
      const resp = await fetch(endpoint, {
        method: "POST",
        credentials: "include",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ fids: items.map((i) => i.id) }),
      });
      const json = await resp.json();
      const rows = Array.isArray(json?.data) ? json.data : [];
      for (const row of rows) {
        if (!row.download_url) continue;
        resolved.push({
          url: row.download_url,
          filename: row.file_name || fileMap.get(String(row.fid))?.name || "cloud_file",
          headers: {
            "User-Agent": isQuark ? UA.quark : UA.uc,
            Referer: isQuark ? "https://pan.quark.cn/" : "https://drive.uc.cn/",
          },
          cookieUrls: isQuark
            ? ["https://pan.quark.cn/", "https://drive-pc.quark.cn/"]
            : ["https://drive.uc.cn/", "https://pc-api.uc.cn/"],
        });
      }
      return resolved;
    }

    if (provider.id === "pan123") {
      const authToken =
        localStorage.getItem("authorToken") ||
        (capturedAuth.authorization || "").replace(/^Bearer\s+/i, "");
      const baseHeaders = {
        "Content-Type": "application/json",
        Platform: "web",
        "App-Version": "3",
      };
      if (authToken) baseHeaders.Authorization = `Bearer ${authToken}`;

      for (const item of items) {
        if (item.directUrl) {
          resolved.push({
            url: item.directUrl,
            filename: item.name,
            headers: {
              "User-Agent": UA.pan123,
              Referer: location.origin + "/",
            },
          });
          continue;
        }
        const isShare = item.isShare && capturedShareKey;
        const api = isShare
          ? `${location.origin}/b/api/share/download/info`
          : `${location.origin}/b/api/file/download_info`;
        const body = isShare
          ? {
              ShareKey: capturedShareKey,
              FileID: Number(item.id),
              S3keyFlag: item.s3KeyFlag,
              Size: item.size,
              Etag: item.etag,
            }
          : {
              driveId: 0,
              etag: item.etag,
              fileId: Number(item.id),
              fileName: item.name,
              s3keyFlag: item.s3KeyFlag,
              size: item.size,
              type: 0,
            };
        const resp = await fetch(api, {
          method: "POST",
          credentials: "include",
          headers: baseHeaders,
          body: JSON.stringify(body),
        });
        const json = await resp.json();
        const dlUrl = json?.data?.DownloadUrl || json?.data?.DownloadURL;
        if (dlUrl) {
          resolved.push({
            url: dlUrl,
            filename: item.name,
            headers: {
              "User-Agent": UA.pan123,
              Referer: location.origin + "/",
            },
          });
        }
      }
      return resolved;
    }

    if (provider.id === "tianyi") {
      for (const item of items) {
        if (item.directUrl) {
          resolved.push({
            url: item.directUrl,
            filename: item.name,
            headers: { Referer: "https://cloud.189.cn/" },
            cookieUrls: ["https://cloud.189.cn/"],
          });
          continue;
        }
        const resp = await fetch(
          `https://cloud.189.cn/api/open/file/getFileDownloadUrl.action?fileId=${encodeURIComponent(item.id)}`,
          {
            credentials: "include",
            headers: { Accept: "application/json;charset=UTF-8" },
          }
        );
        const json = await resp.json();
        if (json?.fileDownloadUrl) {
          resolved.push({
            url: json.fileDownloadUrl,
            filename: item.name,
            headers: { Referer: "https://cloud.189.cn/" },
            cookieUrls: ["https://cloud.189.cn/"],
          });
        }
      }
      return resolved;
    }

    if (provider.id === "xunlei") {
      for (const item of items) {
        let dlUrl = item.directUrl;
        if (!dlUrl && capturedAuth.authorization) {
          const reqHeaders = {
            Authorization: capturedAuth.authorization,
          };
          if (capturedAuth["x-captcha-token"]) {
            reqHeaders["x-captcha-token"] = capturedAuth["x-captcha-token"];
          }
          if (capturedAuth["x-device-id"]) {
            reqHeaders["x-device-id"] = capturedAuth["x-device-id"];
          }
          const resp = await fetch(
            `https://api-pan.xunlei.com/drive/v1/files/${encodeURIComponent(item.id)}?space=`,
            { headers: reqHeaders }
          );
          const json = await resp.json();
          dlUrl = json?.web_content_link || null;
        }
        if (dlUrl) {
          resolved.push({
            url: dlUrl,
            filename: item.name,
            headers: { Referer: "https://pan.xunlei.com/" },
          });
        }
      }
      return resolved;
    }

    // China Mobile & Guangya: use direct links observed from page API responses
    for (const item of items) {
      if (item.directUrl) {
        resolved.push({
          url: item.directUrl,
          filename: item.name,
          headers: { Referer: location.origin + "/" },
          cookieUrls: [location.origin + "/"],
        });
      }
    }
    return resolved;
  }

  function sendToTdmBackground(action, payload) {
    return new Promise((resolve) => {
      chrome.runtime.sendMessage(
        { action, payload },
        (res) => {
          if (chrome.runtime.lastError) {
            resolve({ ok: false, error: chrome.runtime.lastError.message });
          } else {
            resolve(res || { ok: false, error: "擴充套件無回應" });
          }
        }
      );
    });
  }

  async function dispatchDownload(items) {
    if (busy || items.length === 0) return;
    busy = true;
    statusKind = "idle";
    statusText = `正在向 ${provider.name} 解析 ${items.length} 個檔案直鏈...`;
    render();

    try {
      const links = await resolveDirectDownloads(items);
      if (links.length === 0) {
        statusKind = "err";
        statusText =
          "尚未取得直鏈（請確認已登入，或先點一下頁面原生下載讓擴充套件自動嗅探）";
        return;
      }

      if (links.length > 1) {
        const cookieUrls = Array.from(
          new Set(
            links.flatMap((l) => [
              l.url,
              ...(Array.isArray(l.cookieUrls) ? l.cookieUrls : [location.origin + "/"]),
            ])
          )
        );
        const batchRes = await sendToTdmBackground("send_batch_downloads", {
          items: links.map((link) => ({
            url: link.url,
            filename: link.filename,
            headers: link.headers || {},
            pageTitle: document.title || link.filename,
          })),
          cookieUrls,
        });
        if (batchRes.ok) {
          const sent = batchRes.count ?? links.length;
          statusKind = "ok";
          statusText = `已將 ${sent} 個檔案送至 TDM-RS 高速下載`;
          return;
        }
        statusKind = "err";
        statusText = `傳送失敗：${batchRes.error || "請確認 TDM-RS 主程式已啟動"}`;
        return;
      }

      const link = links[0];
      const res = await sendToTdmBackground("send_cloud_download", {
        url: link.url,
        filename: link.filename,
        headers: link.headers || {},
        cookieUrls: link.cookieUrls || [location.origin + "/"],
        pageTitle: document.title || link.filename,
      });

      if (res.ok) {
        statusKind = "ok";
        statusText = `已將 ${link.filename} 送至 TDM-RS 高速下載`;
      } else {
        statusKind = "err";
        statusText = `傳送失敗：${res.error || "請確認 TDM-RS 主程式已啟動"}`;
      }
    } catch (err) {
      statusKind = "err";
      statusText = `解析錯誤：${err?.message || String(err)}`;
    } finally {
      busy = false;
      render();
    }
  }

  // ---- Shadow DOM Obsidian/Paper Floating UI (matches TDM-RS DESIGN.md) ----
  const hostEl = document.createElement("div");
  hostEl.id = "tdm-rs-cloud-root";
  hostEl.style.cssText =
    "position:fixed;right:20px;bottom:20px;z-index:2147483640;font-family:'Segoe UI Variable','Segoe UI','Microsoft JhengHei UI',system-ui,sans-serif;";
  const shadow = hostEl.attachShadow({ mode: "open" });

  shadow.innerHTML = `
    <style>
      :host {
        all: initial;
        font-family: "Segoe UI Variable", "Segoe UI", "Microsoft JhengHei UI", system-ui, sans-serif;
        color-scheme: dark;
        --bg-app: #111113;
        --bg-chrome: #161618;
        --bg-input: #141416;
        --bg-fab-hover: #1f1f23;
        --bg-hover: rgba(255, 255, 255, 0.06);
        --bg-row-hover: rgba(255, 255, 255, 0.04);
        --border: rgba(255, 255, 255, 0.08);
        --border-subtle: rgba(255, 255, 255, 0.06);
        --border-strong: rgba(255, 255, 255, 0.16);
        --border-fab-hover: rgba(255, 255, 255, 0.26);
        --fg-primary: #ededef;
        --fg-secondary: #b0b0b8;
        --fg-muted: #92929c;
        --accent: #3b82f6;
        --accent-fg: #60a5fa;
        --accent-muted: rgba(59, 130, 246, 0.18);
        --btn-primary-bg: #ededef;
        --btn-primary-hover: #ffffff;
        --btn-primary-fg: #111113;
        --ok: #22c55e;
        --err: #f87171;
        --shadow-fab: 0 10px 28px rgba(0, 0, 0, 0.42);
        --shadow-panel: 0 20px 52px rgba(0, 0, 0, 0.62);
      }
      @media (prefers-color-scheme: light) {
        :host {
          color-scheme: light;
          --bg-app: #ffffff;
          --bg-chrome: #f7f7f8;
          --bg-input: #f2f2f5;
          --bg-fab-hover: #efefef;
          --bg-hover: rgba(0, 0, 0, 0.05);
          --bg-row-hover: rgba(0, 0, 0, 0.035);
          --border: rgba(0, 0, 0, 0.1);
          --border-subtle: rgba(0, 0, 0, 0.06);
          --border-strong: rgba(0, 0, 0, 0.18);
          --border-fab-hover: rgba(0, 0, 0, 0.28);
          --fg-primary: #141416;
          --fg-secondary: #4a4a55;
          --fg-muted: #5d5d67;
          --accent: #2563eb;
          --accent-fg: #1d4ed8;
          --accent-muted: rgba(37, 99, 235, 0.12);
          --btn-primary-bg: #141416;
          --btn-primary-hover: #27272a;
          --btn-primary-fg: #ffffff;
          --ok: #15803d;
          --err: #b91c1c;
          --shadow-fab: 0 8px 24px rgba(0, 0, 0, 0.14);
          --shadow-panel: 0 18px 44px rgba(0, 0, 0, 0.22);
        }
      }
      * { box-sizing: border-box; }
      button:focus-visible, input:focus-visible {
        outline: 2px solid var(--accent);
        outline-offset: 2px;
      }
      .wrap { display: flex; flex-direction: column; align-items: flex-end; gap: 8px; }
      .fab {
        display: inline-flex; align-items: center; gap: 8px;
        height: 36px; padding: 0 12px; border-radius: 8px;
        background: var(--bg-chrome); color: var(--fg-primary);
        border: 1px solid var(--border-strong);
        box-shadow: var(--shadow-fab);
        font-family: inherit; font-size: 12.5px; font-weight: 500; cursor: pointer;
        transition: background-color 140ms ease, border-color 140ms ease;
      }
      .fab:hover { background: var(--bg-fab-hover); border-color: var(--border-fab-hover); }
      .fab-count {
        min-width: 18px; height: 18px; padding: 0 5px; border-radius: 999px;
        background: var(--accent-muted); color: var(--accent-fg);
        font-size: 11px; font-weight: 600; font-variant-numeric: tabular-nums;
        display: inline-flex; align-items: center; justify-content: center;
      }
      .panel {
        width: 392px; max-width: calc(100vw - 40px); max-height: 460px; display: none; flex-direction: column;
        background: var(--bg-app); color: var(--fg-primary);
        border: 1px solid var(--border-strong); border-radius: 10px;
        box-shadow: var(--shadow-panel); overflow: hidden;
      }
      .panel.open { display: flex; }
      .head {
        display: flex; align-items: center; justify-content: space-between;
        padding: 10px 12px; background: var(--bg-chrome);
        border-bottom: 1px solid var(--border);
      }
      .title { font-size: 13px; font-weight: 600; display: flex; align-items: center; gap: 7px; }
      .tag { font-size: 11px; color: var(--fg-secondary); font-weight: 400; }
      .head-actions { display: flex; align-items: center; gap: 4px; }
      .icon-btn {
        height: 26px; padding: 0 8px; border-radius: 6px; border: 1px solid transparent;
        background: transparent; color: var(--fg-secondary); font-family: inherit; font-size: 11.5px; cursor: pointer;
      }
      .icon-btn:hover:not(:disabled) { background: var(--bg-hover); color: var(--fg-primary); }
      .icon-btn:disabled { opacity: 0.45; cursor: not-allowed; }
      .toolbar {
        display: flex; align-items: center; gap: 8px; padding: 8px 12px;
        border-bottom: 1px solid var(--border);
      }
      .select-all-label {
        display: inline-flex; align-items: center; gap: 4px;
        font-size: 11.5px; color: var(--fg-secondary); cursor: pointer; user-select: none; flex-shrink: 0;
      }
      .select-all-label input[type="checkbox"] { accent-color: var(--accent); cursor: pointer; margin: 0; }
      .search {
        flex: 1; min-width: 0; height: 28px; padding: 0 9px; border-radius: 6px;
        background: var(--bg-input); color: var(--fg-primary); font-family: inherit; font-size: 12px;
        border: 1px solid var(--border-strong);
      }
      .list { flex: 1; overflow-y: auto; max-height: 290px; }
      .empty {
        padding: 28px 16px; text-align: center; font-size: 12px;
        color: var(--fg-muted); line-height: 1.6;
      }
      .row {
        display: flex; align-items: center; gap: 8px; padding: 8px 12px;
        border-bottom: 1px solid var(--border-subtle);
        transition: background-color 120ms ease;
      }
      .row:hover { background: var(--bg-row-hover); }
      .row:last-child { border-bottom: none; }
      .row input[type="checkbox"] { accent-color: var(--accent); cursor: pointer; }
      .meta { flex: 1; min-width: 0; }
      .fname {
        font-size: 12.5px; font-weight: 500; color: var(--fg-primary);
        white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
      }
      .fsize { font-size: 11px; color: var(--fg-muted); font-variant-numeric: tabular-nums; margin-top: 2px; }
      .btn-mini {
        height: 24px; padding: 0 9px; border-radius: 5px; border: 1px solid var(--border-strong);
        background: transparent; color: var(--fg-primary); font-family: inherit; font-size: 11.5px; font-weight: 500;
        cursor: pointer; flex-shrink: 0;
      }
      .btn-mini:hover:not(:disabled) { background: var(--bg-hover); }
      .btn-primary {
        height: 28px; padding: 0 12px; border-radius: 6px; border: none;
        background: var(--btn-primary-bg); color: var(--btn-primary-fg); font-family: inherit; font-size: 12px; font-weight: 600;
        cursor: pointer; flex-shrink: 0;
      }
      .btn-primary:hover:not(:disabled) { background: var(--btn-primary-hover); }
      .btn-primary:disabled, .btn-mini:disabled { opacity: 0.4; cursor: not-allowed; }
      .foot {
        display: flex; align-items: center; justify-content: space-between; gap: 8px;
        padding: 8px 12px; background: var(--bg-chrome);
        border-top: 1px solid var(--border);
      }
      .status {
        font-size: 11px; color: var(--fg-secondary); white-space: nowrap;
        overflow: hidden; text-overflow: ellipsis; flex: 1;
      }
      .status.ok { color: var(--ok); }
      .status.err { color: var(--err); }
      @media (prefers-reduced-motion: reduce) {
        *, *::before, *::after { transition-duration: 0.01ms !important; }
      }
    </style>
    <div class="wrap">
      <div class="panel" id="panel" role="dialog" aria-label="TDM-RS 網盤直鏈面板">
        <div class="head">
          <div class="title">
            <span>TDM-RS</span>
            <span class="tag" id="provider-label"></span>
          </div>
          <div class="head-actions">
            <button class="icon-btn" id="refresh-btn" type="button" title="重新讀取目前資料夾">刷新</button>
            <button class="icon-btn" id="close-btn" type="button" title="收合">收合</button>
          </div>
        </div>
        <div class="toolbar">
          <label class="select-all-label" title="全選或取消全選目前顯示檔案">
            <input type="checkbox" id="select-all-cb" aria-label="全選目前顯示檔案" />
            <span>全選</span>
          </label>
          <input class="search" id="search-input" type="text" placeholder="篩選檔案名稱..." aria-label="篩選檔案名稱" />
          <button class="btn-primary" id="dl-selected-btn" type="button">下載所選</button>
        </div>
        <div class="list" id="file-list"></div>
        <div class="foot">
          <span class="status" id="status-bar" role="status" aria-live="polite"></span>
        </div>
      </div>
      <button class="fab" id="fab-btn" type="button" title="開啟 TDM-RS 網盤直鏈面板" aria-expanded="false">
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M12 3v12"></path>
          <path d="m7 10 5 5 5-5"></path>
          <path d="M5 20h14"></path>
        </svg>
        <span>TDM-RS 直鏈</span>
        <span class="fab-count" id="fab-count">0</span>
      </button>
    </div>
  `;

  const panelEl = shadow.getElementById("panel");
  const fabBtn = shadow.getElementById("fab-btn");
  const fabCount = shadow.getElementById("fab-count");
  const providerLabel = shadow.getElementById("provider-label");
  const closeBtn = shadow.getElementById("close-btn");
  const refreshBtn = shadow.getElementById("refresh-btn");
  const selectAllCb = shadow.getElementById("select-all-cb");
  const searchInput = shadow.getElementById("search-input");
  const dlSelectedBtn = shadow.getElementById("dl-selected-btn");
  const fileListEl = shadow.getElementById("file-list");
  const statusBarEl = shadow.getElementById("status-bar");

  providerLabel.textContent = provider.name;

  function getVisibleFiles() {
    const allFiles = Array.from(fileMap.values());
    return searchFilter
      ? allFiles.filter((f) => f.name.toLowerCase().includes(searchFilter))
      : allFiles;
  }

  function syncSelectionControls() {
    const visible = getVisibleFiles();
    dlSelectedBtn.disabled = busy || selectedKeys.size === 0;
    dlSelectedBtn.textContent =
      selectedKeys.size > 0 ? `下載所選 (${selectedKeys.size})` : "下載所選";

    const selectedVisibleCount = visible.filter((f) => selectedKeys.has(f.id)).length;
    selectAllCb.disabled = visible.length === 0;
    selectAllCb.checked = visible.length > 0 && selectedVisibleCount === visible.length;
    selectAllCb.indeterminate =
      selectedVisibleCount > 0 && selectedVisibleCount < visible.length;
  }

  fabBtn.addEventListener("click", () => {
    drawerOpen = !drawerOpen;
    if (drawerOpen && fileMap.size === 0) {
      void refreshCurrentFolder();
    }
    render();
  });

  closeBtn.addEventListener("click", () => {
    drawerOpen = false;
    render();
  });

  refreshBtn.addEventListener("click", async () => {
    if (refreshing) return;
    refreshing = true;
    statusKind = "idle";
    statusText = "正在讀取目前資料夾檔案清單...";
    render();
    try {
      const ok = await refreshCurrentFolder();
      statusText = ok
        ? `已同步 ${fileMap.size} 個檔案`
        : "請切換資料夾或重新整理頁面以同步最新清單";
    } finally {
      refreshing = false;
      render();
    }
  });

  selectAllCb.addEventListener("change", () => {
    const visible = getVisibleFiles();
    if (selectAllCb.checked) {
      for (const f of visible) selectedKeys.add(f.id);
    } else {
      for (const f of visible) selectedKeys.delete(f.id);
    }
    for (const cb of fileListEl.querySelectorAll('input[type="checkbox"][data-file-id]')) {
      const id = cb.getAttribute("data-file-id");
      cb.checked = Boolean(id && selectedKeys.has(id));
    }
    syncSelectionControls();
  });

  searchInput.addEventListener("input", (e) => {
    searchFilter = (e.target.value || "").trim().toLowerCase();
    render();
  });

  dlSelectedBtn.addEventListener("click", () => {
    const items = Array.from(selectedKeys)
      .map((k) => fileMap.get(k))
      .filter(Boolean);
    void dispatchDownload(items);
  });

  function render() {
    fabCount.textContent = String(fileMap.size);
    panelEl.classList.toggle("open", drawerOpen);
    fabBtn.setAttribute("aria-expanded", String(drawerOpen));
    refreshBtn.disabled = refreshing;
    refreshBtn.textContent = refreshing ? "刷新中..." : "刷新";
    statusBarEl.textContent = statusText;
    statusBarEl.className = `status ${statusKind === "ok" ? "ok" : statusKind === "err" ? "err" : ""}`;

    const visible = getVisibleFiles();
    syncSelectionControls();

    fileListEl.innerHTML = "";
    if (visible.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent =
        fileMap.size === 0
          ? `尚未偵測到 ${provider.name} 檔案清單。請點「刷新」或切換資料夾後即會自動列出。`
          : "沒有符合篩選條件的檔案。";
      fileListEl.appendChild(empty);
      return;
    }

    for (const item of visible) {
      const row = document.createElement("div");
      row.className = "row";

      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.setAttribute("data-file-id", item.id);
      cb.setAttribute("aria-label", `選取 ${item.name}`);
      cb.checked = selectedKeys.has(item.id);
      cb.addEventListener("change", () => {
        if (cb.checked) selectedKeys.add(item.id);
        else selectedKeys.delete(item.id);
        // Preserve keyboard focus by updating controls in place instead of rebuilding list DOM.
        syncSelectionControls();
      });

      const meta = document.createElement("div");
      meta.className = "meta";

      const fname = document.createElement("div");
      fname.className = "fname";
      fname.textContent = item.name;
      fname.title = item.name;

      const fsize = document.createElement("div");
      fsize.className = "fsize";
      fsize.textContent = item.directUrl
        ? `${formatBytes(item.size)} · 直鏈就緒`
        : formatBytes(item.size);

      meta.appendChild(fname);
      meta.appendChild(fsize);

      const dlBtn = document.createElement("button");
      dlBtn.className = "btn-mini";
      dlBtn.type = "button";
      dlBtn.textContent = "下載";
      dlBtn.disabled = busy;
      dlBtn.addEventListener("click", () => void dispatchDownload([item]));

      row.appendChild(cb);
      row.appendChild(meta);
      row.appendChild(dlBtn);
      fileListEl.appendChild(row);
    }
  }

  function mountUi() {
    if (!document.body) {
      window.addEventListener("DOMContentLoaded", mountUi, { once: true });
      return;
    }
    if (!document.getElementById("tdm-rs-cloud-root")) {
      document.body.appendChild(hostEl);
      render();
    }
  }

  mountUi();
})();
