import { MEDIA_PERMISSIONS, mediaUrl } from "./media-model.js";

const status = document.getElementById("media-rules");
const enable = document.getElementById("enable-media");
const disable = document.getElementById("disable-media");
const open = document.getElementById("open-media");
const setup = location.pathname === "/media-setup.html";
const setupTab = new URLSearchParams(location.search).get("tab");
let mediaState;

function busy(message) {
  status.textContent = message;
  enable.disabled = true;
  if (disable) disable.disabled = true;
  if (open) open.disabled = true;
}

function show(message) {
  const {ready, enabled, permitted} = mediaState || {};
  status.textContent = message || (ready
    ? "On: IDMXL is looking for videos as you browse. Play a video or choose Videos in this tab."
    : !mediaState
      ? "IDMXL could not start video detection. Reload the extension and try again."
      : !permitted
        ? "Off: video detection needs access to the videos and streams on websites you visit."
        : enabled
          ? "Video detection could not start. Try enabling it again."
          : "Off: enable video detection to find playing videos.");
  enable.disabled = ready === true;
  if (disable) disable.disabled = !enabled;
  if (open) open.disabled = !ready;
}

async function readState() {
  const result = await chrome.runtime.sendMessage({kind: "media-state"});
  if (typeof result?.ready !== "boolean") throw new Error("media_worker_unavailable");
  mediaState = result;
}

async function targetTab() {
  if (setup) return setupTab === null ? undefined : chrome.tabs.get(Number(setupTab));
  const [tab] = await chrome.tabs.query({active: true, currentWindow: true});
  return tab;
}

function canScan(tab) {
  return Number.isInteger(tab?.id) && !tab.incognito && !!mediaUrl(tab.url);
}

async function scanTab(tabId) {
  const files = ["media-content.js"];
  try {
    await chrome.scripting.executeScript({target: {tabId, allFrames: true}, files});
  } catch {
    // A restricted embedded frame can block the all-frames injection.
    // Still scan the main page if Chrome allows it.
    await chrome.scripting.executeScript({target: {tabId}, files});
  }
}

enable.addEventListener("click", async () => {
  busy(setup ? "Waiting for browser permission…" : "Enabling video detection…");
  try {
    if (!mediaState?.permitted) {
      if (!setup) {
        // Keep the permission request in a full tab. The toolbar popup can close
        // when the browser opens its permission dialog.
        const tab = await targetTab();
        const query = Number.isInteger(tab?.id) && !tab.incognito ? `?tab=${tab.id}` : "";
        await chrome.tabs.create({url: chrome.runtime.getURL(`media-setup.html${query}`)});
        show("Complete setup in the IDMXL Video detection tab.");
        return;
      }
      if (!(await chrome.permissions.request(MEDIA_PERMISSIONS))) {
        show("Video detection is off. Allow website access to enable it.");
        return;
      }
    }
    await chrome.storage.local.set({mediaDetection: {enabled: true}});
    await readState();
    if (!mediaState.ready) { show(); return; }

    try {
      const tab = await targetTab();
      if (!canScan(tab)) { show("On: open a video on a website to try IDMXL."); return; }
      await scanTab(tab.id);
      show("On: this page was scanned. Play the video or choose Videos in this tab from the extension.");
    } catch {
      show("On: reload the video page so IDMXL can scan it.");
    }
  } catch {
    show("Could not enable video detection. Reload the extension and try again.");
  }
});

disable?.addEventListener("click", async () => {
  busy("Turning video detection off…");
  try {
    await chrome.storage.local.set({mediaDetection: {enabled: false}});
    await readState();
    show();
  } catch {
    show("Could not turn video detection off. Reload the extension and try again.");
  }
});

open?.addEventListener("click", async () => {
  busy("Looking for videos…");
  try {
    const tab = await targetTab();
    if (!canScan(tab)) { show("Open a video on a website, then try Videos in this tab again."); return; }
    await scanTab(tab.id).catch(() => {});
    const result = await chrome.runtime.sendMessage({kind: "media-open", tabId: tab.id});
    if (!result?.accepted) throw new Error("media_picker_unavailable");
    show();
    window.close();
  } catch {
    show("Could not open the video list. Reload the video page and try again.");
  }
});

void readState().then(() => show(), () => show());
