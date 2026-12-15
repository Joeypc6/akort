import { useState } from "react";
import { isCoordinationApiError } from "../api/client";
import { useResource } from "../api/useResource";
import type { WakePolicy } from "../api/types";
import { useConnectionGuard } from "./useConnectionGuard";
import "./views-b.css";

const OPTIONS: ReadonlyArray<{ mode: WakePolicy; label: string; summary: string }> = [
  {
    mode: "typed",
    label: "Typed",
    summary: "Outgoing pushes carry the category: needs_you, wave_done or ci_failed.",
  },
  {
    mode: "generic",
    label: "Generic",
    summary: "Outgoing pushes are a bare \"something happened\"; APNs and FCM never see the category.",
  },
];

type Exposure = "exposed" | "hidden" | "sender" | "never";

const EXPOSURE_LABEL: Record<Exposure, string> = {
  exposed: "Exposed",
  hidden: "Hidden",
  sender: "Sender decides",
  never: "Never sent",
};

const EXPOSURE_BADGE: Record<Exposure, string> = {
  exposed: "badge badge--needs-you",
  hidden: "badge badge--running",
  sender: "badge badge--waiting",
  never: "badge badge--running",
};

const DISCLOSURE: ReadonlyArray<{ item: string; typed: Exposure; generic: Exposure; note: string }> = [
  {
    item: "Wake category as seen by APNs/FCM",
    typed: "exposed",
    generic: "hidden",
    note: "Generic makes every outgoing push generic. A generic request or environment does the same under either policy.",
  },
  {
    item: "Wake category as seen by this server",
    typed: "sender",
    generic: "sender",
    note: "The server sees the wake_kind the sender submits, whatever the policy. To hide it here, set the origin daemon to submit generic.",
  },
  {
    item: "Timing of each wake",
    typed: "exposed",
    generic: "exposed",
    note: "Unavoidable: a push has to be sent when it happens.",
  },
  {
    item: "Opaque push token",
    typed: "exposed",
    generic: "exposed",
    note: "Held by this server and used by APNs/FCM to reach the device.",
  },
  {
    item: "Environment ID and one-time nonce",
    typed: "exposed",
    generic: "exposed",
    note: "Routing identifiers in the push payload. They carry no content.",
  },
  {
    item: "Message bodies, prompts, titles, repo names, code",
    typed: "never",
    generic: "never",
    note: "Stay end-to-end encrypted. Any extra field in a wakeup request is rejected.",
  },
];

function PolicyForm({ current, onApplied }: { current: WakePolicy; onApplied(): void }) {
  const [choice, setChoice] = useState<WakePolicy | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [applied, setApplied] = useState<WakePolicy | null>(null);
  const { connection, isCurrent } = useConnectionGuard();
  const selected = choice ?? current;

  async function apply() {
    const target = connection;
    setSaving(true);
    setError(null);
    try {
      const result = await target.api.setWakePolicy(selected);
      if (!isCurrent(target.id)) return;
      setChoice(null);
      setApplied(result.wake_policy);
      onApplied();
    } catch (cause) {
      if (!isCurrent(target.id)) return;
      setApplied(null);
      setError(isCoordinationApiError(cause) ? cause.code : cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (isCurrent(target.id)) setSaving(false);
    }
  }

  return (
    <form
      className="panel stack"
      onSubmit={(event) => {
        event.preventDefault();
        void apply();
      }}
    >
      <fieldset className="vb-fieldset">
        <legend className="panel__title">Server-wide wake policy</legend>
        <div className="stack">
          {OPTIONS.map((option) => (
            <label key={option.mode} className="vb-radio">
              <input
                type="radio"
                name="wake-policy"
                value={option.mode}
                checked={selected === option.mode}
                onChange={() => setChoice(option.mode)}
              />
              <span>
                <span className="vb-radio__label">{option.label}</span>
                <span className="vb-radio__summary">{option.summary}</span>
              </span>
            </label>
          ))}
        </div>
      </fieldset>
      <div className="row">
        <button type="submit" className="btn btn--primary" disabled={saving || selected === current}>
          {saving ? "Applying" : "Apply policy"}
        </button>
        {applied !== null && error === null ? (
          <span className="muted" role="status">
            Policy is now <span className="mono">{applied}</span>.
          </span>
        ) : null}
        {error !== null ? (
          <span className="error-text" role="alert">
            Failed: <span className="mono">{error}</span>
          </span>
        ) : null}
      </div>
    </form>
  );
}

export function WakePrivacy() {
  const overview = useResource((api) => api.getOverview());

  return (
    <section className="view" aria-labelledby="view-title">
      <h1 id="view-title" className="view__title">Wake Privacy</h1>
      <p className="view__subtitle">
        Choose how much an outgoing push reveals to the push provider. What this server sees is set by the sender.
      </p>

      {overview.loading && overview.data === null ? <p className="muted">Loading current policy</p> : null}
      {overview.error !== null ? (
        <div className="banner banner--error" role="alert">
          Could not load the current policy: {overview.error.message}
          <button type="button" className="btn" onClick={overview.reload}>
            Retry
          </button>
        </div>
      ) : null}

      {overview.data !== null ? (
        <>
          <p>
            Current policy: <span className="badge badge--queued">{overview.data.wake_policy}</span>
          </p>
          <PolicyForm key={overview.connectionId} current={overview.data.wake_policy} onApplied={overview.reload} />
        </>
      ) : null}

      <div className="panel stack">
        <h2 className="panel__title">What each mode discloses</h2>
        <div className="table-scroll">
          <table className="table">
            <thead>
              <tr>
                <th scope="col">Data</th>
                <th scope="col">Typed</th>
                <th scope="col">Generic</th>
                <th scope="col">Detail</th>
              </tr>
            </thead>
            <tbody>
              {DISCLOSURE.map((row) => (
                <tr key={row.item}>
                  <th scope="row">{row.item}</th>
                  <td>
                    <span className={EXPOSURE_BADGE[row.typed]}>{EXPOSURE_LABEL[row.typed]}</span>
                  </td>
                  <td>
                    <span className={EXPOSURE_BADGE[row.generic]}>{EXPOSURE_LABEL[row.generic]}</span>
                  </td>
                  <td className="muted">{row.note}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p className="field__hint">
          Each environment can also choose generic when it registers for push. Generic always wins: an outgoing push is
          generic if the request, the environment or this server-wide policy says generic. A typed server policy never
          loosens an environment that chose generic.
        </p>
      </div>
    </section>
  );
}
