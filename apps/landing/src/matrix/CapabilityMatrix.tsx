import { COPY, SUPPORT_LABELS } from "../content/en";
import { CAPABILITY_ROWS, type CapabilityKey } from "./capabilities";

const LEGEND = Object.values(SUPPORT_LABELS);

export function CapabilityMatrix() {
  return (
    <figure className="matrix">
      <div className="matrix-scroll" role="region" aria-label={COPY.capabilities.tableLabel} tabIndex={0}>
        <table className="capability-table">
          <thead>
            <tr>
              <th scope="col" className="sticky-col">
                {COPY.capabilities.harness}
              </th>
              {COPY.capabilities.columns.map((col) => (
                <th key={col.key} scope="col" className="cap-col mono">
                  {col.label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {CAPABILITY_ROWS.map((row) => (
              <tr key={row.id}>
                <th scope="row" className="sticky-col">
                  <span className="harness-name">{row.label}</span>
                  <span className="harness-sub mono">{row.kind}</span>
                </th>
                {COPY.capabilities.columns.map((col) => {
                  const key: CapabilityKey = col.key;
                  const cell = row.capabilities[key];
                  const meta = SUPPORT_LABELS[cell.support];
                  return (
                    <td
                      key={key}
                      className={`cap-cell support-${cell.support}`}
                      title={cell.reason}
                    >
                      <span aria-hidden="true">{meta.glyph}</span>
                      <span className="sr-only">
                        {meta.label}. {cell.reason}
                      </span>
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <figcaption className="matrix-foot mono">
        <span className="legend-items">
          {LEGEND.map((item) => (
            <span key={item.label}>
              {item.glyph} {item.label}
            </span>
          ))}
        </span>
        <span>{COPY.capabilities.footnote}</span>
      </figcaption>
    </figure>
  );
}
