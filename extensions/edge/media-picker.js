import { mediaLabel, preferredTrack, preferredContainer, matchingAudio, mediaError } from "./media-model.js";
import { startDownloadPanel } from "./downloads-panel.js";
const $ = id => document.getElementById(id);
const params = new URLSearchParams(location.search), tabId = Number(params.get("tab"));
const frameId = params.has("frame") ? Number(params.get("frame")) : undefined;
let sources = [], inspection, busy = false, requestId, requestKey, revision = 0;
const stop = startDownloadPanel(chrome, document);
window.addEventListener("pagehide", stop, {once: true});
function option(select, value, label) {
  const el = document.createElement("option"); el.value = value; el.textContent = label; select.append(el);
}
function reset() {
  revision++; inspection = null;
  $("tracks").replaceChildren(); $("audio").replaceChildren();
  $("selection").disabled = true; $("download").disabled = true;
}
function lock(value) {
  busy = value;
  for (const id of ["sources", "refresh", "inspect"]) $(id).disabled = value || id === "inspect" && !sources.length;
  $("selection").disabled = value || !inspection;
  $("download").disabled = value || !inspection;
}
async function refresh() {
  if (busy) return;
  reset(); lock(true);
  try {
    const reply = await chrome.runtime.sendMessage({kind: "media-list", tabId, frameId});
    sources = reply?.sources || [];
    const order = {hls: 1, dash: 1, direct: 2, page: 3};
    const rank = candidate => candidate.preferred ? 0 : order[candidate.kind];
    sources.sort((a, b) => rank(a) - rank(b));
    $("sources").replaceChildren();
    for (const source of sources) option($("sources"), source.id, mediaLabel(source));
    if (reply.title) $("filename").value = reply.title.replace(/[<>:"/\\|?*\x00-\x1f]/g, "_").slice(0, 90) || "video";
    $("media-status").textContent = sources.length ? "Choose a source and find its available qualities." :
      reply.enabled ? "No video source found yet. Play the video, then refresh. Some players do not expose a downloadable source." : "Video detection is off or this tab was closed. Enable it in the IDMXL extension, then reload the video page.";
  } catch { $("media-status").textContent = "This tab is no longer available. Reopen the video page and try again."; }
  finally { lock(false); }
}
function audioOptions() {
  if (!inspection) return;
  const selected = inspection.choices.find(c => c.id === $("tracks").value);
  const audio = matchingAudio(inspection, selected);
  const previous = $("audio").value;
  $("audio").replaceChildren();
  if (!audio.length) option($("audio"), "", "Included in main track (if available)");
  for (const c of audio) option($("audio"), c.id, c.label);
  if (audio.some(c => c.id === previous)) $("audio").value = previous;
  $("audio").disabled = !audio.length;
}
async function inspect() {
  if (busy) return;
  const source = sources.find(s => s.id === $("sources").value);
  if (!source) return;
  reset(); const generation = revision; lock(true);
  $("media-status").textContent = source.kind === "page"
    ? "Checking the website for downloadable qualities and audio. This can take a minute."
    : "Finding original video and audio tracks…";
  const id = crypto.randomUUID();
  try {
    const reply = await chrome.runtime.sendNativeMessage("dev.idmxl.host", {version: 8, kind: "media_inspect", request_id: id, url: source.url, source_kind: source.kind});
    if (!reply?.accepted) {
      if (source.kind === "page" && reply?.error === "invalid_media_kind") throw {error: "video_resolver_missing"};
      throw reply;
    }
    if (reply.version !== 8 || reply.request_id !== id || !reply.inspection?.choices?.length) throw new Error();
    if (generation !== revision) return;
    inspection = reply.inspection;
    for (const c of inspection.choices) option($("tracks"), c.id, c.label);
    const best = preferredTrack(inspection.choices);
    $("tracks").value = best.id;
    $("audio-only").checked = best.role === "audio";
    $("container").value = preferredContainer(source);
    audioOptions();
    $("media-status").textContent = "Original tracks found. Select quality and audio, then choose where to save. The highest listed video resolution is selected initially.";
  } catch (error) { $("media-status").textContent = mediaError(error); }
  finally { lock(false); }
}
$("sources").addEventListener("change", reset);
$("tracks").addEventListener("change", audioOptions);
$("refresh").addEventListener("click", refresh);
$("inspect").addEventListener("click", inspect);
$("close").addEventListener("click", () => window.close());
$("media-form").addEventListener("submit", async event => {
  event.preventDefault();
  if (busy || !inspection) return;
  const source = sources.find(s => s.id === $("sources").value);
  if (!source) return;
  const payload = {version: 8, kind: "media_enqueue", url: source.url, source_kind: source.kind,
    filename: $("filename").value.trim() || "video", selection: $("tracks").value,
    audio_selection: $("audio").value || null, container: $("container").value,
    audio_only: $("audio-only").checked, confirm_destination: true};
  const key = JSON.stringify(payload);
  if (requestKey !== key || !requestId) { requestId = crypto.randomUUID(); requestKey = key; }
  lock(true); $("close").disabled = true;
  $("media-status").textContent = "Choose a filename and location in IDMXL’s Save dialog. Cancel there to stop.";
  try {
    const reply = await chrome.runtime.sendNativeMessage("dev.idmxl.host", {...payload, request_id: requestId});
    if (!reply?.accepted) { if (reply?.error === "user_cancelled") requestId = null; throw reply; }
    if (reply.version !== 8 || reply.request_id !== requestId || !reply.job_id) throw new Error();
    $("media-status").textContent = reply.activation?.queue_started ? "Added to IDMXL. The download queue is running; progress and controls are below and in the app." : "Saved in IDMXL. Open the app to start its queue; the download worker could not be started automatically.";
    $("close").textContent = "Close";
    inspection = null;
  } catch (error) { $("media-status").textContent = mediaError(error); }
  finally { lock(false); $("close").disabled = false; }
});
void refresh().then(() => { if (sources.length) void inspect(); });
