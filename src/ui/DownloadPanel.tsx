import { useEffect, useState } from "react";
import type { Download } from "../lib/appIpc";
import { addSample, bytes, speed, timeLeft, type Sample } from "../lib/rate";
import { Notice } from "./controls";

const STEP: Record<string, string> = {
  tools: "Getting the tools",
  python: "Setting up Python",
  packages: "Installing packages",
  check: "Checking every file",
};

/** The backend's sentences about a download that did not get through. */
const NETWORK = /connection|does not answer|could not be downloaded/i;

/** The measured speed of a running download, in bytes per second. */
function useSpeed(d: Download): number | null {
  const [samples, setSamples] = useState<Sample[]>([]);
  const running = d.state === "installing" && d.step === "model";
  useEffect(() => {
    setSamples((s) => (running ? addSample(s, { at: Date.now(), bytes: d.done_bytes }) : []));
  }, [running, d.step, d.done_bytes]);
  return speed(samples);
}

/** Something big that is fetched once: start, progress, stop, go on, what went wrong. A download goes on while the
 *  person looks at other pages. */
export default function DownloadPanel({
  name,
  size,
  status,
  onInstall,
  onCancel,
  onLog,
  children,
}: {
  name: string;
  /** In words, for before the backend knows the exact size. */
  size: string;
  status: Download;
  onInstall: () => void;
  onCancel: () => void;
  /** Shows what a failed installation wrote down. */
  onLog: () => void;
  /** What to show once it is there. */
  children?: React.ReactNode;
}) {
  const perSecond = useSpeed(status);
  const { state, step, done_bytes: done, total_bytes: total, free_bytes: free, need_bytes } = status;
  const missing = Math.max(0, total - done);
  const need = need_bytes ?? missing;
  const tooFull = free !== null && missing > 0 && free < need;

  if (state === "ready") return <>{children ?? <Notice kind="good">{name} is ready.</Notice>}</>;
  if (state === "unsupported") return <Notice kind="plain">{status.error ?? "This Mac can’t run it."}</Notice>;
  if (state === "installing" && step !== "model") {
    // Nobody can tell how far these steps are, so the bar stands still and only the words change.
    return (
      <div className="download">
        <div className="download-head">
          <strong>{`${STEP[step ?? ""] ?? "Getting ready"}…`}</strong>
          <button type="button" className="btn btn-small" onClick={onCancel}>
            Stop
          </button>
        </div>
        <div className="bar bar-open" role="progressbar" aria-label={`Installation of ${name}`} aria-valuetext={STEP[step ?? ""] ?? "Getting ready"} />
        <p className="muted small">{step === "check" ? "Almost done." : "This takes about half a minute. Then the download begins."}</p>
      </div>
    );
  }
  if (state === "installing") {
    const share = total > 0 ? Math.min(1, done / total) : 0;
    const left = timeLeft(missing, perSecond);
    const counted = total > 0 && done > 0 ? `${bytes(Math.min(done, total))} of ${bytes(total)}` : null;
    const words = [counted, left].filter(Boolean).join(", ");
    return (
      <div className="download">
        <div className="download-head">
          <strong>Downloading…</strong>
          <button type="button" className="btn btn-small" onClick={onCancel}>
            Stop
          </button>
        </div>
        <div className="bar" role="progressbar" aria-label={`Download of ${name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(share * 100)} aria-valuetext={words || "starting"}>
          <div className="bar-fill" style={{ transform: `scaleX(${share})` }} />
        </div>
        <p className="muted small tabular">{words || "This takes a moment."}</p>
      </div>
    );
  }
  const begun = done > 0 && total > 0;
  return (
    <div className="download">
      {state === "failed" && <Notice kind="bad">{status.error ?? "The download did not finish."}</Notice>}
      {state === "failed" && NETWORK.test(status.error ?? "") && (
        <p className="muted small">Are you online? Some company networks need a proxy, and Atlas can’t download through a proxy. Try another network then.</p>
      )}
      {tooFull && (
        <Notice kind="warn">
          Your disk has {bytes(free)} free, but {bytes(need)} are needed. Make some room first; this page notices by itself.
        </Notice>
      )}
      <div className="download-head">
        <div className="field-line">
          <button type="button" className="btn btn-primary" disabled={tooFull} onClick={onInstall}>
            {state === "failed" ? "Try again" : begun ? "Continue the download" : `Download ${name}`}
          </button>
          {state === "failed" && (
            <button type="button" className="btn" onClick={onLog}>
              Show log
            </button>
          )}
        </div>
        <span className="muted small tabular">{begun ? `${bytes(done)} of ${bytes(total)} are already here` : total > 0 ? bytes(total) : size}</span>
      </div>
    </div>
  );
}
