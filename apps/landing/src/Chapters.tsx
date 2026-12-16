import { MISSION_COPY, ROUTING_COPY } from "./content/hero";
import { ExpandableShot } from "./ExpandableShot";

export function MissionChapter() {
  const copy = MISSION_COPY;
  return (
    <section id={copy.id} className="chapter chapter--mission" aria-labelledby="mission-heading">
      <div className="chapter-copy">
        <p className="chapter-eyebrow mono">{copy.eyebrow}</p>
        <h2 id="mission-heading" className="chapter-title">
          {copy.titleLead} <span className="chapter-title-muted">{copy.titleTail}</span>
        </h2>
        <p className="chapter-body">{copy.body}</p>
      </div>
      <div className="chapter-shot">
        <ExpandableShot
          slug="plan"
          alt={copy.shotAlt}
          className="shot--mission"
          ring={{ x: 68.9, y: 51.4, w: 13.25, h: 11.4 }}
          mobileCrop={{ width: 864, height: 540, x: -447, y: -168 }}
          mobileHeight={250}
        >
          <div className="shot-note">
            <p className="shot-note-label mono">
              <span className="hero-pin hero-pin--danger" aria-hidden="true" />
              <span className="shot-note-label-text">{copy.annotation.label}</span>
            </p>
            <p className="shot-note-text">{copy.annotation.text}</p>
          </div>
        </ExpandableShot>
      </div>
    </section>
  );
}

export function RoutingChapter() {
  const copy = ROUTING_COPY;
  return (
    <section id={copy.id} className="chapter chapter--routing" aria-labelledby="routing-heading">
      <div className="chapter-copy">
        <p className="chapter-eyebrow mono">{copy.eyebrow}</p>
        <h2 id="routing-heading" className="chapter-title">
          {copy.titleLead} <span className="chapter-title-muted">{copy.titleTail}</span>{" "}
          <span className="chip chip--amber chapter-title-chip">{copy.soonLabel}</span>
        </h2>
        <p className="chapter-body">{copy.body}</p>
        <p className="chapter-soon">{copy.soon}</p>
      </div>
      <div className="chapter-shot">
        <ExpandableShot
          slug="routing"
          alt={copy.shotAlt}
          className="shot--routing"
          mobileCrop={{ width: 957, height: 598, x: -307, y: -66 }}
          mobileHeight={250}
        />
      </div>
    </section>
  );
}
