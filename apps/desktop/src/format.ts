/** "1h 05m", "4m 09s" or "12s": enough to plan around, without false precision. */
export function duration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "";
  const total = Math.ceil(seconds);
  const two = (n: number) => String(n).padStart(2, "0");
  if (total >= 86400)
    return `${Math.floor(total / 86400)}d ${two(Math.floor((total % 86400) / 3600))}h`;
  if (total >= 3600)
    return `${Math.floor(total / 3600)}h ${two(Math.floor((total % 3600) / 60))}m`;
  if (total >= 60) return `${Math.floor(total / 60)}m ${two(total % 60)}s`;
  return `${total}s`;
}

const MEGABYTE = 1024 * 1024;
/** Limits are saved in bytes per second and shown in the unit of the speed display. */
export function limitToMegabytes(bytes: number | string): string {
  const value = Number(bytes) / MEGABYTE;
  if (!Number.isFinite(value) || value <= 0) return "0";
  return String(Number(value.toFixed(value < 1 ? 3 : 2)));
}
/** Returns null for text that is not a usable limit. */
export function megabytesToLimit(text: string): number | null {
  const value = Number(text.trim().replace(",", ".") || "0");
  if (!Number.isFinite(value) || value < 0 || value > 100_000) return null;
  return value === 0 ? 0 : Math.max(1024, Math.round(value * MEGABYTE));
}

/** Why a download is waiting, from the last response. Zero means no response. */
export function waitingLabel(status: number | null | undefined): string {
  if (status === 0) return "Waiting for connection";
  if (status == null || status === 429 || status === 503)
    return "Waiting for server";
  return "Server error, retrying";
}

export function progressPercent(received: number, total: number): number {
  if (!(total > 0) || !(received > 0)) return 0;
  return Math.min(100, Math.floor((received / total) * 100));
}
export function sizeInMegabytes(bytes: number): string {
  return `${(Math.max(0, bytes) / MEGABYTE).toFixed(1)} MB`;
}
