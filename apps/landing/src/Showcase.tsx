import { useRef, useState, type KeyboardEvent } from "react";
import { GitHubIcon } from "./components/Icons";
import { CopyChip } from "./CopyChip";
import { COPY, GITHUB_URL } from "./content/en";
import { RELEASE_CATALOG } from "./releases";

const TABS = COPY.showcase.tabs;

export function Showcase() {
  const [active, setActive] = useState(0);
  const tabRefs = useRef<(HTMLButtonElement | null)[]>([]);

  function selectTab(index: number) {
    const next = (index + TABS.length) % TABS.length;
    setActive(next);
    tabRefs.current[next]?.focus();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    switch (event.key) {
      case "ArrowRight":
      case "ArrowDown":
        event.preventDefault();
        selectTab(index + 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        event.preventDefault();
        selectTab(index - 1);
        break;
      case "Home":
        event.preventDefault();
        selectTab(0);
        break;
      case "End":
        event.preventDefault();
        selectTab(TABS.length - 1);
        break;
    }
  }

  return (
    <section id="showcase" className="hero-section" aria-labelledby="hero-heading">
      <div className="container">
        <div className="hero-copy">
          <h1 id="hero-heading" className="hero-title">
            {COPY.hero.headline}
          </h1>
          <p className="hero-subcopy">{COPY.hero.subcopy}</p>
          <div className="hero-cta-row">
            <a href="#download" className="btn-primary">
              {COPY.hero.primaryCta}
            </a>
            <CopyChip command={RELEASE_CATALOG.cli.launchCommand} label={COPY.hero.cliLabel} />
            <a
              href={GITHUB_URL}
              className="license-badge mono"
              rel="noopener noreferrer"
              aria-label={COPY.github.licenseAriaLabel}
            >
              <GitHubIcon size={14} />
              <span>{COPY.github.license}</span>
            </a>
          </div>
        </div>

        <div className="showcase">
          <div className="showcase-tabs" role="tablist" aria-label={COPY.showcase.label}>
            {TABS.map((tab, index) => (
              <button
                key={tab.slug}
                ref={(node) => {
                  tabRefs.current[index] = node;
                }}
                type="button"
                role="tab"
                id={`showcase-tab-${tab.slug}`}
                aria-selected={active === index}
                aria-controls={`showcase-panel-${tab.slug}`}
                tabIndex={active === index ? 0 : -1}
                className="showcase-tab mono"
                onClick={() => setActive(index)}
                onKeyDown={(event) => handleKeyDown(event, index)}
              >
                {tab.label}
              </button>
            ))}
          </div>

          <div className="showcase-frame">
            {TABS.map((tab, index) => (
              <div
                key={tab.slug}
                role="tabpanel"
                id={`showcase-panel-${tab.slug}`}
                aria-labelledby={`showcase-tab-${tab.slug}`}
                hidden={active !== index}
                className="showcase-panel"
              >
                <picture>
                  <source srcSet={`/screenshots/${tab.slug}.webp`} type="image/webp" />
                  <img
                    src={`/screenshots/${tab.slug}.png`}
                    alt={tab.alt}
                    width={1440}
                    height={900}
                    loading={index === 0 ? "eager" : "lazy"}
                    decoding="async"
                  />
                </picture>
                <p className="showcase-caption mono">{tab.caption}</p>
              </div>
            ))}
          </div>
          <p className="showcase-note mono">{COPY.showcase.note}</p>
        </div>
      </div>
    </section>
  );
}
