import type { SVGProps } from "react";

interface MarkProps extends Omit<SVGProps<SVGSVGElement>, "viewBox"> {
  size?: number;
  decorative?: boolean;
}

export function PinBlockMark({ size = 24, decorative = true, className, ...rest }: MarkProps) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 24 24"
      width={size}
      height={size}
      className={className}
      aria-hidden={decorative ? "true" : undefined}
      focusable="false"
      {...rest}
    >
      <rect width="24" height="24" rx="6" style={{ fill: "var(--amber)" }} />
      <rect x="8" y="8" width="8" height="8" rx="1.5" style={{ fill: "var(--on-amber)" }} />
    </svg>
  );
}
