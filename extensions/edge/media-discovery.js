import { MEDIA_PERMISSIONS, mediaUrl, mediaKind, youtubePage } from "./media-model.js";

const KEY = "mediaCandidates", SCRIPT = "idmxl-video-panel";
const TTL = 30 * 60 * 1000, MAX_TABS = 40, MAX_SOURCES = 24;

export function createMediaDiscovery(api, options = {}) {
  const now = options.now || Date.now, uuid = options.uuid || (() => crypto.randomUUID());
  let tabs = {}, enabled = false, attached = false, serial = Promise.resolve();
  const windows = new Map();
  const ready = api.storage.session?.get(KEY).then(saved => { tabs = saved[KEY] || {}; }) || Promise.resolve();
  const enqueue = fn => { serial = serial.catch(() => {}).then(() => ready).then(fn); return serial; };
  async function persist() {
    for (const [id, entries] of Object.entries(tabs)) {
      let current = entries.filter(c => now() - c.at < TTL);
      if (current.length > MAX_SOURCES) current = current.sort((a,b) =>
        (a.kind === "direct") - (b.kind === "direct") || b.at - a.at).slice(0, MAX_SOURCES).sort((a,b) => a.at - b.at);
      tabs[id] = current;
      if (!tabs[id].length) delete tabs[id];
    }
    const ids = Object.keys(tabs).sort((a, b) => tabs[b].at(-1).at - tabs[a].at(-1).at);
    for (const id of ids.slice(MAX_TABS)) delete tabs[id];
    await api.storage.session?.set({ [KEY]: tabs });
  }
  async function add(tabId, frameId, candidates, documentId) {
    if (!enabled) return;
    const entries = tabs[tabId] || [];
    let changed = false;
    for (const candidate of candidates.slice(0, MAX_SOURCES)) {
      const url = mediaUrl(candidate.url);
      if (!url || !["direct", "hls", "dash", "page"].includes(candidate.kind)) continue;
      const old = entries.find(c => c.url === url && c.frameId === frameId);
      // Stream byte requests can fire many times a second; avoid storage churn.
      if (old && now() - old.at < 5000 && old.kind === candidate.kind && (!candidate.title || old.title === candidate.title)) continue;
      const entry = { id: old?.id || uuid(), url, kind: candidate.kind, frameId,
        documentId, title: String(candidate.title || old?.title || "").slice(0, 160), at: now() };
      if (old) Object.assign(old, entry); else entries.push(entry);
      changed = true;
    }
    if (changed) {
      tabs[tabId] = entries; await persist();
      void api.tabs.sendMessage(tabId, {kind: "media-found"}, {frameId}).catch(() => {});
    }
  }
  const headers = details => {
    if (details.tabId < 0 || details.incognito || details.method !== "GET" || details.statusCode < 200 || details.statusCode >= 300) return;
    const mime = details.responseHeaders?.find(h => h.name.toLowerCase() === "content-type")?.value || "";
    const kind = mediaKind(details.url, mime);
    if (kind) void enqueue(async () => {
      // Not every Chromium response event carries an incognito flag. Confirm the
      // actual tab before retaining its URL, even if private-mode access was granted.
      const tab = await api.tabs.get(details.tabId);
      if (tab.incognito) return;
      await add(details.tabId, details.frameId, [{url: details.url, kind}], details.documentId);
    }).catch(() => {});
  };
  function list(tabId, frameId, documentId) {
    return (tabs[tabId] || []).filter(c => now() - c.at < TTL &&
      (frameId == null || c.frameId === frameId) && (!documentId || !c.documentId || c.documentId === documentId));
  }
  async function open(tabId, frameId) {
    const tab = await api.tabs.get(tabId);
    if (tab.incognito || !mediaUrl(tab.url)) return { accepted: false };
    const key = `${tabId}:${frameId ?? "all"}`;
    const prior = windows.get(key);
    if (prior != null) {
      try { await api.windows.update(prior, {focused: true}); return {accepted: true}; } catch { windows.delete(key); }
    }
    const url = api.runtime.getURL(`media.html?tab=${tabId}${frameId == null ? "" : `&frame=${frameId}`}`);
    const window = await api.windows.create({url, type: "popup", width: 580, height: 790});
    windows.set(key, window.id);
    return {accepted: true};
  }
  async function sync() {
    const { mediaDetection } = await api.storage.local.get("mediaDetection");
    const permitted = await api.permissions.contains(MEDIA_PERMISSIONS);
    enabled = mediaDetection?.enabled !== false && permitted;
    if (attached && !enabled) { api.webRequest.onHeadersReceived.removeListener(headers); attached = false; }
    if (enabled && !attached && api.webRequest?.onHeadersReceived) {
      api.webRequest.onHeadersReceived.addListener(headers, {urls: MEDIA_PERMISSIONS.origins, types: ["media", "xmlhttprequest", "other"]}, ["responseHeaders"]);
      attached = true;
    }
    const registered = await api.scripting.getRegisteredContentScripts({ids: [SCRIPT]});
    if (enabled && !registered.length) await api.scripting.registerContentScripts([{
      id: SCRIPT, js: ["media-content.js"], matches: MEDIA_PERMISSIONS.origins,
      allFrames: true, runAt: "document_idle", persistAcrossSessions: true,
    }]);
    if (!enabled) {
      if (registered.length) await api.scripting.unregisterContentScripts({ids: [SCRIPT]});
      tabs = {}; await persist();
    }
    return {enabled, permitted, ready: enabled && attached};
  }
  const refresh = () => enqueue(sync);
  // Register synchronously on worker startup, including after suspension.
  if (api.webRequest?.onHeadersReceived) {
    try {
      api.webRequest.onHeadersReceived.addListener(headers, {urls: MEDIA_PERMISSIONS.origins, types: ["media", "xmlhttprequest", "other"]}, ["responseHeaders"]);
      attached = true;
    } catch { /* An optional permission may not be granted yet. */ }
  }
  api.permissions.onAdded.addListener(() => void refresh().catch(() => {}));
  api.permissions.onRemoved?.addListener(() => void refresh().catch(() => {}));
  api.tabs.onRemoved.addListener(id => void enqueue(async () => {delete tabs[id]; await persist();}));
  api.tabs.onUpdated.addListener((id, change) => {
    if (change.status === "loading" || change.url) void enqueue(async () => {delete tabs[id]; await persist();});
  });
  api.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender?.id !== api.runtime.id || typeof message?.kind !== "string" || !message.kind.startsWith("media-")) return false;
    const content = sender.tab && !sender.tab.incognito && mediaUrl(sender.url);
    const extensionUrl = sender.tab?.incognito ? undefined : sender.url?.split("?")[0];
    const page = ["popup.html", "media.html"].some(p => extensionUrl === api.runtime.getURL(p));
    const setup = extensionUrl === api.runtime.getURL("media-setup.html");
    if (!content && !page && !setup) return false;
    const task = enqueue(async () => {
      if (message.kind === "media-state" && (page || setup)) return sync();
      if (message.kind === "media-elements" && content) {
        const candidates = (Array.isArray(message.sources) ? message.sources : []).slice(0, MAX_SOURCES)
          .map(s => ({url: s.url, kind: mediaKind(s.url, "", true), title: message.title}));
        const youtube = youtubePage(sender.url);
        const pageUrl = youtube || (message.video === true && content.startsWith("https://") ? content : null);
        if (pageUrl && sender.frameId && !candidates.some(candidate => candidate.kind)) {
          candidates.push({url: pageUrl, kind: "page"});
        }
        await add(sender.tab.id, sender.frameId || 0, candidates, sender.documentId);
        const count = list(sender.tab.id, sender.frameId || 0, sender.documentId).length;
        return {enabled, count: count + Number(!!pageUrl && !sender.frameId)};
      }
      if (message.kind === "media-open") {
        if (!(content || page) || !enabled) return {accepted: false};
        const id = content ? sender.tab.id : message.tabId;
        if (!Number.isInteger(id)) return {accepted: false};
        return open(id, content ? sender.frameId || 0 : undefined);
      }
      if (message.kind === "media-list" && page && Number.isInteger(message.tabId)) {
        const tab = await api.tabs.get(message.tabId);
        if (tab.incognito || !mediaUrl(tab.url)) return {enabled: false, sources: []};
        const sources = enabled ? list(message.tabId, message.frameId) : [];
        const youtube = youtubePage(tab.url);
        const topLevel = message.frameId == null || message.frameId === 0;
        const pageUrl = topLevel ? youtube || mediaUrl(tab.url) : null;
        if (enabled && pageUrl?.startsWith("https://")) {
          sources.push({id: "video-page", url: pageUrl, kind: "page", preferred: !!youtube});
        }
        return {enabled, title: tab.title || "Video", sources};
      }
      return {accepted: false};
    });
    void task.then(reply, () => reply({accepted: false}));
    return true;
  });
  return {start: refresh, idle: () => serial};
}
