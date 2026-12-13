import type { AgentState } from "../demo/atlas";

interface IconProps {
  size?: number;
  className?: string;
}

export function AgentStateIcon({
  state,
  size = 14,
  className,
}: {
  state: AgentState;
  size?: number;
  className?: string;
}) {
  const common = {
    width: size,
    height: size,
    viewBox: "0 0 16 16",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.6,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
    "aria-hidden": "true" as const,
    focusable: "false" as const,
    className,
  };

  switch (state) {
    case "running":
      return (
        <svg {...common}>
          <path d="M8 1.5v2.4M8 12.1v2.4M1.5 8h2.4M12.1 8h2.4M3.4 3.4l1.7 1.7M10.9 10.9l1.7 1.7M12.6 3.4l-1.7 1.7M5.1 10.9l-1.7 1.7" />
        </svg>
      );
    case "waiting":
      return (
        <svg {...common}>
          <circle cx="4.5" cy="3.5" r="1.5" />
          <circle cx="11.5" cy="3.5" r="1.5" />
          <circle cx="8" cy="12.5" r="1.5" />
          <path d="M4.5 5v2a2 2 0 0 0 2 2h3a2 2 0 0 0 2-2V5M8 9v2" />
        </svg>
      );
    case "needs_you":
      return (
        <svg {...common}>
          <path d="M8 1.6 14.4 8 8 14.4 1.6 8 8 1.6Z" />
          <path d="M8 5.2v5.6M5.2 8h5.6" />
        </svg>
      );
    case "queued":
      return (
        <svg {...common}>
          <path d="M5.5 3.2v9.6M10.5 3.2v9.6" />
        </svg>
      );
    case "done":
      return (
        <svg {...common}>
          <circle cx="8" cy="8" r="6" />
          <path d="m5.5 8.1 1.7 1.7 3.4-3.6" />
        </svg>
      );
    case "failed":
      return (
        <svg {...common}>
          <circle cx="8" cy="8" r="6" />
          <path d="m5.7 5.7 4.6 4.6M10.3 5.7l-4.6 4.6" />
        </svg>
      );
    case "stopped":
      return (
        <svg {...common}>
          <rect x="3.5" y="3.5" width="9" height="9" rx="1.2" />
        </svg>
      );
  }
}

export function ReconnectIcon({ size = 13, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <path d="M13.5 8A5.5 5.5 0 1 1 11.9 4.1" />
      <path d="M13.5 2.5v3h-3" />
    </svg>
  );
}

export function CopyIcon({ size = 14, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.5}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
      <path d="M3.5 10.5h-1a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1h7a1 1 0 0 1 1 1v1" />
    </svg>
  );
}

export function CheckIcon({ size = 14, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <path d="m3.5 8.5 3 3 6-6.5" />
    </svg>
  );
}

export function MenuIcon({ size = 18, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
    </svg>
  );
}

export function CloseIcon({ size = 16, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <path d="m4 4 8 8M12 4l-8 8" />
    </svg>
  );
}
