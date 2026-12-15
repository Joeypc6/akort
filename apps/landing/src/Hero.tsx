import { ExpandIcon, GitHubIcon } from "./components/Icons";
import { GITHUB_URL } from "./content/en";
import { HERO_COPY, SHOT_COPY } from "./content/hero";
import { ExpandableShot } from "./ExpandableShot";

export function Hero() {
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
        <ExpandableShot
          slug="agent-tree"
          alt={HERO_COPY.shotAlt}
          className="shot--hero"
          priority
          ring={{ x: 17, y: 36.27, w: 31.33, h: 6.4 }}
          mobileCrop={{ width: 1022, height: 639, x: -168, y: -64 }}
          mobileHeight={340}
        >
          <span className="hero-leader" aria-hidden="true" />
          <div className="hero-callout">
            <p className="hero-callout-label mono">
              <span className="hero-pin" aria-hidden="true" />
              {HERO_COPY.callout.label}
            </p>
            <p className="hero-callout-text">{HERO_COPY.callout.text}</p>
            <p className="hero-callout-expand" aria-hidden="true">
              {SHOT_COPY.expand}
              <ExpandIcon size={16} />
            </p>
          </div>
        </ExpandableShot>
      </div>
    </section>
  );
}
