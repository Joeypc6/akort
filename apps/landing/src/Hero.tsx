import { useState } from "react";
import { GitHubIcon } from "./components/Icons";
import { GITHUB_URL, type ShowcaseSlug } from "./content/en";
import { HERO_COPY } from "./content/hero";
import { ExpandableShot, type MobileCrop, type ShotRing } from "./ExpandableShot";

type HeroView = {
  readonly id: ShowcaseSlug;
  readonly label: string;
  readonly caption: string;
  readonly alt: string;
  readonly ring?: ShotRing;
  readonly mobileCrop?: MobileCrop;
};

const HERO_VIEWS: readonly HeroView[] = HERO_COPY.views;
const DEFAULT_VIEW: HeroView = HERO_COPY.views[0];

export function Hero() {
  const [activeId, setActiveId] = useState<ShowcaseSlug>(DEFAULT_VIEW.id);
  const activeView = HERO_VIEWS.find((view) => view.id === activeId) ?? DEFAULT_VIEW;

  return (
    <section id="hero" className="hero" aria-labelledby="hero-heading">
      <div className="hero-inner">
        <p className="hero-pill mono">
          <span className="hero-pill-dot" aria-hidden="true" />
          {HERO_COPY.pill}
        </p>
        <h1 id="hero-heading" className="hero-title">
          <span className="hero-title-line">{HERO_COPY.titleLine1}</span>{" "}
          <span className="hero-title-line hero-title-muted">
            {HERO_COPY.titleLine2}
            <span className="hero-pin" aria-hidden="true" />
            <span className="sr-only">.</span>
          </span>
        </h1>
        <p className="hero-sub">{HERO_COPY.sub}</p>
        <div className="hero-actions">
          <a href={HERO_COPY.primaryCta.href} className="btn-primary hero-btn">
            {HERO_COPY.primaryCta.label}
          </a>
          <a href={GITHUB_URL} className="btn-secondary hero-btn" rel="noopener noreferrer">
            <GitHubIcon size={18} />
            {HERO_COPY.githubCta}
          </a>
        </div>
        <p className="hero-harnesses mono">{HERO_COPY.harnesses}</p>
      </div>

      <div className="hero-shot-wrap">
        <div className="hero-switcher-bar">
          <div className="hero-switcher" role="tablist" aria-label={HERO_COPY.switcherLabel}>
            {HERO_VIEWS.map((view) => {
              const selected = view.id === activeView.id;
              return (
                <button
                  key={view.id}
                  id={`hero-tab-${view.id}`}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  aria-controls="hero-showcase-panel"
                  className={selected ? "hero-tab hero-tab--active" : "hero-tab"}
                  onClick={() => setActiveId(view.id)}
                >
                  <span className="hero-tab-dot" aria-hidden="true" />
                  {view.label}
                </button>
              );
            })}
          </div>
          <p className="hero-switcher-caption">{activeView.caption}</p>
        </div>

        <div
          id="hero-showcase-panel"
          role="tabpanel"
          aria-labelledby={`hero-tab-${activeView.id}`}
        >
          <ExpandableShot
            key={activeView.id}
            slug={activeView.id}
            alt={activeView.alt}
            className={activeView.id === "plan" ? "shot--hero shot--mission" : "shot--hero"}
            priority
            ring={activeView.ring}
            mobileCrop={activeView.mobileCrop}
            mobileHeight={340}
          />
        </div>
      </div>
    </section>
  );
}
