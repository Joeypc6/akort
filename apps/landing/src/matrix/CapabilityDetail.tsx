import { COPY, SUPPORT_LABELS } from "../content/en";
import type { CapabilityKey, CapabilityRow } from "../demo/atlas";

interface CapabilityDetailProps {
  row: CapabilityRow;
  columnKey: CapabilityKey;
}

export function CapabilityDetail({ row, columnKey }: CapabilityDetailProps) {
  const cell = row.capabilities[columnKey];
  const supportMeta = SUPPORT_LABELS[cell.support];
  const columnMeta = COPY.capabilities.columns.find((c) => c.key === columnKey);

  return (
    <div className="matrix-detail" aria-live="polite">
      <div className="matrix-detail-head">
        <div>
          <span className="mono detail-label">Selected capability</span>
          <h3 className="matrix-detail-title">
            {row.label} · {columnMeta?.label ?? columnKey}
          </h3>
          <p className="matrix-detail-sub mono">
            {row.subtitle} · {row.connectionLabel}
          </p>
        </div>
        <span className={`support-badge support-${cell.support} mono`}>
          <span aria-hidden="true">{supportMeta.glyph}</span>
          <span>{supportMeta.label}</span>
        </span>
      </div>
      <p className="matrix-detail-reason">{cell.reason}</p>
      <p className="matrix-detail-footnote mono">
        Example capabilities only. Live support depends on adapter discovery, model, account, host
        policy, and turn. This page never initiates local discovery or Custom ACP permission review.
      </p>
    </div>
  );
}
