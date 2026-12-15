import { useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { isCoordinationApiError } from "../api/client";
import { useCoordination } from "../api/context";
import { SigningError, importOperatorSeed } from "../api/signing";
import { ID_PATTERN } from "../api/types";
import "./views-a.css";

const ERROR_HINTS: Record<string, string> = {
  bad_signature: "The signature did not verify. Check the operator seed.",
  replay: "This revocation nonce was already relayed.",
  rate_limited: "Too many requests. Try again shortly.",
  network_error: "The coordination server could not be reached.",
  invalid_id: "The environment or device id is not valid.",
  capacity: "The server is at capacity for revocation signers. Try again later.",
};

export interface RevokeDialogProps {
  environmentId: string;
  onClose(): void;
  // Receives the id of the connection the revocation was sent to; the caller decides whether it is still current.
  onRevoked(connectionId: number): void;
}

type Phase = "idle" | "signing" | "sending" | "done";
type Outcome = { kind: "success"; deviceId: string; operatorPubB64: string } | { kind: "error"; message: string; code: string | null };

function describeError(error: unknown): Outcome {
  if (isCoordinationApiError(error)) {
    const retry = error.retryAfterSecs === null ? "" : ` Retry after ${error.retryAfterSecs}s.`;
    return { kind: "error", code: error.code, message: `${ERROR_HINTS[error.code] ?? "The server rejected the request."}${retry}` };
  }
  if (error instanceof SigningError) return { kind: "error", code: null, message: error.message };
  return { kind: "error", code: null, message: "Could not sign or send the revocation." };
}

export function RevokeDialog({ environmentId, onClose, onRevoked }: RevokeDialogProps) {
  const { connection } = useCoordination();
  // The dialog is bound to the connection it was opened on; it never posts anywhere else.
  const [opened] = useState(connection);
  const titleId = useId();
  const descriptionId = useId();
  const deviceFieldId = useId();
  const deviceErrorId = useId();
  const seedFieldId = useId();
  const seedHintId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const deviceInputRef = useRef<HTMLInputElement>(null);
  const pending = useRef<AbortController | null>(null);
  const [deviceId, setDeviceId] = useState("");
  const [seed, setSeed] = useState("");
  const [phase, setPhase] = useState<Phase>("idle");
  const [outcome, setOutcome] = useState<Outcome | null>(null);

  const stale = connection.id !== opened.id;
  const deviceIdValid = ID_PATTERN.test(deviceId);
  const showDeviceError = deviceId !== "" && !deviceIdValid;
  const busy = phase === "signing" || phase === "sending";
  const canSubmit = deviceIdValid && seed.trim() !== "" && !busy && phase !== "done" && !stale;

  // The native modal makes the rest of the page inert; focus handoff is DOM state outside React.
  useEffect(() => {
    const dialog = dialogRef.current;
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialog?.showModal();
    deviceInputRef.current?.focus();
    return () => {
      pending.current?.abort();
      pending.current = null;
      if (dialog?.open) dialog.close();
      opener?.focus();
    };
  }, []);

  // A switched connection invalidates anything not yet posted.
  useEffect(() => {
    if (connection.id !== opened.id) {
      pending.current?.abort();
      pending.current = null;
    }
  }, [connection.id, opened.id]);

  // Cancel really cancels only until the POST is issued; after that the request cannot be recalled.
  function dismiss() {
    pending.current?.abort();
    onClose();
  }

  function onKeyDown(event: KeyboardEvent<HTMLDialogElement>) {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    dismiss();
  }

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    const attempt = new AbortController();
    pending.current = attempt;
    setPhase("signing");
    setOutcome(null);
    try {
      const signer = await importOperatorSeed(seed);
      const envelope = await signer.signRevocation({ environment_id: environmentId, device_id: deviceId });
      if (attempt.signal.aborted) {
        setPhase("idle");
        return;
      }
      pending.current = null;
      setPhase("sending");
      await opened.api.postRevocation(envelope);
      setSeed("");
      setPhase("done");
      setOutcome({ kind: "success", deviceId, operatorPubB64: signer.operatorPubB64 });
      onRevoked(opened.id);
    } catch (error) {
      setPhase("idle");
      if (!attempt.signal.aborted) setOutcome(describeError(error));
    }
  }

  const dismissLabel = phase === "done" ? "Close" : phase === "sending" ? "Close (request already sent)" : "Cancel";

  return (
    <dialog
      ref={dialogRef}
      className="panel panel--raised va-dialog"
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      onKeyDown={onKeyDown}
      onCancel={(event) => {
        event.preventDefault();
        dismiss();
      }}
    >
      <h2 id={titleId} className="panel__title">
        Revoke device
      </h2>
      <form className="stack" onSubmit={(event) => void onSubmit(event)}>
        <p id={descriptionId} className="muted">
          The coordination server only relays the signed envelope. It cannot create, alter or enforce a revocation: the
          origin daemon verifies the operator key and decides whether to honor it. Your seed is imported into memory in
          this tab only, used to sign once, and never stored or sent.
        </p>
        <dl className="kv">
          <dt>environment_id</dt>
          <dd className="mono">{environmentId}</dd>
        </dl>
        <div className="field">
          <label className="field__label" htmlFor={deviceFieldId}>
            device_id
          </label>
          <input
            id={deviceFieldId}
            ref={deviceInputRef}
            className="input mono"
            value={deviceId}
            maxLength={64}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={showDeviceError}
            aria-describedby={showDeviceError ? deviceErrorId : undefined}
            onChange={(event) => setDeviceId(event.target.value)}
          />
          {showDeviceError ? (
            <span id={deviceErrorId} className="field__hint error-text">
              1–64 characters: letters, digits, underscore or hyphen.
            </span>
          ) : null}
        </div>
        <div className="field">
          <label className="field__label" htmlFor={seedFieldId}>
            Operator seed
          </label>
          <input
            id={seedFieldId}
            className="input mono"
            type="password"
            value={seed}
            autoComplete="off"
            spellCheck={false}
            aria-describedby={seedHintId}
            onChange={(event) => setSeed(event.target.value)}
          />
          <span id={seedHintId} className="field__hint">
            32 bytes as 64 hex characters or base64url. Cleared when this dialog closes.
          </span>
        </div>

        {stale ? (
          <p role="alert" className="error-text">
            The connection changed. Close this dialog and reopen it on the new connection.
          </p>
        ) : null}
        {outcome?.kind === "error" ? (
          <p role="alert" className="error-text">
            {outcome.message}
            {outcome.code === null ? null : (
              <>
                {" "}
                <span className="mono">({outcome.code})</span>
              </>
            )}
          </p>
        ) : null}
        {outcome?.kind === "success" ? (
          <div role="status">
            <p>
              Signed envelope for <span className="mono">{outcome.deviceId}</span> relayed. The origin daemon decides
              whether to honor it.
            </p>
            <p className="field__hint">
              operator_pub_b64: <span className="mono">{outcome.operatorPubB64}</span>
            </p>
          </div>
        ) : null}

        <div className="row va-dialog__actions">
          <button type="button" className="btn" onClick={dismiss}>
            {dismissLabel}
          </button>
          {phase === "done" ? null : (
            <button type="submit" className="btn btn--danger" disabled={!canSubmit}>
              {phase === "signing" ? "Signing…" : phase === "sending" ? "Sending…" : "Sign and relay revocation"}
            </button>
          )}
        </div>
      </form>
    </dialog>
  );
}
