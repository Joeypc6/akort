import type { SVGProps } from "react";

interface MarkProps extends Omit<SVGProps<SVGSVGElement>, "viewBox"> {
  size?: number;
  decorative?: boolean;
}

export function PinBlockMark({
  size = 32,
  decorative = true,
  className,
  ...rest
}: MarkProps) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 64 64"
      width={size}
      height={size}
      className={className}
      aria-hidden={decorative ? "true" : undefined}
      focusable="false"
      {...rest}
    >
      <path fill="#F4F4F5" d="M32 8H56V32H44V20H20V24H9.373A24 24 0 0 1 32 8Z" />
      <path fill="#F4F4F5" d="M32 56H8V32H20V44H44V40H54.627A24 24 0 0 1 32 56Z" />
      <path fill="#E5A93B" d="M28 28H36V36H28Z" />
    </svg>
  );
}

interface LockupProps extends Omit<SVGProps<SVGSVGElement>, "viewBox"> {
  height?: number;
  decorative?: boolean;
}

export function PinBlockLockup({
  height = 36,
  decorative = true,
  className,
  ...rest
}: LockupProps) {
  const width = Math.round((260 / 64) * height);
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 260 64"
      width={width}
      height={height}
      fill="currentColor"
      className={className}
      aria-hidden={decorative ? "true" : undefined}
      focusable="false"
      {...rest}
    >
      <g transform="translate(51.5 8) scale(0.75)">
        <path d="M32 8H56V32H44V20H20V24H9.373A24 24 0 0 1 32 8Z" />
        <path d="M32 56H8V32H20V44H44V40H54.627A24 24 0 0 1 32 56Z" />
        <path d="M28 28H36V36H28Z" />
      </g>
      <text
        x="106.5"
        y="45.5"
        fontFamily="'Inter', 'Fira Sans', 'Adwaita Sans', -apple-system, sans-serif"
        fontSize="37"
        fontWeight="600"
        letterSpacing="-0.55"
      >
        A<tspan dx="-0.3">k</tspan>or<tspan dx="0.9">t</tspan>
      </text>
    </svg>
  );
}
