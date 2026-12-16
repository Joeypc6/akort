import { useRef, useState, type CSSProperties, type ReactNode } from "react";
import { ExpandIcon } from "./components/Icons";
import { SHOT_COPY } from "./content/hero";
import type { ShowcaseSlug } from "./content/en";
import { Lightbox } from "./Lightbox";

export interface ShotRing {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface MobileCrop {
  width: number;
  height: number;
  x: number;
  y: number;
}

const CROP_REF_WIDTH = 350;

export function ExpandableShot({
  slug,
  alt,
  caption,
  className,
  priority = false,
  mobileCrop,
  mobileHeight = 250,
  ring,
  children,
}: {
  slug: ShowcaseSlug;
  alt: string;
  caption?: string;
  className?: string;
  priority?: boolean;
  /** Pixels at a 350px-wide frame: scaled image size and the offset of its top-left corner. */
  mobileCrop?: MobileCrop;
  /** Frame height in px at a 350px-wide frame when cropped. */
  mobileHeight?: number;
  /** Highlight rectangle in percent of the 1440×900 image. */
  ring?: ShotRing;
  children?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement | null>(null);

  const cropStyle = mobileCrop
    ? ({
        "--crop-w": (mobileCrop.width / CROP_REF_WIDTH) * 100,
        "--crop-x": (mobileCrop.x / CROP_REF_WIDTH) * 100,
        "--crop-y": (mobileCrop.y / CROP_REF_WIDTH) * 100,
        "--crop-ar": `${CROP_REF_WIDTH} / ${mobileHeight}`,
      } as CSSProperties)
    : undefined;

  function close() {
    setOpen(false);
    triggerRef.current?.focus();
  }

  return (
    <figure
      className={className ? `shot ${className}` : "shot"}
      data-crop={mobileCrop ? "" : undefined}
      style={cropStyle}
    >
      <div className="shot-box">
        <div className="shot-frame">
          <button
            ref={triggerRef}
            type="button"
            className="shot-open"
            aria-haspopup="dialog"
            aria-label={`${SHOT_COPY.expandLabel}: ${alt}`}
            onClick={() => setOpen(true)}
          >
            <span className="shot-stage">
              <picture>
                <source srcSet={`/screenshots/${slug}.webp`} type="image/webp" />
                <img
                  src={`/screenshots/${slug}.png`}
                  alt=""
                  width={1440}
                  height={900}
                  loading={priority ? "eager" : "lazy"}
                  fetchPriority={priority ? "high" : "auto"}
                  decoding="async"
                />
              </picture>
              {ring ? (
                <span
                  className="shot-ring"
                  aria-hidden="true"
                  style={{
                    left: `${ring.x}%`,
                    top: `${ring.y}%`,
                    width: `${ring.w}%`,
                    height: `${ring.h}%`,
                  }}
                />
              ) : null}
            </span>
            <span className="shot-expand" aria-hidden="true">
              {SHOT_COPY.expand}
              <ExpandIcon size={14} />
            </span>
          </button>
        </div>
        {children ? <div className="shot-overlay">{children}</div> : null}
      </div>
      {caption ? <figcaption className="shot-caption">{caption}</figcaption> : null}
      {open ? <Lightbox slug={slug} alt={alt} caption={caption} onClose={close} /> : null}
    </figure>
  );
}
