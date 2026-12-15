import { useState, type FormEvent, type ReactElement } from "react";
import { CoordinationProvider, useCoordination } from "./api/context";
import { ROUTES, useRoute, type RouteId } from "./router";
import { Environments } from "./views/Environments";
import { Overview } from "./views/Overview";
import { Pairing } from "./views/Pairing";
import { SelfHost } from "./views/SelfHost";
import { WakePrivacy } from "./views/WakePrivacy";

const VIEWS: Record<RouteId, () => ReactElement> = {
  overview: Overview,
  environments: Environments,
  pairing: Pairing,
  "wake-privacy": WakePrivacy,
  "self-host": SelfHost,
};

function ConnectionPanel() {
  const { connection, applyConnection } = useCoordination();
  const [error, setError] = useState<string | null>(null);

  function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setError(applyConnection(String(form.get("coordination_url") ?? ""), String(form.get("admin_token") ?? "")));
  }

  return (
    <details className="nav__footer" open={connection.mode === "mock"}>
      <summary className="muted">Connection</summary>
      <form key={connection.id} className="stack" onSubmit={onSubmit} autoComplete="off">
        <label className="field">
          <span className="field__label">coordination_url</span>
          <input
            name="coordination_url"
            className="input mono"
            defaultValue={connection.coordinationUrl}
            placeholder="https://coord.example.com"
            aria-invalid={error !== null}
            onChange={() => setError(null)}
          />
        </label>
        <label className="field">
          <span className="field__label">Admin token</span>
          <input
            name="admin_token"
            className="input mono"
            type="password"
            autoComplete="off"
            placeholder={connection.adminToken === "" ? "" : "Set · re-enter to keep"}
          />
          <span className={error === null ? "field__hint" : "error-text"} role={error === null ? undefined : "alert"}>
            {error ?? "Kept in memory only. Applying clears the previous token."}
          </span>
        </label>
        <button type="submit" className="btn">
          Apply
        </button>
      </form>
    </details>
  );
}

function Shell() {
  const route = useRoute();
  const { connection } = useCoordination();
  const View = VIEWS[route];
  return (
    <div className="shell">
      <nav className="nav" aria-label="Coordination portal">
        <div className="nav__brand">
          Akort
          <small>Coordination portal</small>
        </div>
        <ul className="nav__list">
          {ROUTES.map((item) => (
            <li key={item.id}>
              <a
                className="nav__item"
                href={`#${item.path}`}
                aria-current={item.id === route ? "page" : undefined}
              >
                {item.label}
              </a>
            </li>
          ))}
        </ul>
        <ConnectionPanel />
      </nav>
      <div className="main">
        {connection.mode === "mock" ? (
          <div className="banner banner--mock" role="status">
            <strong>Mock data</strong>
            <span>Showing fixtures. Set coordination_url to connect to a live server.</span>
          </div>
        ) : (
          <div className="banner banner--live" role="status">
            <strong>Live</strong>
            <span className="mono">{connection.coordinationUrl}</span>
          </div>
        )}
        <main>
          <View key={connection.id} />
        </main>
      </div>
    </div>
  );
}

export function App() {
  return (
    <CoordinationProvider>
      <Shell />
    </CoordinationProvider>
  );
}
