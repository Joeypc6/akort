import type { ReactNode } from "react";

// 24-grid, currentColor, decorative unless `title` is passed. Stroke is 1.5; the small UI glyphs default to 2 so they hold weight at 14-18px.
interface IconProps {
  size?: number;
  className?: string;
  title?: string;
  strokeWidth?: number;
}

interface FrameProps extends IconProps {
  defaultSize: number;
  defaultStroke?: number;
  filled?: boolean;
  children: ReactNode;
}

function Frame({
  size,
  defaultSize,
  className,
  title,
  strokeWidth,
  defaultStroke = 1.5,
  filled = false,
  children,
}: FrameProps) {
  const px = size ?? defaultSize;
  const a11y = title
    ? ({ role: "img", "aria-label": title } as const)
    : ({ "aria-hidden": true, focusable: false } as const);
  return (
    <svg
      width={px}
      height={px}
      viewBox="0 0 24 24"
      className={className}
      {...(filled
        ? { fill: "currentColor" }
        : {
            fill: "none",
            stroke: "currentColor",
            strokeWidth: strokeWidth ?? defaultStroke,
            strokeLinecap: "round",
            strokeLinejoin: "round",
          })}
      {...a11y}
    >
      {title ? <title>{title}</title> : null}
      {children}
    </svg>
  );
}

export function CopyIcon(props: IconProps) {
  return (
    <Frame defaultSize={14} defaultStroke={2} {...props}>
      <rect x="8.5" y="8.5" width="12" height="12" rx="2.25" />
      <path d="M5.5 15.5h-.75a1.5 1.5 0 0 1-1.5-1.5V4.75a1.5 1.5 0 0 1 1.5-1.5H14a1.5 1.5 0 0 1 1.5 1.5v.75" />
    </Frame>
  );
}

export function CheckIcon(props: IconProps) {
  return (
    <Frame defaultSize={14} defaultStroke={2} {...props}>
      <path d="m4.5 12.75 5 5 10-11" />
    </Frame>
  );
}

export function MenuIcon(props: IconProps) {
  return (
    <Frame defaultSize={18} defaultStroke={2} {...props}>
      <path d="M3.5 6.75h17M3.5 12h17M3.5 17.25h17" />
    </Frame>
  );
}

export function CloseIcon(props: IconProps) {
  return (
    <Frame defaultSize={16} defaultStroke={2} {...props}>
      <path d="m6 6 12 12M18 6 6 18" />
    </Frame>
  );
}

export function ExpandIcon(props: IconProps) {
  return (
    <Frame defaultSize={16} {...props}>
      <path d="M14.5 3.5h6v6M9.5 20.5h-6v-6M20.5 3.5l-7 7M3.5 20.5l7-7" />
    </Frame>
  );
}

export function ArrowRightIcon(props: IconProps) {
  return (
    <Frame defaultSize={16} {...props}>
      <path d="M4 12h16M13.5 5.5 20 12l-6.5 6.5" />
    </Frame>
  );
}

export function ExternalIcon(props: IconProps) {
  return (
    <Frame defaultSize={14} {...props}>
      <path d="M10 5H6.5A2 2 0 0 0 4.5 7v10.5a2 2 0 0 0 2 2H17a2 2 0 0 0 2-2V14M14 4.5h5.5V10M19.5 4.5l-9 9" />
    </Frame>
  );
}

export function GitHubIcon(props: IconProps) {
  return (
    <Frame defaultSize={18} filled {...props}>
      <path
        transform="scale(1.5)"
        d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.6 7.6 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"
      />
    </Frame>
  );
}
