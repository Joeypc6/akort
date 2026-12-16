import { ECONOMICS_COPY } from "../content/economics";
import { DelegationCalculator } from "./DelegationCalculator";

const copy = ECONOMICS_COPY;

export function Economics() {
  return (
    <section id="economics" className="section econ-section" aria-labelledby="economics-heading">
      <div className="container">
        <p className="econ-eyebrow">{copy.eyebrow}</p>
        <h2 id="economics-heading" className="econ-title">
          {copy.headingLead} <span className="econ-title-muted">{copy.headingMuted}</span>
        </h2>

        <ul className="econ-stats">
          {copy.stats.map((stat) => (
            <li key={stat.lead} className="econ-stat">
              <p className="econ-stat-num">
                {stat.lead}
                <span className="econ-stat-tail">{stat.tail}</span>
              </p>
              <p className="econ-stat-text">{stat.text}</p>
            </li>
          ))}
        </ul>
        <p className="econ-source">{copy.source}</p>

        <DelegationCalculator />
      </div>
    </section>
  );
}
