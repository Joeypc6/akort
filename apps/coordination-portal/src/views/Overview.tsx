import { useEffect, useRef, useState } from "react";
import { useCoordination } from "../api/context";
import type { AdminOverview, TunnelProbeResult } from "../api/types";
import { useResource } from "../api/useResource";
import "./views-a.css";

const SERVER_CAN_SEE = [
  "Ciphertext sizes (byte_len of each relayed frame)",
  "Timing: frame timestamps and connection durations",
  "Opaque node, environment and session ids",
  "Wake category (needs_you, wave_done, ci_failed) exactly as the sender submits it; only a sender that submits generic hides it",
  "Push tokens registered for wakeups",
];

const SERVER_CANNOT_SEE = [
  "Code",
  "Prompts",
  "Titles",
  "Repository names",
  "Pairing secrets",
  "Device signing keys",
  "Credentials",
];

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];

function formatCount(value: number): string {
  return value.toLocaleString("en-US");
}

function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0 ? `${value} B` : `${value.toFixed(1)} ${BYTE_UNITS[unit]}`;
}

function formatUptime(totalSecs: number): string {
  const days = Math.floor(totalSecs / 86_400);
  const hours = Math.floor((totalSecs % 86_400) / 3600);
  const minutes = Math.floor((totalSecs % 3600) / 60);
  const parts = [days > 0 ? `${days}d` : "", hours > 0 ? `${hours}h` : "", `${minutes}m`];
  return parts.filter(Boolean).join(" ");
}

function PosturePanel() {
  return (
    <section className="panel va-posture" aria-labelledby="posture-title">
      <h2 id="posture-title" className="panel__title">
        Zero-Knowledge E2EE posture
      </h2>
      <p className="muted">
        All session traffic is end-to-end encrypted between your devices. The coordination server relays opaque
        ciphertext and cannot decrypt it.
      </p>
      <div className="va-posture__columns">
        <div>
          <h3 className="va-posture__heading va-posture__heading--can">Server can see</h3>
          <ul className="va-list">
            {SERVER_CAN_SEE.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        </div>
        <div>
          <h3 className="va-posture__heading va-posture__heading--cannot">Server cannot see</h3>
          <ul className="va-list">
            {SERVER_CANNOT_SEE.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        </div>
      </div>
    </section>
  );
}

function Counters({ overview }: { overview: AdminOverview }) {
  const { counters } = overview;
  const stats: ReadonlyArray<readonly [string, string]> = [
    ["Connected nodes", formatCount(overview.connected_nodes)],
    ["Rendezvous created", formatCount(counters.rendezvous_created)],
    ["Rendezvous consumed", formatCount(counters.rendezvous_consumed)],
    ["Rendezvous pending", formatCount(counters.rendezvous_pending)],
    ["Lockouts", formatCount(counters.lockouts)],
    ["Tunnel frames", formatCount(counters.tunnel_frames)],
    ["Tunnel bytes", formatBytes(counters.tunnel_bytes)],
    ["Wakeups", formatCount(counters.wakeups)],
    ["Revocations relayed", formatCount(counters.revocations)],
  ];
  return (
    <div className="grid">
      {stats.map(([label, value]) => (
        <div key={label} className="panel">
          <div className="stat__label">{label}</div>
          <div className="stat__value">{value}</div>
        </div>
      ))}
    </div>
  );
}

function WakePolicyPanel({ overview }: { overview: AdminOverview }) {
  const generic = overview.wake_policy === "generic";
  return (
    <section className="panel" aria-labelledby="wake-policy-title">
      <h2 id="wake-policy-title" className="panel__title">
        Wake policy
      </h2>
      <div className="row">
        <span className={generic ? "badge badge--running" : "badge badge--needs-you"}>{overview.wake_policy}</span>
        <span className="muted">
          {generic
            ? "Outgoing pushes are generic: APNs and FCM never see the category. This server still sees the wake_kind each sender submits; the origin daemon must submit generic to hide it from the server too."
            : "Outgoing pushes carry the category (needs_you, wave_done, ci_failed) unless the request or the environment is generic."}
        </span>
      </div>
    </section>
  );
}

type ProbeState =
  | { connectionId: number; status: "running" }
  | { connectionId: number; status: "done"; result: TunnelProbeResult };

function TunnelProbePanel() {
  const { connection } = useCoordination();
  const [probe, setProbe] = useState<ProbeState | null>(null);
  const inFlight = useRef<AbortController | null>(null);
  const current = probe !== null && probe.connectionId === connection.id ? probe : null;
  const running = current?.status === "running";

  // Leaving the connection (or the view) closes any open probe socket.
  useEffect(
    () => () => {
      inFlight.current?.abort();
      inFlight.current = null;
    },
    [connection.id],
  );

  async function runProbe() {
    inFlight.current?.abort();
    const run = new AbortController();
    inFlight.current = run;
    const connectionId = connection.id;
    setProbe({ connectionId, status: "running" });
    let result: TunnelProbeResult;
    try {
      result = await connection.api.probeTunnel(run.signal);
    } catch {
      result = { reachable: false, latency_ms: null, error: "probe_failed" };
    }
    if (run.signal.aborted) return;
    inFlight.current = null;
    setProbe({ connectionId, status: "done", result });
  }

  return (
    <section className="panel" aria-labelledby="probe-title">
      <h2 id="probe-title" className="panel__title">
        Tunnel probe
      </h2>
      <div className="stack">
        <p className="muted">
          Opens <span className="mono">/v1/tunnel</span> and waits for the server challenge, then closes. It runs only
          when you press the button.
        </p>
        <div className="row">
          <button type="button" className="btn" onClick={() => void runProbe()} disabled={running}>
            {running ? "Probing…" : "Probe tunnel"}
          </button>
          <div role="status" aria-live="polite" className="row">
            {current?.status === "done" ? (
              current.result.reachable ? (
                <>
                  <span className="badge badge--running">reachable</span>
                  <span className="mono">{current.result.latency_ms ?? "?"} ms</span>
                </>
              ) : (
                <>
                  <span className="badge badge--failed">unreachable</span>
                  <span className="mono error-text">{current.result.error ?? "unknown_error"}</span>
                </>
              )
            ) : null}
          </div>
        </div>
      </div>
    </section>
  );
}

export function Overview() {
  const overview = useResource((api) => api.getOverview());
  const { data, error, loading, reload } = overview;

  return (
    <section className="view" aria-labelledby="view-title">
      <div className="va-header">
        <div>
          <h1 id="view-title" className="view__title">
            Overview
          </h1>
          <p className="view__subtitle">Server health, counters and wake policy.</p>
        </div>
        <button type="button" className="btn" onClick={reload} disabled={loading}>
          Refresh
        </button>
      </div>

      <PosturePanel />

      {error !== null ? (
        <div className="panel" role="alert">
          <p className="error-text">Could not load the overview: {error.message}</p>
        </div>
      ) : data === null ? (
        <p className="muted" role="status">
          Loading overview…
        </p>
      ) : (
        <>
          <section className="panel" aria-labelledby="server-title">
            <h2 id="server-title" className="panel__title">
              Server
            </h2>
            <dl className="kv">
              <dt>Version</dt>
              <dd className="mono">{data.version}</dd>
              <dt>Uptime</dt>
              <dd>{formatUptime(data.uptime_secs)}</dd>
              <dt>zero_knowledge</dt>
              <dd>
                <span className="badge badge--running">{String(data.zero_knowledge)}</span>
              </dd>
            </dl>
          </section>
          <Counters overview={data} />
          <WakePolicyPanel overview={data} />
        </>
      )}

      <TunnelProbePanel />
    </section>
  );
}
