// Shared by the detector and trusted extension picker. Never display query tokens.
export const MEDIA_PERMISSIONS = {
  permissions: ["webRequest"], origins: ["http://*/*", "https://*/*"],
};
export function mediaUrl(value) {
  try {
    if (typeof value !== "string" || value.length > 8192) return null;
    const u = new URL(value);
    if (!["http:", "https:"].includes(u.protocol) || u.username || u.password) return null;
    u.hash = "";
    return u.href.length <= 8192 ? u.href : null;
  } catch { return null; }
}
export function youtubePage(value) {
  const url = mediaUrl(value);
  if (!url) return null;
  const parsed = new URL(url);
  if (parsed.port) return null;
  const watchHosts = ["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com"];
  let id;
  if (parsed.hostname === "youtu.be") id = parsed.pathname.slice(1);
  else if (watchHosts.includes(parsed.hostname) && parsed.pathname === "/watch") id = parsed.searchParams.get("v");
  else if (watchHosts.includes(parsed.hostname) || parsed.hostname === "www.youtube-nocookie.com") {
    id = /^\/(?:shorts|embed)\/([\w-]{11})$/.exec(parsed.pathname)?.[1];
  }
  return /^[\w-]{11}$/.test(id || "") ? "https://www.youtube.com/watch?v=" + id : null;
}
export function mediaKind(value, contentType = "", element = false) {
  const url = mediaUrl(value);
  if (!url) return null;
  const path = new URL(url).pathname.toLowerCase();
  const mime = contentType.split(";")[0].trim().toLowerCase();
  if (/\.(?:m4s|ts|vtt|srt|key)$/.test(path)) return null;
  if (/(?:^|\/)(?:init(?:ialization)?|seg(?:ment)?|chunk)[-_.\d].*\.(?:mp4|webm|aac)$/.test(path)) return null;
  if (path.endsWith(".m3u8") || ["application/vnd.apple.mpegurl", "application/x-mpegurl", "audio/mpegurl", "audio/x-mpegurl"].includes(mime)) return "hls";
  if (path.endsWith(".mpd") || mime === "application/dash+xml") return "dash";
  if (element || /\.(?:mp4|webm|mov|mkv|m4v|mp3|m4a|ogg|ogv|wav|flac|aac)$/.test(path) || /^(?:video\/(?:mp4|webm|quicktime|x-matroska)|audio\/(?:mpeg|mp4|webm|ogg|wav|flac|aac))$/.test(mime)) return "direct";
  return null;
}
export function mediaLabel(candidate) {
  const u = new URL(candidate.url);
  if (candidate.kind === "page") return "Video on " + u.hostname.replace(/^www\./, "");
  let name = u.pathname.split("/").pop() || "stream";
  try { name = decodeURIComponent(name); } catch {}
  return `${candidate.kind === "direct" ? "File" : candidate.kind.toUpperCase()} · ${u.hostname} · ${name.replace(/[\x00-\x1f\x7f]/g, "").slice(0, 100)}`;
}
export function preferredTrack(choices) {
  return [...choices].filter(c => c.role !== "audio")
    .sort((a, b) => (b.height || 0) - (a.height || 0) || (b.width || 0) - (a.width || 0))[0] || choices[0];
}
export function preferredContainer(source) {
  const extension = new URL(source.url).pathname.toLowerCase().split(".").pop();
  return source.kind === "direct" && ["mp4", "mkv", "webm", "mov", "m4a", "mp3", "ogg", "wav"].includes(extension) ? extension : "mkv";
}
export function matchingAudio(inspection, main) {
  if (!main || main.role === "audio" || inspection.kind === "page" && main.role === "muxed") return [];
  return inspection.choices.filter(c => c.role === "audio" &&
    (inspection.kind !== "hls" || main.group != null && main.group === c.group));
}
export function mediaError(error) {
  const code = error?.error || error?.message || "";
  const messages = {
    user_cancelled: "Download canceled. No media was added.",
    live_media_unsupported: "This is a live stream. IDMXL currently downloads finished videos only.",
    unsupported_media_protection_or_timeline: "This stream is encrypted or uses a timeline IDMXL does not yet support.",
    private_network_blocked: "Browser media downloads currently require a public internet source.",
    media_audio_selection_required: "Choose an audio track for this video quality.",
    media_audio_group_mismatch: "Choose an audio track that matches this video quality.",
    media_selection_changed: "The available tracks changed. Find the tracks again.",
    media_extension_mismatch: "The filename extension must match your chosen container.",
    destination_exists: "A file already exists there. Choose another filename.",
    destination_in_use: "Another download uses this filename. Choose another one.",
    invalid_media_manifest: "This response is not a supported media playlist.",
    video_resolver_missing: "Update the IDMXL desktop app to find video tracks from websites.",
    video_resolver_untrusted: "The video resolver files did not pass verification. Repair the IDMXL installation.",
    video_resolver_failed: "The desktop app could not start its video resolver.",
    video_resolver_timeout: "The website took too long to respond. Try Find qualities again.",
    video_page_unavailable: "IDMXL could not read this video page. The site may require a sign-in or use an unsupported player.",
    video_page_no_formats: "This page did not offer any supported downloadable audio or video tracks.",
    video_page_https_required: "Opening a video from its page requires a secure HTTPS address.",
    unsupported_message: "Update the IDMXL app to use the new video grabber.",
  };
  if (messages[code]) return messages[code];
  if (/not found/i.test(code)) return "IDMXL is not connected. Check the connection in the extension popup.";
  return "This source could not be opened. It may require a browser login, have expired, or use an unsupported format. Play the video again and refresh the sources.";
}
