import {
  CAPTURE_PERMISSIONS,
  enableAutomaticCapture,
  disableAutomaticCapture,
} from "./capture-settings.js";
import { captureReason } from "./capture-diagnostics.js";

if (typeof document.createElement === "function") {
  void import("./downloads-panel.js").then(({startDownloadPanel})=> {
    const stop=startDownloadPanel(chrome,document);
    window.addEventListener("pagehide",stop,{once:true});
  });
}

chrome.storage.local.get("lastStatus").then(({ lastStatus }) => {
  if (lastStatus) document.getElementById("status").textContent = lastStatus;
});
document.getElementById("check-host").addEventListener("click", async () => {
  const status = document.getElementById("status");
  try {
    const reply = await chrome.runtime.sendNativeMessage("dev.idmxl.host", {
      version: 2,
      kind: "status",
      request_id: crypto.randomUUID(),
    });
    status.textContent =
      reply?.error === "handoff_not_found"
        ? "IDMXL is connected and ready."
        : "IDMXL replied. Check the installed engine version.";
  } catch (error) {
    const message = String(error?.message || "");
    status.textContent = /not found/i.test(message)
      ? "IDMXL host was not found. Run browser-host.ps1 for this browser and extension ID."
      : /forbidden|access/i.test(message)
        ? "This extension is not allowed by the host registration. Register its exact ID."
        : /exited/i.test(message)
          ? "IDMXL host exited before replying. Check its profile and download folder setup."
          : /communicat|start|launch/i.test(message)
            ? "The browser could not start or communicate with the IDMXL host. Check its executable path."
            : "IDMXL connection failed. Check the browser-host registration.";
  }
});
async function showRules() {
  const { captureConfig } = await chrome.storage.local.get("captureConfig");
  const permitted = await chrome.permissions.contains(CAPTURE_PERMISSIONS);
  let worker;
  try { worker = await chrome.runtime.sendMessage({ kind: "capture-state" }); } catch {}
  const enabled = captureConfig?.enabled && captureConfig.scope === "all" && permitted && worker?.ready;
  document.getElementById("rules").textContent = enabled
    ? "On: downloads over 1 MB go to IDMXL. Torrent files use IDMXL too."
    : captureConfig?.enabled && permitted && captureConfig.scope === "all"
      ? "Capture is enabled in settings, but its worker is not ready. Click Enable automatic capture to reconnect it."
    : captureConfig?.enabled && captureConfig.scope !== "all"
      ? "Folder-only capture is active. Enable automatic capture to use all websites."
      : "Automatic capture is off. Enable it to grant browser access.";
  document.getElementById("enable-capture").disabled = enabled;
  document.getElementById("disable").disabled = !captureConfig?.enabled;
  const { lastCaptureAttempt } = await chrome.storage.local.get("lastCaptureAttempt");
  document.getElementById("capture-detail").textContent =
    (worker?.ready ? "Capture worker is running. " : "Capture worker is not running. ") + captureReason(lastCaptureAttempt?.code);
}
void showRules();
document.getElementById("enable-capture").addEventListener("click", async () => {
  const status = document.getElementById("status");
  try {
    const granted = await enableAutomaticCapture(chrome);
    if (!granted) {
      status.textContent = "Capture permission was not granted.";
      return;
    }
    status.textContent = "Automatic capture is on. Captured downloads use IDMXL's folder and controls; Chrome's transfer is canceled.";
    await showRules();
  } catch {
    status.textContent = "Could not enable automatic capture. Check the extension's browser permissions and try again.";
    await showRules();
  }
});
document.getElementById("refresh-capture").addEventListener("click", showRules);

document.getElementById("disable").addEventListener("click", async () => {
  await disableAutomaticCapture(chrome);
  await showRules();
});
