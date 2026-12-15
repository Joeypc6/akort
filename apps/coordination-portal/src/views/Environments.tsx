import { useState } from "react";
import { useResource } from "../api/useResource";
import type { AdminEnvironment, SessionPath, TunnelNode } from "../api/types";
import { RevokeDialog } from "./RevokeDialog";
import { useConnectionGuard } from "./useConnectionGuard";
import "./views-a.css";

function shortId(id: string): string {
  return id.length > 12 ? `${id.slice(0, 12)}…` : id;
}

function formatTime(ms: number) {
  const iso = new Date(ms).toISOString();
  return <time dateTime={iso}>{`${iso.slice(0, 10)} ${iso.slice(11, 19)}Z`}</time>;
}

function PathBadge({ path }: { path: SessionPath }) {
  return (
    <span
      className={path === "direct" ? "badge badge--running" : "badge badge--waiting"}
      title={path === "direct" ? "Direct (ICE/Tailscale upgrade)" : "Relayed through the coordination server"}
    >
      {path}
    </span>
  );
}

function NodeRows({ node }: { node: TunnelNode }) {
  const span = Math.max(node.sessions.length, 1);
  const nodeCells = (
    <>
      <td rowSpan={span}>
        <span className="mono" title={node.node_id}>
          {shortId(node.node_id)}
        </span>
      </td>
      <td rowSpan={span}>{formatTime(node.connected_since_ms)}</td>
    </>
  );
  if (node.sessions.length === 0) {
    return (
      <tr>
        {nodeCells}
        <td colSpan={4} className="tertiary">
          No sessions
        </td>
      </tr>
    );
  }
  return (
    <>
      {node.sessions.map((session, index) => (
        <tr key={session.session_id}>
          {index === 0 ? nodeCells : null}
          <td className="mono">{session.session_id}</td>
          <td>
            <span className="mono" title={session.peer_node_id}>
              {shortId(session.peer_node_id)}
            </span>
          </td>
          <td>
            <PathBadge path={session.path} />
          </td>
          <td>{formatTime(session.last_frame_ms)}</td>
        </tr>
      ))}
    </>
  );
}

function EnvironmentPanel({ environment, onRevoke }: { environment: AdminEnvironment; onRevoke(): void }) {
  const titleId = `env-${environment.environment_id}`;
  return (
    <section className="panel" aria-labelledby={titleId}>
      <div className="va-env__header">
        <h2 id={titleId} className="panel__title mono">
          {environment.environment_id}
        </h2>
        <button type="button" className="btn" onClick={onRevoke}>
          Revoke device
        </button>
      </div>
      <dl className="kv va-env__meta">
        <dt>privacy_mode</dt>
        <dd>
          {environment.privacy_mode === null ? (
            <span className="tertiary">not registered</span>
          ) : (
            <span className={environment.privacy_mode === "generic" ? "badge badge--running" : "badge badge--needs-you"}>
              {environment.privacy_mode}
            </span>
          )}
        </dd>
        <dt>Push registrations</dt>
        <dd>{environment.push_registrations}</dd>
        <dt>Revocations</dt>
        <dd>{environment.revocations}</dd>
      </dl>
      {environment.nodes.length === 0 ? (
        <p className="tertiary">No nodes connected.</p>
      ) : (
        <div className="table-scroll">
          <table className="table">
            <thead>
              <tr>
                <th scope="col">Node</th>
                <th scope="col">Connected since</th>
                <th scope="col">Session</th>
                <th scope="col">Peer node</th>
                <th scope="col">Path</th>
                <th scope="col">Last frame</th>
              </tr>
            </thead>
            <tbody>
              {environment.nodes.map((node) => (
                <NodeRows key={node.node_id} node={node} />
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function Environments() {
  const { data, error, loading, reload, connectionId } = useResource((api) => api.getEnvironments());
  const { isCurrent } = useConnectionGuard();
  const [revoking, setRevoking] = useState<{ connectionId: number; environmentId: string } | null>(null);
  const activeRevoking = revoking !== null && revoking.connectionId === connectionId ? revoking : null;

  return (
    <section className="view" aria-labelledby="view-title">
      <div className="va-header">
        <div>
          <h1 id="view-title" className="view__title">
            Environments & Tunnels
          </h1>
          <p className="view__subtitle">
            Nodes and sessions per environment. <strong>direct</strong> sessions upgraded past the relay via ICE or
            Tailscale.
          </p>
        </div>
        <button type="button" className="btn" onClick={reload} disabled={loading}>
          Refresh
        </button>
      </div>

      {error !== null ? (
        <div className="panel" role="alert">
          <p className="error-text">Could not load environments: {error.message}</p>
        </div>
      ) : data === null ? (
        <p className="muted" role="status">
          Loading environments…
        </p>
      ) : data.environments.length === 0 ? (
        <div className="panel">
          <p className="muted">No environments have registered with this server yet.</p>
        </div>
      ) : (
        data.environments.map((environment) => (
          <EnvironmentPanel
            key={environment.environment_id}
            environment={environment}
            onRevoke={() => setRevoking({ connectionId, environmentId: environment.environment_id })}
          />
        ))
      )}

      {activeRevoking === null ? null : (
        <RevokeDialog
          key={`${activeRevoking.connectionId}:${activeRevoking.environmentId}`}
          environmentId={activeRevoking.environmentId}
          onClose={() => setRevoking(null)}
          onRevoked={(revokedOn) => {
            if (isCurrent(revokedOn)) reload();
          }}
        />
      )}
    </section>
  );
}
