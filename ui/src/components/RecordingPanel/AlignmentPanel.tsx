/**
 * AlignmentPanel - Line up the voices in time for the recording and the stream
 *
 * One card under the recording card. Off, the recording and the stream take
 * every voice as it arrives. On, each voice is held back so that a beat played
 * together falls at the same place in the file, and the card says whose beat it
 * is lined up to and how long this app's own voice is held back. What the
 * person hears does not change either way.
 */

import { useTranslation } from "react-i18next";
import type { AlignmentChange, AlignmentStatus, Participant } from "../../lib/tauri";
import "./RecordingPanel.css";

export interface AlignmentPanelProps {
  status: AlignmentStatus;
  /** The people in the room, for the choice of whose beat */
  participants: Pick<Participant, "id" | "name">[];
  /** This app's own id, which is not offered as "someone" */
  ownId?: string | null;
  error?: string | null;
  onChange: (change: AlignmentChange) => void;
}

/** The value of the choice of whose beat: `self`, `nobody` or `peer:<id>` */
export function referenceValue(status: Pick<AlignmentStatus, "reference" | "reference_peer">): string {
  return status.reference === "peer" ? `peer:${status.reference_peer ?? ""}` : status.reference;
}

function choiceToChange(value: string): AlignmentChange {
  if (value.startsWith("peer:")) return { reference: { kind: "peer", peer: value.slice(5) } };
  return { reference: { kind: value === "nobody" ? "nobody" : "self" } };
}

function ms(value: number): string {
  return `${Math.round(value)} ms`;
}

export function AlignmentPanel({ status, participants, ownId = null, error = null, onChange }: AlignmentPanelProps) {
  const { t } = useTranslation();
  const others = participants.filter((p) => p.id !== ownId);
  const chosen = referenceValue(status);

  return (
    <div className="recording-panel" data-testid="alignment-panel" data-on={status.on}>
      <div className="recording-panel__header">
        <span className="recording-panel__title">{t("alignment.title")}</span>
      </div>

      <label className="recording-panel__option">
        <input
          type="checkbox"
          data-testid="alignment-on"
          checked={status.on}
          onChange={(e) => onChange({ on: e.target.checked })}
        />
        <span>{t("alignment.on")}</span>
      </label>
      <span className="recording-panel__note" data-testid="alignment-sharing">
        {t("alignment.sharing")}
      </span>

      {status.on && (
        <>
          <label className="recording-panel__option">
            <span>{t("alignment.reference")}</span>
            <select
              data-testid="alignment-reference"
              value={chosen}
              onChange={(e) => onChange(choiceToChange(e.target.value))}
            >
              <option value="self">{t("alignment.referenceSelf")}</option>
              {others.map((p) => (
                <option key={p.id} value={`peer:${p.id}`}>
                  {p.name}
                </option>
              ))}
              <option value="nobody">{t("alignment.referenceNobody")}</option>
            </select>
          </label>

          <label className="recording-panel__option">
            <span>{t("alignment.extra")}</span>
            <input
              type="number"
              data-testid="alignment-extra"
              min={0}
              max={500}
              step={5}
              value={status.extra_ms}
              onChange={(e) => {
                const value = e.currentTarget.valueAsNumber;
                if (Number.isFinite(value)) onChange({ extra_ms: value });
              }}
            />
            <span>ms</span>
          </label>

          {status.own_delay_ms !== null && (
            <span className="recording-panel__note" data-testid="alignment-own-delay">
              {t("alignment.ownDelay", { value: ms(status.own_delay_ms) })}
            </span>
          )}
          <span className="recording-panel__note">{t("alignment.note")}</span>
        </>
      )}

      {error && (
        <span className="recording-panel__error" role="alert" data-testid="alignment-error">
          {error}
        </span>
      )}
    </div>
  );
}

export default AlignmentPanel;
