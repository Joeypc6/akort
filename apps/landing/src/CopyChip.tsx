import { useRef, useState } from "react";
import { CheckIcon, CopyIcon } from "./components/Icons";
import { COPY } from "./content/en";
import { stripShellPrompt } from "./releases";

export function CopyChip({
  command,
  label,
  buttonLabel = COPY.hero.copy,
  variant = "chip",
}: {
  command: string;
  label: string;
  buttonLabel?: string;
  variant?: "chip" | "line";
}) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  const codeRef = useRef<HTMLElement | null>(null);
  const clean = stripShellPrompt(command);

  async function handleCopy() {
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        await navigator.clipboard.writeText(clean);
        setState("copied");
        return;
      }
      throw new Error("Clipboard unavailable");
    } catch {
      setState("failed");
      if (codeRef.current) {
        const range = document.createRange();
        range.selectNodeContents(codeRef.current);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
      }
    }
  }

  return (
    <div className={`cli-chip cli-chip-${variant} mono`} role="group" aria-label={label}>
      <span className="cli-prompt" aria-hidden="true">
        $
      </span>
      <code ref={codeRef}>{clean}</code>
      <button type="button" className="cli-copy-btn mono" onClick={() => void handleCopy()}>
        {state === "copied" ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
        <span>
          {state === "copied"
            ? COPY.hero.copied
            : state === "failed"
              ? COPY.hero.copyFailed
              : buttonLabel}
        </span>
      </button>
      <span className="sr-only" role="status" aria-live="polite">
        {state === "copied" ? "Command copied to clipboard." : ""}
      </span>
    </div>
  );
}
