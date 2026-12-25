// Isolated-world script: no page-message bridge and no player interception.
(() => {
  if (typeof globalThis.__idmxlVideoPanel === "function") return globalThis.__idmxlVideoPanel();
  if (globalThis.__idmxlVideoPanel) return;
  let target, host, button, enabled = true, count = 0, timer, layoutPending = false;
  const protectedPlayers = new WeakSet();
  const observer = new ResizeObserver(() => position());
  function position() {
    if (layoutPending) return;
    layoutPending = true;
    requestAnimationFrame(() => {
      layoutPending = false;
      if (!host) return;
      const rect = target?.isConnected ? target.getBoundingClientRect() : null;
      host.hidden = !enabled || !count || !rect || rect.width < 160 || rect.height < 90 ||
        rect.bottom < 32 || rect.top > innerHeight || rect.right < 0 || rect.left > innerWidth ||
        protectedPlayers.has(target) || !!target?.mediaKeys;
      if (!host.hidden) {
        host.style.left = `${Math.max(4, Math.min(innerWidth - 248, rect.left + 8))}px`;
        host.style.top = `${Math.max(4, rect.top + 8)}px`;
      }
    });
  }
  function mount() {
    if (host) return;
    host = document.createElement("div");
    host.dataset.idmxlVideoPanel = "";
    host.style.cssText = "position:fixed;z-index:2147483647;width:240px;height:36px;pointer-events:none;";
    const shadow = host.attachShadow({mode: "closed"});
    const style = document.createElement("style");
    style.textContent = `:host([hidden]){display:none!important}button{box-sizing:border-box;pointer-events:auto;width:240px;height:36px;border:1px solid #a7d4c3;border-radius:6px;background:#163e31;color:white;font:600 13px system-ui;cursor:pointer;box-shadow:0 2px 8px #0004}button:hover{background:#20785c}button:focus-visible{outline:3px solid #f6c85f;outline-offset:2px}button:disabled{opacity:.7}`;
    button = document.createElement("button");
    button.type = "button";
    button.textContent = "↓ Download video with IDMXL";
    button.addEventListener("click", async event => {
      if (!event.isTrusted || !enabled || button.disabled) return;
      event.preventDefault(); event.stopPropagation(); button.disabled = true;
      try {
        const result = await chrome.runtime.sendMessage({kind: "media-open"});
        if (!result?.accepted) button.textContent = "Open IDMXL extension to reconnect";
      } catch { button.textContent = "Reload this page to reconnect IDMXL"; }
      finally { button.disabled = false; }
    });
    shadow.append(style, button);
    document.documentElement.append(host);
  }
  async function scan() {
    timer = null;
    if (!enabled) { position(); return; }
    const players = [...document.querySelectorAll("video,audio")].slice(0, 40);
    if (!target?.isConnected || target.tagName !== "VIDEO") {
      observer.disconnect(); target = players.find(p => p.tagName === "VIDEO");
      if (target) observer.observe(target);
    }
    const sources = [];
    for (const player of players) {
      if (protectedPlayers.has(player) || player.mediaKeys) continue;
      for (const url of [player.currentSrc, player.src, ...[...player.querySelectorAll("source")].slice(0, 8).map(s => s.src)]) {
        if (/^https?:\/\//i.test(url) && !sources.some(s => s.url === url)) sources.push({url});
      }
    }
    try {
      const video = players.some(player => player.tagName === "VIDEO" &&
        !protectedPlayers.has(player) && !player.mediaKeys);
      const result = await chrome.runtime.sendMessage({kind: "media-elements", sources: sources.slice(0, 24), title: document.title, video});
      count = result?.count || 0;
      enabled = result?.enabled === true;
      if (target && count) mount();
    } catch { enabled = false; }
    position();
  }
  function schedule() { if (!timer) timer = setTimeout(scan, 180); }
  for (const name of ["play", "loadedmetadata", "emptied", "encrypted"]) {
    document.addEventListener(name, event => {
      if (!event.isTrusted || !["VIDEO", "AUDIO"].includes(event.target?.tagName)) return;
      if (name === "encrypted") protectedPlayers.add(event.target);
      if (event.target.tagName === "VIDEO") {
        observer.disconnect(); target = event.target; observer.observe(target);
      }
      schedule(); position();
    }, true);
  }
  new MutationObserver(records => {
    if (records.some(r => r.type === "attributes" ? ["VIDEO", "AUDIO", "SOURCE"].includes(r.target.tagName) :
      [...r.addedNodes, ...r.removedNodes].some(n => n.nodeType === 1 && n !== host &&
        (n.matches("video,audio,source") || n.querySelector("video,audio,source"))))) schedule();
  }).observe(document.documentElement, {childList: true, subtree: true, attributes: true, attributeFilter: ["src"]});
  document.addEventListener("scroll", position, true);
  window.addEventListener("resize", position);
  document.addEventListener("fullscreenchange", () => {
    if (host) {
      const full = document.fullscreenElement;
      (full && !["VIDEO", "AUDIO"].includes(full.tagName) ? full : document.documentElement).append(host);
    }
    position();
  });
  chrome.runtime.onMessage.addListener((message, sender) => {
    if (sender.id === chrome.runtime.id && message?.kind === "media-found") { enabled = true; schedule(); }
  });
  chrome.storage.onChanged.addListener((changes, area) => {
    if (area === "local" && changes.mediaDetection) {
      enabled = changes.mediaDetection.newValue?.enabled !== false;
      schedule(); position();
    }
  });
  globalThis.__idmxlVideoPanel = () => {
    if (timer) clearTimeout(timer);
    enabled = true;
    return scan();
  };
  return globalThis.__idmxlVideoPanel();
})();
