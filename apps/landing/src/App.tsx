import { useEffect, useRef, useState } from "react";
import { Architecture } from "./Architecture";
import { PinBlockLockup, PinBlockMark } from "./Brand";
import { CloseIcon, GitHubIcon, MenuIcon } from "./components/Icons";
import { COPY, GITHUB_URL } from "./content/en";
import { Downloads } from "./Downloads";
import { CapabilityMatrix } from "./matrix/CapabilityMatrix";
import { DelegationCalculator } from "./routing/DelegationCalculator";
import { Showcase } from "./Showcase";

function SectionHead({ id, heading, summary }: { id: string; heading: string; summary: string }) {
  return (
    <div className="section-head">
      <h2 id={id} className="section-title">
        {heading}
      </h2>
      <p className="section-summary">{summary}</p>
    </div>
  );
}

export function App() {
  const [menuOpen, setMenuOpen] = useState(false);
  const menuButtonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!menuOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setMenuOpen(false);
        menuButtonRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [menuOpen]);

  return (
    <div id="top" className="page-root">
      <a className="skip-link" href="#main-content">
        {COPY.skipToContent}
      </a>

      <header className="site-header">
        <div className="container header-inner">
          <a href="#top" className="brand-link" aria-label={COPY.brandHomeLabel}>
            <PinBlockMark size={28} decorative />
            <span className="brand-wordmark" aria-hidden="true">
              Akort
            </span>
          </a>

          <nav className="desktop-nav" aria-label="Primary">
            {COPY.nav.map((item) => (
              <a key={item.href} href={item.href} className="nav-link">
                {item.label}
              </a>
            ))}
          </nav>

          <div className="header-actions">
            <a
              href={GITHUB_URL}
              className="icon-link"
              rel="noopener noreferrer"
              aria-label={COPY.github.ariaLabel}
            >
              <GitHubIcon size={18} />
            </a>
            <button
              ref={menuButtonRef}
              type="button"
              className="menu-toggle"
              aria-expanded={menuOpen}
              aria-controls="mobile-nav-drawer"
              aria-label={menuOpen ? "Close navigation menu" : "Open navigation menu"}
              onClick={() => setMenuOpen((open) => !open)}
            >
              {menuOpen ? <CloseIcon size={18} /> : <MenuIcon size={18} />}
            </button>
          </div>
        </div>

        {menuOpen ? (
          <nav id="mobile-nav-drawer" className="mobile-nav" aria-label="Mobile navigation">
            <div className="container mobile-nav-inner">
              {COPY.nav.map((item) => (
                <a
                  key={item.href}
                  href={item.href}
                  className="mobile-nav-link"
                  onClick={() => setMenuOpen(false)}
                >
                  {item.label}
                </a>
              ))}
              <a
                href={GITHUB_URL}
                className="mobile-nav-link"
                rel="noopener noreferrer"
                onClick={() => setMenuOpen(false)}
              >
                {COPY.github.label}
              </a>
            </div>
          </nav>
        ) : null}
      </header>

      <main id="main-content">
        <Showcase />

        <section
          id="capabilities"
          className="content-section"
          aria-labelledby="capabilities-heading"
        >
          <div className="container">
            <SectionHead
              id="capabilities-heading"
              heading={COPY.capabilities.heading}
              summary={COPY.capabilities.summary}
            />
            <CapabilityMatrix />
          </div>
        </section>

        <section id="roi" className="content-section" aria-labelledby="roi-heading">
          <div className="container">
            <SectionHead id="roi-heading" heading={COPY.roi.heading} summary={COPY.roi.summary} />
            <DelegationCalculator />
          </div>
        </section>

        <section
          id="architecture"
          className="content-section"
          aria-labelledby="architecture-heading"
        >
          <div className="container">
            <SectionHead
              id="architecture-heading"
              heading={COPY.architecture.heading}
              summary={COPY.architecture.summary}
            />
            <Architecture />
          </div>
        </section>

        <section id="download" className="content-section" aria-labelledby="download-heading">
          <div className="container">
            <SectionHead
              id="download-heading"
              heading={COPY.downloads.heading}
              summary={COPY.downloads.summary}
            />
            <Downloads />
          </div>
        </section>
      </main>

      <footer className="site-footer">
        <div className="container footer-inner">
          <PinBlockLockup height={22} decorative />
          <p className="footer-note mono">{COPY.footer.note}</p>
        </div>
      </footer>
    </div>
  );
}
