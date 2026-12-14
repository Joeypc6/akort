import { useMemo, useState } from "react";
import { COPY, SUPPORT_LABELS } from "../content/en";
import { CAPABILITY_ROWS, type CapabilityKey } from "../demo/atlas";
import { collectPaged } from "../demo/pages";
import {
  filterCapabilityRows,
  getCapabilityRow,
  type ExampleAction,
  type ExampleState,
  type MatrixFilter,
} from "../demo/scenario";
import { CapabilityDetail } from "./CapabilityDetail";

interface CapabilityMatrixProps {
  state: ExampleState;
  dispatch: (action: ExampleAction) => void;
}

const MATRIX_PAGE_SIZE = 8;

const FILTER_TABS: readonly { id: MatrixFilter; label: string }[] = [
  { id: "all", label: "All 17" },
  { id: "connected", label: "Connected 7" },
  { id: "custom_acp", label: "Custom ACP 2" },
  { id: "local_v1", label: "Local /v1" },
];

export function CapabilityMatrix({ state, dispatch }: CapabilityMatrixProps) {
  const [mobileMode, setMobileMode] = useState<"table" | "cards">("table");

  const filteredRows = useMemo(
    () => filterCapabilityRows(CAPABILITY_ROWS, state.matrixFilter, state.matrixQuery),
    [state.matrixFilter, state.matrixQuery],
  );

  const paged = useMemo(
    () => collectPaged(filteredRows, state.matrixPagesLoaded, MATRIX_PAGE_SIZE),
    [filteredRows, state.matrixPagesLoaded],
  );

  const selectedRow = getCapabilityRow(state.selectedCell.rowId);
  const hasActiveFilters = state.matrixFilter !== "all" || state.matrixQuery.trim().length > 0;

  return (
    <div className="module-shell">
      <div className="matrix-header-stack">
        <div className="matrix-controls-row">
          <div className="filter-pills" role="group" aria-label="Filter harnesses by connection">
            {FILTER_TABS.map((tab) => (
              <button
                key={tab.id}
                type="button"
                className={`filter-pill mono${state.matrixFilter === tab.id ? " is-active" : ""}`}
                aria-pressed={state.matrixFilter === tab.id}
                onClick={() => dispatch({ type: "set_matrix_filter", filter: tab.id })}
              >
                {tab.label}
              </button>
            ))}
          </div>

          <div className="matrix-search-group">
            <label className="sr-only" htmlFor="matrix-search">
              {COPY.capabilities.searchLabel}
            </label>
            <input
              id="matrix-search"
              type="search"
              className="text-input mono"
              value={state.matrixQuery}
              placeholder={COPY.capabilities.searchPlaceholder}
              onChange={(event) =>
                dispatch({ type: "set_matrix_query", query: event.target.value })
              }
            />
            {hasActiveFilters ? (
              <button
                type="button"
                className="btn-ghost mono"
                onClick={() => dispatch({ type: "clear_matrix_filters" })}
              >
                {COPY.capabilities.clearFilters}
              </button>
            ) : null}
            <div className="segmented mobile-only-seg" role="group" aria-label="Matrix layout">
              <button
                type="button"
                className={`seg-btn${mobileMode === "table" ? " is-active" : ""}`}
                aria-pressed={mobileMode === "table"}
                onClick={() => setMobileMode("table")}
              >
                {COPY.capabilities.viewTable}
              </button>
              <button
                type="button"
                className={`seg-btn${mobileMode === "cards" ? " is-active" : ""}`}
                aria-pressed={mobileMode === "cards"}
                onClick={() => setMobileMode("cards")}
              >
                {COPY.capabilities.viewCards}
              </button>
            </div>
          </div>
        </div>

        <div className="matrix-legend-row mono">
          <span className="example-tag">{COPY.capabilities.badge}</span>
          <span>
            Showing {paged.startIndex}–{paged.endIndex} of {paged.total} harnesses (7 connected, 9
            available, 1 disabled)
          </span>
          <div className="legend-items" aria-label="Capability legend">
            <span>● Supported</span>
            <span>◐ Partial</span>
            <span>— Unavailable</span>
            <span>? Unknown</span>
          </div>
        </div>
      </div>

      {paged.items.length === 0 ? (
        <div className="empty-state">
          <p>No harnesses match “{state.matrixQuery}”.</p>
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "clear_matrix_filters" })}
          >
            {COPY.capabilities.clearFilters}
          </button>
        </div>
      ) : mobileMode === "cards" ? (
        <div className="matrix-cards">
          {paged.items.map((row) => (
            <div key={row.id} className="matrix-card">
              <div className="matrix-card-head">
                <div>
                  <div className="harness-name">{row.label}</div>
                  <div className="harness-sub mono">{row.subtitle}</div>
                </div>
                <span className={`conn-dot conn-${row.connection} mono`}>
                  {row.connectionLabel}
                </span>
              </div>
              <div className="matrix-card-grid">
                {COPY.capabilities.columns.map((col) => {
                  const key = col.key as CapabilityKey;
                  const cell = row.capabilities[key];
                  const meta = SUPPORT_LABELS[cell.support];
                  const isSelected =
                    state.selectedCell.rowId === row.id && state.selectedCell.key === key;
                  return (
                    <button
                      key={key}
                      type="button"
                      className={`matrix-card-cell mono${isSelected ? " is-selected" : ""}`}
                      aria-pressed={isSelected}
                      title={cell.reason}
                      onClick={() =>
                        dispatch({ type: "select_matrix_cell", rowId: row.id, key })
                      }
                    >
                      <span className="matrix-card-col">{col.label}</span>
                      <span className={`support-glyph support-${cell.support}`}>
                        {meta.glyph} {meta.label}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      ) : (
        <div className="matrix-scroll" role="region" aria-label="Harness capability comparison table">
          <table className="capability-table">
            <thead>
              <tr>
                <th scope="col" className="sticky-col">
                  Harness
                </th>
                {COPY.capabilities.columns.map((col) => (
                  <th key={col.key} scope="col" className="cap-col mono">
                    {col.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {paged.items.map((row) => (
                <tr key={row.id} className={row.connection === "disabled" ? "is-disabled-row" : ""}>
                  <th scope="row" className="sticky-col">
                    <div className="harness-cell">
                      <div className="harness-title-line">
                        <span className="harness-name">{row.label}</span>
                        <span className={`conn-pill conn-${row.connection} mono`}>
                          {row.connectionLabel}
                        </span>
                      </div>
                      <span className="harness-sub mono">{row.subtitle}</span>
                    </div>
                  </th>
                  {COPY.capabilities.columns.map((col) => {
                    const key = col.key as CapabilityKey;
                    const cell = row.capabilities[key];
                    const meta = SUPPORT_LABELS[cell.support];
                    const isSelected =
                      state.selectedCell.rowId === row.id && state.selectedCell.key === key;
                    return (
                      <td key={key} className="cap-cell">
                        <button
                          type="button"
                          className={`cap-btn support-${cell.support}${isSelected ? " is-selected" : ""}`}
                          aria-pressed={isSelected}
                          aria-label={`${row.label}, ${col.label}: ${meta.label}`}
                          title={cell.reason}
                          onClick={() =>
                            dispatch({ type: "select_matrix_cell", rowId: row.id, key })
                          }
                        >
                          <span aria-hidden="true">{meta.glyph}</span>
                        </button>
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {paged.hasMore ? (
        <div className="matrix-more">
          <button
            type="button"
            className="btn-ghost mono"
            onClick={() => dispatch({ type: "load_more_matrix" })}
          >
            {COPY.capabilities.showMore} ({paged.total - paged.endIndex} remaining)
          </button>
        </div>
      ) : null}

      <CapabilityDetail row={selectedRow} columnKey={state.selectedCell.key} />
    </div>
  );
}
