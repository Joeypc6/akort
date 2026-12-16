import { BENTO_COPY } from "./content/bento";
import { ExpandableShot } from "./ExpandableShot";

export function Bento() {
  const { connect, browser, updates } = BENTO_COPY;

  return (
    <section id={BENTO_COPY.id} className="bento" aria-labelledby={BENTO_COPY.headingId}>
      <div className="bento-inner">
        <header className="bento-head">
          <p className="bento-eyebrow mono">{BENTO_COPY.eyebrow}</p>
          <h2 id={BENTO_COPY.headingId} className="bento-title">
            {BENTO_COPY.headingLead} <span className="bento-title-muted">{BENTO_COPY.headingMuted}</span>
          </h2>
        </header>

        <div className="bento-grid">
          <article className="bento-card bento-card--connect">
            <h3 className="bento-card-title">{connect.title}</h3>
            <p className="bento-card-body">{connect.body}</p>
            <ExpandableShot
              slug="connect"
              alt={connect.alt}
              className="bento-shot"
              mobileCrop={connect.mobileCrop}
              mobileHeight={connect.mobileHeight}
            />
          </article>

          <article className="bento-card bento-card--browser">
            <p className="chip chip--amber bento-soon">{BENTO_COPY.soonLabel}</p>
            <h3 className="bento-card-title">{browser.title}</h3>
            <p className="bento-card-body">{browser.body}</p>
            <ul className="bento-chips" aria-label={browser.chipsLabel}>
              {browser.chips.map((chip) => (
                <li key={chip.label} className="bento-chip mono" data-selected={chip.selected}>
                  {chip.label}
                </li>
              ))}
            </ul>
          </article>

          <article className="bento-card bento-card--updates">
            <p className="chip chip--amber bento-soon">{BENTO_COPY.soonLabel}</p>
            <h3 className="bento-card-title">{updates.title}</h3>
            <p className="bento-card-body">{updates.body}</p>
            <div className="bento-example">
              <p className="bento-example-label mono">{updates.exampleLabel}</p>
              <p className="bento-status mono">
                <span className="bento-status-dot" aria-hidden="true" />
                <span className="bento-status-text">{updates.status}</span>
                <span className="bento-status-count">{updates.count}</span>
              </p>
            </div>
          </article>
        </div>
      </div>
    </section>
  );
}
