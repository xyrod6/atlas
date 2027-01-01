import { useCallback, useState } from "react";
import { useAtlas, useRoomPoll } from "../app/data";
import { modelCancel, modelInstall, modelLogOpen, modelRemove, modelStatus, type ModelStatus, type Result } from "../lib/appIpc";
import { bytes } from "../lib/rate";
import DownloadPanel from "../ui/DownloadPanel";
import { ExternalLink, Group, Notice, Row } from "../ui/controls";

export default function ModelPanel({ settings }: { settings?: boolean }) {
  const { model, setModel } = useAtlas();
  const [error, setError] = useState<string | null>(null);
  const take = useCallback(
    (r: Result<ModelStatus>) => {
      if (r.ok) setModel(r.value);
      setError(r.ok ? null : r.error);
    },
    [setModel],
  );
  const look = useCallback(() => void modelStatus().then((r) => r.ok && setModel(r.value)), [setModel]);
  useRoomPoll(look, model?.state);

  if (!model) return <p className="muted">One moment…</p>;
  if (model.state === "unsupported") {
    return (
      <Notice kind="plain">
        {model.error ?? "The fast model doesn’t run on this Mac."} Atlas works without it: your planner then does every step, which takes longer.
      </Notice>
    );
  }
  const other = model.other_model;
  return (
    <>
      {settings && other && (
        <Notice kind={other.problem ? "warn" : "plain"}>
          {other.problem ? `Your own model in ${other.folder} cannot be used, so no fast model is running. ${other.problem}` : `Using your own model from ${other.folder}. Atlas has not checked it.`}
        </Notice>
      )}
      <Group>
        <div className="pad">
          <DownloadPanel name="Sleight-2B" size="2.2 GB" status={model} onInstall={() => void modelInstall().then(take)} onCancel={() => void modelCancel().then(take)} onLog={() => void modelLogOpen().then((r) => setError(r.ok ? null : r.error))}>
            <Notice kind="good">Sleight-2B is on your Mac and ready.</Notice>
          </DownloadPanel>
        </div>
        {settings && model.state === "ready" && (
          <>
            {model.version && <Row label="Version">{<span className="muted">{model.version}</span>}</Row>}
            {model.total_bytes > 0 && <Row label="Size on your disk">{<span className="muted tabular">{bytes(model.total_bytes)}</span>}</Row>}
            <Row label="Remove it" hint="Frees the space. You can download it again at any time.">
              <button type="button" className="btn" onClick={() => void modelRemove().then(take)}>
                Remove
              </button>
            </Row>
          </>
        )}
      </Group>
      {error && <Notice kind="bad">{error}</Notice>}
      <ul className="points">
        <li>It does the simple steps it is sure of in tens of milliseconds.</li>
        <li>It runs on your Mac and sends nothing itself.</li>
        <li>Your planner does the rest. To save time Atlas asks it along with the fast model.</li>
      </ul>
      {!settings && (
        <p className="muted small">
          Open to everyone: <ExternalLink to="sleight">Sleight-2B on Hugging Face</ExternalLink>
        </p>
      )}
    </>
  );
}
