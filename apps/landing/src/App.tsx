import { useEffect, useReducer, useRef, useState } from "react";
import { Architecture } from "./Architecture";
import { PinBlockLockup, PinBlockMark } from "./Brand";
import { CheckIcon, CloseIcon, CopyIcon, MenuIcon } from "./components/Icons";
import { COPY } from "./content/en";
import { createInitialExampleState, reduceExampleState } from "./demo/scenario";
import { Downloads } from "./Downloads";
import { CapabilityMatrix } from "./matrix/CapabilityMatrix";
import { RELEASE_CATALOG, stripShellPrompt } from "./releases";
import { DelegationCalculator } from "./routing/DelegationCalculator";
import { RoutingStory } from "./routing/RoutingStory";
import { AgentTree } from "./tree/AgentTree";

export function App() {
  const [state, dispatch] = useReducer(
    reduceExampleState,
    undefined,
    createInitialExampleState,
  );
  const [menuOpen, setMenuOpen] = useState(false);
  const [heroCopy, setHeroCopy] = useState<"idle" | "copied" | "failed">("idle");
  const menuButtonRef = useRef<HTMLButtonElement | null>(null);
  const heroCodeRef = useRef<HTMLElement | null>(null);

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

  async function handleHeroCopy() {
    const clean = stripShellPrompt(RELEASE_CATALOG.cli.launchCommand);
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        await navigator.clipboard.writeText(clean);
        setHeroCopy("copied");
        return;
      }
      throw new Error("Clipboard unavailable");
    } catch {
      setHeroCopy("failed");
      if (heroCodeRef.current && typeof window !== "undefined") {
        const range = document.createRange();
        range.selectNodeContents(heroCodeRef.current);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
      }
    }
  }

  return (
    <div id="top" className="page-root">
      <a className="skip-link" href="#main-content">
        {COPY.skipToContent}
      </a>

      <header className="site-header">
        <div className="container header-inner">
          <a href="#top" className="brand-link" aria-label={COPY.brandHomeLabel}>
            <PinBlockMark size={32} decorative />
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
            <button
              type="button"
              className="btn-ghost mono"
              onClick={() => dispatch({ type: "reset" })}
            >
              {COPY.resetExample}
            </button>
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
              <span>{menuOpen ? "Close" : "Menu"}</span>
            </button>
          </div>
        </div>

        {menuOpen ? (
          <nav
            id="mobile-nav-drawer"
            className="mobile-nav"
            aria-label="Mobile navigation"
          >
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
              <button
                type="button"
                className="btn-ghost mono"
                onClick={() => {
                  dispatch({ type: "reset" });
                  setMenuOpen(false);
                  menuButtonRef.current?.focus();
                }}
              >
                {COPY.resetExample}
              </button>
            </div>
          </nav>
        ) : null}
      </header>

      <main id="main-content">
        <section id="tree" className="hero-section" aria-labelledby="hero-heading">
          <div className="container hero-grid">
            <div className="hero-copy">
              <div className="hero-lockup">
                <PinBlockLockup height={34} decorative />
              </div>

              <h1 id="hero-heading" className="hero-title">
                {COPY.hero.headline}
              </h1>

              <p className="hero-subcopy">{COPY.hero.subcopy}</p>

              <div className="hero-cta-row">
                <a href="#download" className="btn-primary">
                  {COPY.hero.primaryCta}
                </a>

                <div className="hero-cli-chip mono" aria-label={COPY.hero.cliLabel}>
                  <span className="cli-prompt" aria-hidden="true">
                    $
                  </span>
                  <code ref={heroCodeRef}>
                    {stripShellPrompt(RELEASE_CATALOG.cli.launchCommand)}
                  </code>
                  <button
                    type="button"
                    className="cli-copy-btn mono"
                    aria-label={COPY.hero.copyCli}
                    onClick={() => void handleHeroCopy()}
                  >
                    {heroCopy === "copied" ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
                    <span>
                      {heroCopy === "copied"
                        ? COPY.hero.copied
                        : heroCopy === "failed"
                          ? COPY.hero.copyFailed
                          : "Copy"}
                    </span>
                  </button>
                </div>
              </div>

              <p className="hero-disclaimer mono">{COPY.hero.disclaimer}</p>
            </div>

            <div className="hero-tree-col">
              <AgentTree state={state} dispatch={dispatch} />
            </div>
          </div>
        </section>

        <section
          id="capabilities"
          className="content-section"
          aria-labelledby="capabilities-heading"
        >
          <div className="container">
            <div className="section-head">
              <h2 id="capabilities-heading" className="section-title">
                {COPY.capabilities.heading}
              </h2>
              <p className="section-summary">{COPY.capabilities.summary}</p>
            </div>
            <CapabilityMatrix state={state} dispatch={dispatch} />
          </div>
        </section>

        <section id="routing" className="content-section" aria-labelledby="routing-heading">
          <div className="container">
            <div className="section-head">
              <h2 id="routing-heading" className="section-title">
                {COPY.routing.heading}
              </h2>
              <p className="section-summary">{COPY.routing.summary}</p>
            </div>
            <div className="routing-stack">
              <RoutingStory state={state} dispatch={dispatch} />
              <DelegationCalculator />
            </div>
          </div>
        </section>

        <section
          id="architecture"
          className="content-section"
          aria-labelledby="architecture-heading"
        >
          <div className="container">
            <div className="section-head">
              <h2 id="architecture-heading" className="section-title">
                {COPY.architecture.heading}
              </h2>
              <p className="section-summary">{COPY.architecture.summary}</p>
            </div>
            <Architecture />
          </div>
        </section>

        <section id="download" className="content-section" aria-labelledby="download-heading">
          <div className="container">
            <div className="section-head">
              <h2 id="download-heading" className="section-title">
                {COPY.downloads.heading}
              </h2>
              <p className="section-summary">{COPY.downloads.summary}</p>
            </div>
            <Downloads />
          </div>
        </section>
      </main>

      <footer className="site-footer">
        <div className="container footer-inner">
          <PinBlockLockup height={24} decorative />
          <p className="footer-note mono">{COPY.footer.note}</p>
        </div>
      </footer>
    </div>
  );
}
