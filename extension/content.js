function collectDomMedia() {
  const results = [];
  const seen = new Set();
  const title =
    document.querySelector('meta[property="og:title"]')?.content?.trim() ||
    document.title?.trim() ||
    null;

  const pushUrl = (rawUrl, kind) => {
    if (!rawUrl) return;
    if (rawUrl.startsWith("blob:") || rawUrl.startsWith("data:")) return;
    let absUrl;
    try {
      absUrl = new URL(rawUrl, location.href).toString();
    } catch (_) {
      return;
    }
    if (!absUrl.startsWith("http://") && !absUrl.startsWith("https://")) return;
    if (seen.has(absUrl)) return;
    seen.add(absUrl);

    results.push({
      url: absUrl,
      kind,
      mime_type: null,
      size_hint: null,
      suggested_filename: null,
      page_title: title,
      headers: {
        referer: location.href,
        "user-agent": navigator.userAgent,
      },
      captured_at: Date.now(),
    });
  };

  for (const video of document.querySelectorAll("video")) {
    pushUrl(video.currentSrc || video.src, "DOM-VIDEO");
    for (const src of video.querySelectorAll("source")) {
      pushUrl(src.src, "DOM-VIDEO");
    }
  }

  for (const audio of document.querySelectorAll("audio")) {
    pushUrl(audio.currentSrc || audio.src, "DOM-AUDIO");
    for (const src of audio.querySelectorAll("source")) {
      pushUrl(src.src, "DOM-AUDIO");
    }
  }

  return results;
}

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.action === "scan_dom_media") {
    sendResponse({ streams: collectDomMedia() });
  }
});
