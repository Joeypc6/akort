import { useState } from "react";
import { useCoordination } from "../api/context";
import { CopyButton } from "./SelfHost";
import "./views-b.css";

const HANDLE_PATTERN = /^[A-Za-z0-9_-]{22,64}$/;

export type PairingInput = { kind: "empty" } | { kind: "error"; message: string } | { kind: "ok"; handle: string };

export function parsePairingInput(raw: string): PairingInput {
  const value = raw.trim();
  if (value === "") return { kind: "empty" };
  if (HANDLE_PATTERN.test(value)) return { kind: "ok", handle: value };
  return { kind: "error", message: "Not a handle: expected 22–64 characters of A–Z a–z 0–9 _ -." };
}

function Result({ handle }: { handle: string }) {
  const { connection } = useCoordination();
  const coordinationUrl = connection.mode === "live" ? connection.coordinationUrl : null;

  return (
    <div className="panel stack" aria-live="polite">
      <h2 className="panel__title">Offer details</h2>
      <div className="stack">
        <div className="vb-copyline">
          <span className="field__label">Handle</span>
          <code className="mono vb-copyline__value">{handle}</code>
          <CopyButton text={handle} />
        </div>
        <div className="vb-copyline">
          <span className="field__label">coordination_url</span>
          {coordinationUrl === null ? (
            <span className="muted vb-copyline__value">Not set. Connect this portal to your server under Self-Host.</span>
          ) : (
            <>
              <code className="mono vb-copyline__value">{coordinationUrl}</code>
              <CopyButton text={coordinationUrl} />
            </>
          )}
        </div>
      </div>
      <p className="field__hint">
        Hand both to the joining device manually. A shared link or QR format will come with the daemon and joiner
        integration. Neither value is the one-time secret, which only the origin akortd shows.
      </p>
    </div>
  );
}

export function Pairing() {
  const [input, setInput] = useState("");
  const parsed = parsePairingInput(input);

  return (
    <section className="view" aria-labelledby="view-title">
      <h1 id="view-title" className="view__title">Pairing Rendezvous</h1>
      <p className="view__subtitle">
        Helper for joining a device through a coordination server. It never contacts the rendezvous endpoint.
      </p>

      <div className="panel panel--raised stack">
        <h2 className="panel__title">What this portal does and does not do</h2>
        <ul className="vb-list">
          <li>
            Only the origin akortd generates the pairing offer and the one-time secret. The secret is shown out-of-band
            on the origin.
          </li>
          <li>This portal and the server never generate, see, or store pairing secrets.</li>
          <li>Offers expire in 10 minutes or less and are single-use.</li>
          <li>
            Fetching an offer consumes it, so this portal never fetches one. Only the joining device does, once.
          </li>
        </ul>
      </div>

      <div className="panel stack">
        <label className="field">
          <span className="field__label">Handle</span>
          <input
            className="input mono"
            value={input}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={parsed.kind === "error"}
            aria-describedby="pairing-input-hint"
            onChange={(event) => setInput(event.target.value)}
          />
          <span id="pairing-input-hint" className={parsed.kind === "error" ? "error-text" : "field__hint"}>
            {parsed.kind === "error" ? parsed.message : "Paste the origin-generated handle. Nothing is sent anywhere."}
          </span>
        </label>
      </div>

      {parsed.kind === "ok" ? <Result handle={parsed.handle} /> : null}

      <div className="panel stack">
        <h2 className="panel__title">Joiner steps</h2>
        <ol className="vb-list vb-list--ordered">
          <li>On the origin akortd, create a pairing offer. It prints the handle and a one-time secret.</li>
          <li>On the joining device, enable the Coordination Server (Mode 2) and use the same coordination_url.</li>
          <li>Enter the handle and coordination_url on the joiner, then type the one-time secret shown on the origin.</li>
          <li>
            The joiner fetches the offer once, within 10 minutes. If it is expired or already used, create a new offer
            on the origin.
          </li>
        </ol>
        <p className="field__hint">
          Repeated wrong handles lock the client IP out with growing back-off. Do not retry by guessing.
        </p>
      </div>
    </section>
  );
}
