import { useEffect, useRef, useState } from "react";
import { Bento } from "./Bento";
import { PinBlockMark } from "./Brand";
import { MissionChapter, RoutingChapter } from "./Chapters";
import { ArrowRightIcon, CloseIcon, GitHubIcon, MenuIcon } from "./components/Icons";
import { GITHUB_URL } from "./content/en";
import { SHELL_COPY } from "./content/shell";
import { Hero } from "./Hero";
import { Install } from "./Install";
import { Economics } from "./routing/Economics";

// Must equal the shell.css breakpoint that shows .desktop-nav and hides .menu-toggle/.mobile-nav-root.
const DESKTOP_QUERY = "(min-width: 960px)";
const SECTION_IDS = SHELL_COPY.nav.map((item) => item.href.slice(1));

function useActiveSection() {
  const [active, setActive] = useState<string | null>(null);

  useEffect(() => {
    const elements = SECTION_IDS.flatMap((id) => {
      const element = document.getElementById(id);
      return element ? [element] : [];
    });
    if (elements.length === 0 || typeof IntersectionObserver === "undefined") return;
    const visible = new Set<string>();
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) visible.add(entry.target.id);
          else visible.delete(entry.target.id);
        }
        setActive(SECTION_IDS.find((id) => visible.has(id)) ?? null);
      },
      { rootMargin: "-40% 0px -55% 0px" },
    );
    for (const element of elements) observer.observe(element);
    return () => observer.disconnect();
  }, []);

  return active;
}

export function App() {
  const [menuOpen, setMenuOpen] = useState(false);
  const menuButtonRef = useRef<HTMLButtonElement | null>(null);
  const active = useActiveSection();

  useEffect(() => {
    if (!menuOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setMenuOpen(false);
        menuButtonRef.current?.focus();
      }
    };
    const desktop = window.matchMedia(DESKTOP_QUERY);
    const onChange = (event: MediaQueryListEvent) => {
      if (!event.matches) return;
      const focused = document.activeElement;
      const drawer = document.getElementById("mobile-nav-drawer");
      if (focused && (drawer?.contains(focused) || focused === menuButtonRef.current)) {
        const href = focused.getAttribute("href");
        const target =
          (href &&
            document.querySelector<HTMLElement>(
              `.desktop-nav a[href="${href}"], .header-cta[href="${href}"]`,
            )) ||
          document.querySelector<HTMLElement>(".brand-link");
        target?.focus({ preventScroll: true });
      }
      setMenuOpen(false);
    };
    const root = document.documentElement;
    const previousOverflow = root.style.overflow;
    root.style.overflow = "hidden";
    window.addEventListener("keydown", onKeyDown);
    desktop.addEventListener("change", onChange);
    return () => {
      root.style.overflow = previousOverflow;
      window.removeEventListener("keydown", onKeyDown);
      desktop.removeEventListener("change", onChange);
    };
  }, [menuOpen]);

  const closeMenuFromLink = () => {
    setMenuOpen(false);
    menuButtonRef.current?.focus({ preventScroll: true });
  };

  return (
    <div id="top" className="page-root">
      <a className="skip-link" href="#main-content">
        {SHELL_COPY.skipToContent}
      </a>

      <header className="site-header">
        <div className="container header-inner">
          <a href="#top" className="brand-link" aria-label={SHELL_COPY.brandHomeLabel}>
            <PinBlockMark size={24} decorative />
            <span className="brand-wordmark" aria-hidden="true">
              Akort
            </span>
          </a>

          <nav className="desktop-nav" aria-label={SHELL_COPY.primaryNavLabel}>
            {SHELL_COPY.nav.map((item) => (
              <a
                key={item.href}
                href={item.href}
                className="nav-link"
                aria-current={active === item.href.slice(1) ? "location" : undefined}
              >
                {item.label}
              </a>
            ))}
          </nav>

          <div className="header-actions">
            <a
              href={GITHUB_URL}
              className="header-github"
              rel="noopener noreferrer"
              aria-label={SHELL_COPY.github.ariaLabel}
            >
              <span className="header-github-label">{SHELL_COPY.github.label}</span>
            </a>
            <a href={SHELL_COPY.cta.href} className="header-cta">
              <span className="btn-primary header-cta-face">{SHELL_COPY.cta.label}</span>
            </a>
            <button
              ref={menuButtonRef}
              type="button"
              className="menu-toggle"
              aria-expanded={menuOpen}
              aria-controls="mobile-nav-drawer"
              aria-label={menuOpen ? SHELL_COPY.closeMenuLabel : SHELL_COPY.openMenuLabel}
              onClick={() => setMenuOpen((open) => !open)}
            >
              {menuOpen ? <CloseIcon size={20} /> : <MenuIcon size={20} />}
            </button>
          </div>
        </div>
      </header>

      <div className="mobile-nav-root" hidden={!menuOpen}>
        <div className="mobile-nav-scrim" aria-hidden="true" onClick={() => setMenuOpen(false)} />
        <nav id="mobile-nav-drawer" className="mobile-nav" aria-label={SHELL_COPY.mobileNavLabel}>
          <div className="container mobile-nav-inner">
            {SHELL_COPY.nav.map((item) => (
              <a
                key={item.href}
                href={item.href}
                className="mobile-nav-link"
                aria-current={active === item.href.slice(1) ? "location" : undefined}
                onClick={closeMenuFromLink}
              >
                <span>{item.label}</span>
                <ArrowRightIcon size={16} />
              </a>
            ))}
            <div className="mobile-nav-actions">
              <a href={SHELL_COPY.cta.href} className="btn-primary mobile-nav-button" onClick={closeMenuFromLink}>
                {SHELL_COPY.cta.label}
              </a>
              <a
                href={GITHUB_URL}
                className="btn-secondary mobile-nav-button"
                rel="noopener noreferrer"
                onClick={closeMenuFromLink}
              >
                <GitHubIcon size={18} />
                {SHELL_COPY.github.label}
              </a>
            </div>
          </div>
        </nav>
      </div>

      <main id="main-content" inert={menuOpen}>
        <Hero />
        <MissionChapter />
        <RoutingChapter />
        <Economics />
        <Bento />
        <Install />
      </main>

      <footer className="site-footer" inert={menuOpen}>
        <div className="container footer-inner">
          <p className="footer-note">
            {SHELL_COPY.footer.label} ·{" "}
            <a href={SHELL_COPY.footer.licenseHref} className="footer-link" rel="noopener noreferrer">
              {SHELL_COPY.footer.license}
            </a>
          </p>
          <nav className="footer-links" aria-label={SHELL_COPY.footer.navLabel}>
            {SHELL_COPY.footer.links.map((item) => (
              <a key={item.href} href={item.href} className="footer-link" rel="noopener noreferrer">
                {item.label}
              </a>
            ))}
          </nav>
        </div>
      </footer>
    </div>
  );
}
