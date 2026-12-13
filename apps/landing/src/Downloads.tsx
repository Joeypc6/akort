import { useRef, useState } from "react";
import { COPY } from "./content/en";
import { RELEASE_CATALOG, stripShellPrompt } from "./releases";
import { CheckIcon, CopyIcon } from "./components/Icons";

type CopyState = "idle" | "copied" | "failed";

export function Downloads() {
  const [installCopy, setInstallCopy] = useState<CopyState>("idle");
  const [launchCopy, setLaunchCopy] = useState<CopyState>("idle");
  const installCodeRef = useRef<HTMLElement | null>(null);
  const launchCodeRef = useRef<HTMLElement | null>(null);

  const { platforms, cli } = RELEASE_CATALOG;

  async function copyCommand(
    raw: string,
    setState: (s: CopyState) => void,
    codeEl: HTMLElement | null,
  ) {
    const clean = stripShellPrompt(raw);
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        await navigator.clipboard.writeText(clean);
        setState("copied");
        return;
      }
      throw new Error("Clipboard API unavailable");
    } catch {
      setState("failed");
      if (codeEl && typeof window !== "undefined") {
        const range = document.createRange();
        range.selectNodeContents(codeEl);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
      }
    }
  }

  return (
    <div className="downloads-stack">
      <div className="platform-grid">
        {platforms.map((item) => (
          <article key={item.platform} className="platform-card">
            <div className="platform-card-head">
              <h3 className="platform-name">{item.name}</h3>
              <span className="platform-version mono">{item.version}</span>
            </div>
            <p className="platform-runtime">{item.runtime}</p>
            <p className="platform-arch mono">{item.architecture}</p>

            <div className="platform-foot">
              {item.status === "published" && item.url ? (
                <div className="platform-links">
                  <a
                    href={item.url}
                    className="btn-ghost mono"
                    rel="noopener noreferrer"
                  >
                    {item.linkLabel}
                  </a>
                  {item.checksumUrl ? (
                    <a
                      href={item.checksumUrl}
                      className="checksum-link mono"
                      rel="noopener noreferrer"
                    >
                      {COPY.downloads.checksum}
                    </a>
                  ) : null}
                </div>
              ) : (
                <span className="availability-pill mono">{item.statusLabel}</span>
              )}
            </div>
          </article>
        ))}
      </div>

      <div className="cli-card">
        <div className="cli-card-head">
          <div>
            <h3 className="cli-title">{COPY.downloads.cliHeading}</h3>
            <p className="cli-sub mono">
              {cli.target} · {cli.version}
              {cli.installCommand ? "" : " · Installer pending publication"}
            </p>
          </div>
          <div className="cli-actions">
            {cli.installCommand ? (
              <button
                type="button"
                className="btn-ghost mono"
                onClick={() =>
                  void copyCommand(cli.installCommand!, setInstallCopy, installCodeRef.current)
                }
              >
                {installCopy === "copied" ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
                {installCopy === "copied"
                  ? COPY.hero.copied
                  : installCopy === "failed"
                    ? COPY.hero.copyFailed
                    : COPY.downloads.copyInstall}
              </button>
            ) : null}
            <button
              type="button"
              className="btn-ghost mono"
              onClick={() =>
                void copyCommand(cli.launchCommand, setLaunchCopy, launchCodeRef.current)
              }
            >
              {launchCopy === "copied" ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
              {launchCopy === "copied"
                ? COPY.hero.copied
                : launchCopy === "failed"
                  ? COPY.hero.copyFailed
                  : COPY.downloads.copyLaunch}
            </button>
          </div>
        </div>

        <div className="cli-terminal mono">
          {cli.installCommand ? (
            <div className="cli-line">
              <span className="cli-prompt" aria-hidden="true">
                $
              </span>
              <code ref={installCodeRef}>{stripShellPrompt(cli.installCommand)}</code>
            </div>
          ) : (
            <div className="cli-line is-muted">
              <span># Installer URL pending publication. Launch an installed CLI with:</span>
            </div>
          )}
          <div className="cli-line">
            <span className="cli-prompt" aria-hidden="true">
              $
            </span>
            <code ref={launchCodeRef}>{stripShellPrompt(cli.launchCommand)}</code>
          </div>
        </div>
        <span className="sr-only" role="status" aria-live="polite">
          {installCopy === "copied" || launchCopy === "copied"
            ? "Command copied to clipboard."
            : installCopy === "failed" || launchCopy === "failed"
              ? "Clipboard blocked. Command text is selected for manual copy."
              : ""}
        </span>
      </div>
    </div>
  );
}
