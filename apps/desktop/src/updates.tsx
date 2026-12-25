import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { progressPercent, sizeInMegabytes } from "./format";

type Release = {
  current: string;
  available: boolean;
  version: string;
  notes: string;
  size: number;
};
type Progress = { received: number; total: number };
type Outcome = { version: string; installed: boolean };
type Stage =
  | { name: "hidden" }
  | { name: "checking" }
  | { name: "current"; version: string }
  | { name: "downloading"; release: Release; progress: Progress | null }
  | { name: "ready"; release: Release }
  | { name: "installing"; release: Release }
  | { name: "finished"; outcome: Outcome }
  | { name: "failed"; message: string };

const BUSY = ["checking", "downloading", "installing"];

/**
 * One click finds, downloads, checks and installs a newer version. It stops to
 * ask only while downloads are running, because the restart interrupts them.
 */
export function useUpdates(
  native: boolean,
  running: number,
  formatError: (error: unknown) => string,
) {
  const [stage, setStage] = useState<Stage>({ name: "hidden" });
  const runningNow = useRef(running);
  runningNow.current = running;
  const busy = BUSY.includes(stage.name);

  useEffect(() => {
    if (!native) return;
    invoke<Outcome | null>("update_outcome")
      .then((outcome) => outcome && setStage({ name: "finished", outcome }))
      .catch(() => undefined);
  }, [native]);

  async function install(release: Release) {
    setStage({ name: "installing", release });
    try {
      await invoke("install_update", { version: release.version });
    } catch (e) {
      setStage({ name: "failed", message: formatError(e) });
    }
  }

  async function check() {
    if (busy) return;
    setStage({ name: "checking" });
    let watch: number | undefined;
    try {
      const release = await invoke<Release>("check_updates");
      if (!release.available) {
        setStage({ name: "current", version: release.current });
        return;
      }
      setStage({ name: "downloading", release, progress: null });
      watch = window.setInterval(() => {
        invoke<Progress | null>("update_progress")
          .then((progress) =>
            setStage((now) =>
              now.name === "downloading" ? { ...now, progress } : now,
            ),
          )
          .catch(() => undefined);
      }, 700);
      await invoke("download_update", { version: release.version });
      window.clearInterval(watch);
      if (runningNow.current > 0) setStage({ name: "ready", release });
      else await install(release);
    } catch (e) {
      setStage({ name: "failed", message: formatError(e) });
    } finally {
      window.clearInterval(watch);
    }
  }

  return {
    busy,
    check,
    panel: (
      <UpdatePanel
        stage={stage}
        running={running}
        onInstall={(release) => void install(release)}
        onRetry={() => void check()}
        onClose={() => setStage({ name: "hidden" })}
      />
    ),
  };
}

function UpdatePanel({
  stage,
  running,
  onInstall,
  onRetry,
  onClose,
}: {
  stage: Stage;
  running: number;
  onInstall: (release: Release) => void;
  onRetry: () => void;
  onClose: () => void;
}) {
  if (stage.name === "hidden") return null;
  const release = "release" in stage ? stage.release : null;
  const percent =
    stage.name === "downloading" && stage.progress
      ? progressPercent(stage.progress.received, stage.progress.total)
      : 0;
  return (
    <section
      className={`update-panel ${stage.name}`}
      role={stage.name === "failed" ? "alert" : "status"}
    >
      <strong>
        {stage.name === "checking" && "Checking for updates…"}
        {stage.name === "current" && "IDMXL is up to date"}
        {stage.name === "downloading" &&
          `Downloading IDMXL ${stage.release.version}…`}
        {stage.name === "ready" && `IDMXL ${stage.release.version} is ready`}
        {stage.name === "installing" &&
          `Installing IDMXL ${stage.release.version}…`}
        {stage.name === "finished" &&
          (stage.outcome.installed
            ? `IDMXL was updated to ${stage.outcome.version}`
            : `The update to ${stage.outcome.version} did not finish`)}
        {stage.name === "failed" && "The update did not go through"}
      </strong>
      {stage.name === "current" && (
        <p>You have version {stage.version}, the newest one published.</p>
      )}
      {stage.name === "downloading" && (
        <>
          <div
            className="progress"
            role="progressbar"
            aria-label="Update download"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent}
          >
            <span style={{ width: `${percent}%` }} />
          </div>
          <p>
            {sizeInMegabytes(stage.progress?.received ?? 0)} of{" "}
            {sizeInMegabytes(stage.release.size)}. Your downloads keep running.
          </p>
        </>
      )}
      {stage.name === "ready" && (
        <p>
          {running > 0
            ? `${running === 1 ? "One download is" : `${running} downloads are`} still running. Installing pauses ${running === 1 ? "it" : "them"} for about a minute. Downloads continue where they stopped if their website allows it; others start again.`
            : "Nothing is downloading, so this is a good moment to install it."}
        </p>
      )}
      {stage.name === "installing" && (
        <p>IDMXL closes and opens again by itself in about a minute.</p>
      )}
      {stage.name === "finished" && !stage.outcome.installed && (
        <p>
          You still have the previous version, and your downloads are unchanged.
          You can try again.
        </p>
      )}
      {stage.name === "failed" && <p>{stage.message}</p>}
      {release?.notes && stage.name !== "installing" && (
        <details>
          <summary>What is new</summary>
          <p className="update-notes">{release.notes}</p>
        </details>
      )}
      <div className="update-actions">
        {stage.name === "ready" && (
          <button className="primary" onClick={() => onInstall(stage.release)}>
            Install and restart
          </button>
        )}
        {(stage.name === "failed" ||
          (stage.name === "finished" && !stage.outcome.installed)) && (
          <button className="secondary" onClick={onRetry}>
            Try again
          </button>
        )}
        {!BUSY.includes(stage.name) && (
          <button className="secondary" onClick={onClose}>
            {stage.name === "ready" ? "Later" : "Close"}
          </button>
        )}
      </div>
    </section>
  );
}
