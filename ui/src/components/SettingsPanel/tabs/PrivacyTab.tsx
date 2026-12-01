/**
 * PrivacyTab - What jamuru sends from this machine, and the questions about it
 *
 * Holds the usage reporting switch and the one-off question about a
 * hang found at startup. Both are decisions about sending data, so
 * they sit apart from the diagnostics that help the user fix their setup.
 * Shares its styling with the diagnostics tab.
 */

import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import type { Hang, HangStage } from "../../../lib/tauri";
import "./TabContent.css";
import "./DiagnosticsTab.css";

export interface PrivacyTabProps {
  /** A hang found at startup while usage reporting is off; `null`/undefined = nothing to ask about */
  previousHang?: Hang | null;
  /** Answers the pending hang report (renders the section while set, together with `previousHang`) */
  onSendPreviousHang?: (send: boolean) => void;
  /** Set once the pending hang report has been answered, to show a short confirmation instead */
  previousHangAnswered?: boolean;
  /** Whether "send" also attaches the current jamuru.log (true before the app's 1.0.0 release) */
  previousHangAttachesLog?: boolean;
  /** Whether usage reporting is on (off by default) */
  usageReporting?: boolean;
  /** Turn usage reporting on or off (renders the usage reporting section) */
  onUsageReportingChange?: (enabled: boolean) => void;
  /** The lines the next report will contain; null/undefined = not shown yet */
  usagePreview?: string | null;
  /** Show (or refresh) what would be sent */
  onShowUsagePreview?: () => void;
  /** Why what would be sent could not be read */
  usagePreviewError?: string | null;
}

function stageLabel(stage: HangStage, t: TFunction): string {
  switch (stage) {
    case "app_exit":
      return t("settings.privacy.previousHang.stageAppExit");
    case "restart":
      return t("settings.privacy.previousHang.stageRestart");
    case "update_apply":
      return t("settings.privacy.previousHang.stageUpdateApply");
    case "device_open":
      return t("settings.privacy.previousHang.stageDeviceOpen");
    case "unknown":
      return t("settings.privacy.previousHang.stageUnknown");
  }
}

function PreviousHangSection({
  previousHang,
  onSendPreviousHang,
  previousHangAnswered,
  previousHangAttachesLog,
}: Pick<
  PrivacyTabProps,
  "previousHang" | "onSendPreviousHang" | "previousHangAnswered" | "previousHangAttachesLog"
>) {
  const { t } = useTranslation();

  if (!onSendPreviousHang || !previousHang) return null;

  if (previousHangAnswered) {
    return (
      <div className="diagnostics-tab__usage" data-testid="privacy-previous-hang">
        <p className="diagnostics-tab__description">
          {t("settings.privacy.previousHang.thanks")}
        </p>
      </div>
    );
  }

  return (
    <div className="diagnostics-tab__usage" data-testid="privacy-previous-hang">
      <span className="diagnostics-tab__problems-title">
        {t("settings.privacy.previousHang.title")}
      </span>
      <p className="diagnostics-tab__description">
        {previousHangAttachesLog
          ? t(
              "settings.privacy.previousHang.descriptionWithLog",
              { stage: stageLabel(previousHang.stage, t) }
            )
          : t(
              "settings.privacy.previousHang.description",
              { stage: stageLabel(previousHang.stage, t) }
            )}
      </p>
      <div className="diagnostics-tab__usage-actions">
        <button
          className="diagnostics-tab__rerun-btn"
          onClick={() => onSendPreviousHang(true)}
          type="button"
          data-testid="privacy-previous-hang-send"
        >
          {t("settings.privacy.previousHang.send")}
        </button>
        <button
          className="diagnostics-tab__rerun-btn"
          onClick={() => onSendPreviousHang(false)}
          type="button"
          data-testid="privacy-previous-hang-dismiss"
        >
          {t("settings.privacy.previousHang.dismiss")}
        </button>
      </div>
    </div>
  );
}

function UsageReportingSection({
  usageReporting = false,
  onUsageReportingChange,
  usagePreview,
  onShowUsagePreview,
  usagePreviewError,
}: Pick<
  PrivacyTabProps,
  | "usageReporting"
  | "onUsageReportingChange"
  | "usagePreview"
  | "onShowUsagePreview"
  | "usagePreviewError"
>) {
  const { t } = useTranslation();

  if (!onUsageReportingChange) return null;

  const previewShown = usagePreview !== null && usagePreview !== undefined;

  return (
    <div className="diagnostics-tab__usage" data-testid="privacy-usage">
      <span className="diagnostics-tab__problems-title">
        {t("settings.privacy.usageTitle")}
      </span>
      <label className="diagnostics-tab__switch">
        <input
          type="checkbox"
          role="switch"
          checked={usageReporting}
          onChange={(e) => onUsageReportingChange(e.target.checked)}
          data-testid="privacy-usage-toggle"
          data-checked={usageReporting}
        />
        <span>{t("settings.privacy.usageToggle")}</span>
      </label>
      <p className="diagnostics-tab__description">
        {t("settings.privacy.usageDescription")}
      </p>
      <p className="diagnostics-tab__description">
        {t("settings.privacy.usageSent")}
      </p>
      <p className="diagnostics-tab__description">
        {t("settings.privacy.usageNotSent")}
      </p>
      <p className="diagnostics-tab__description">
        {t("settings.privacy.usageDeviceNames")}
      </p>
      <p className="diagnostics-tab__description">
        {t("settings.privacy.usageIdNote")}
      </p>
      <div>
        <button
          className="diagnostics-tab__rerun-btn"
          onClick={onShowUsagePreview}
          type="button"
          data-testid="privacy-usage-show"
        >
          {t("settings.privacy.usageShow")}
        </button>
      </div>
      {previewShown && (
        <div data-testid="privacy-usage-preview">
          {usagePreview.trim() === "" ? (
            <p className="diagnostics-tab__description">
              {usageReporting
                ? t("settings.privacy.usagePreviewEmpty")
                : t("settings.privacy.usagePreviewOff")}
            </p>
          ) : (
            <pre className="diagnostics-tab__usage-lines">{usagePreview}</pre>
          )}
        </div>
      )}
      {usagePreviewError && (
        <p className="diagnostics-tab__log-error" role="alert">
          {usagePreviewError}
        </p>
      )}
    </div>
  );
}

export function PrivacyTab({
  previousHang,
  onSendPreviousHang,
  previousHangAnswered,
  previousHangAttachesLog,
  usageReporting,
  onUsageReportingChange,
  usagePreview,
  onShowUsagePreview,
  usagePreviewError,
}: PrivacyTabProps) {
  return (
    <div className="tab-content privacy-tab">
      <PreviousHangSection
        previousHang={previousHang}
        onSendPreviousHang={onSendPreviousHang}
        previousHangAnswered={previousHangAnswered}
        previousHangAttachesLog={previousHangAttachesLog}
      />
      <UsageReportingSection
        usageReporting={usageReporting}
        onUsageReportingChange={onUsageReportingChange}
        usagePreview={usagePreview}
        onShowUsagePreview={onShowUsagePreview}
        usagePreviewError={usagePreviewError}
      />
    </div>
  );
}

export default PrivacyTab;
