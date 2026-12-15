import { useRef } from "react";
import { ExternalIcon, GitHubIcon } from "./components/Icons";
import { INSTALL_COPY } from "./content/install";
import { CopyChip } from "./CopyChip";

const ALL_LINES = INSTALL_COPY.lines.map((line) => ("comment" in line ? line.comment : line.command)).join("\n");

export function Install() {
  const listRef = useRef<HTMLOListElement | null>(null);

  return (
    <section id={INSTALL_COPY.id} className="install" aria-labelledby={INSTALL_COPY.headingId}>
      <div className="install-glow" aria-hidden="true" />
      <div className="install-inner">
        <h2 id={INSTALL_COPY.headingId} className="install-title">
          {INSTALL_COPY.heading}
          <span className="pin-square" aria-hidden="true" />
        </h2>

        <div className="install-block">
          <div className="install-block-head">
            <span className="install-block-label mono">{INSTALL_COPY.blockLabel}</span>
            <CopyChip text={ALL_LINES} labels={INSTALL_COPY.copy} selectRef={listRef} />
          </div>
          <ol ref={listRef} className="install-commands" aria-label={INSTALL_COPY.commandsLabel}>
            {INSTALL_COPY.lines.map((line) =>
              "comment" in line ? (
                <li key={line.id} className="install-comment mono">
                  <code>{line.comment}</code>
                </li>
              ) : (
                <li key={line.id} className="install-command mono">
                  <span className="install-prompt" aria-hidden="true">
                    $
                  </span>
                  <code>{line.command}</code>
                </li>
              ),
            )}
          </ol>
        </div>

        <p className="install-note">
          <span className="install-note-dot" aria-hidden="true" />
          {INSTALL_COPY.note}
        </p>
        <a
          href={INSTALL_COPY.github.href}
          className="install-link"
          rel="noopener noreferrer"
          aria-label={INSTALL_COPY.github.ariaLabel}
        >
          <GitHubIcon size={18} />
          <span>{INSTALL_COPY.github.label}</span>
          <ExternalIcon size={14} />
        </a>
      </div>
    </section>
  );
}
