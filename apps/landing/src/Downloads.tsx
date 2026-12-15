import { COPY } from "./content/en";
import { CopyChip } from "./CopyChip";
import { RELEASE_CATALOG } from "./releases";

export function Downloads() {
  const { platforms, cli } = RELEASE_CATALOG;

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
                  <a href={item.url} className="btn-ghost mono" rel="noopener noreferrer">
                    {item.linkLabel}
                  </a>
                  {item.checksumUrl ? (
                    <a href={item.checksumUrl} className="checksum-link mono" rel="noopener noreferrer">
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
          <h3 className="cli-title">{COPY.downloads.cliHeading}</h3>
          <p className="cli-sub mono">
            {cli.target} · {cli.version}
            {cli.installCommand ? "" : " · Installer pending publication"}
          </p>
        </div>

        <div className="cli-lines">
          {cli.installCommand ? (
            <CopyChip
              variant="line"
              command={cli.installCommand}
              label="CLI install command"
              buttonLabel={COPY.downloads.copyInstall}
            />
          ) : (
            <p className="cli-pending mono"># Installer URL pending publication. Launch an installed CLI with:</p>
          )}
          <CopyChip
            variant="line"
            command={cli.launchCommand}
            label="CLI launch command"
            buttonLabel={COPY.downloads.copyLaunch}
          />
        </div>
      </div>
    </div>
  );
}
