import type { SVGProps } from "react";

interface MarkProps extends Omit<SVGProps<SVGSVGElement>, "viewBox"> {
  size?: number;
  decorative?: boolean;
}

export function PinBlockMark({ size = 24, decorative = true, className, ...rest }: MarkProps) {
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
