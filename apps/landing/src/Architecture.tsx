import { COPY } from "./content/en";

const BOX = { fill: "#0A0A0B", stroke: "#262629" } as const;
const TITLE = { fill: "#F4F4F5", fontSize: 14, fontWeight: 600, fontFamily: "Inter, sans-serif" } as const;
const MONO = { fill: "#A1A1AA", fontSize: 12, fontFamily: "JetBrains Mono, monospace" } as const;

export function Architecture() {
  return (
    <div className="arch-grid">
      <div className="arch-diagram-wrap">
        <svg
          className="arch-svg"
          viewBox="0 0 860 280"
          role="img"
          aria-labelledby="arch-svg-title arch-svg-desc"
        >
          <title id="arch-svg-title">Akort architecture</title>
          <desc id="arch-svg-desc">
            Akort Desktop clients connect over an end-to-end encrypted mesh to your own Akort daemon.
            The daemon stores state in SQLite WAL and runs agents in bwrap and cgroup v2 sandboxes
            against hosted model providers or local /v1 endpoints.
          </desc>

          <rect x="16" y="80" width="200" height="120" rx="6" {...BOX} />
          <text x="32" y="110" {...TITLE}>
            Akort Desktop
          </text>
          <text x="32" y="134" {...MONO}>
            Rust + GPUI · 120fps
          </text>
          <text x="32" y="158" {...MONO}>
            Agent tree · Plan DAG
          </text>
          <text x="32" y="182" {...MONO}>
            Routing · Usage
          </text>

          <rect x="268" y="104" width="130" height="72" rx="6" {...BOX} strokeDasharray="4 4" />
          <text x="284" y="134" {...TITLE}>
            E2EE mesh
          </text>
          <text x="284" y="156" {...MONO}>
            Sovereign
          </text>

          <rect x="450" y="40" width="200" height="200" rx="6" fill="#121214" stroke="#3D3D3F" />
          <text x="466" y="70" {...TITLE}>
            Your Akort daemon
          </text>
          <line x1="466" y1="84" x2="634" y2="84" stroke="#262629" />
          <text x="466" y="112" {...MONO}>
            SQLite (WAL)
          </text>
          <text x="466" y="136" {...MONO}>
            bwrap sandbox
          </text>
          <text x="466" y="160" {...MONO}>
            cgroup v2 limits
          </text>
          <text x="466" y="184" {...MONO}>
            Sticky account routing
          </text>
          <text x="466" y="222" fill="#72E0B0" fontSize="11" fontFamily="JetBrains Mono, monospace">
            No hosted login
          </text>

          <rect x="702" y="56" width="142" height="72" rx="6" {...BOX} />
          <text x="718" y="86" {...TITLE}>
            Model providers
          </text>
          <text x="718" y="108" {...MONO}>
            Hosted APIs
          </text>

          <rect x="702" y="152" width="142" height="72" rx="6" {...BOX} />
          <text x="718" y="182" {...TITLE}>
            Local /v1
          </text>
          <text x="718" y="204" {...MONO}>
            On your hardware
          </text>

          <path d="M 216 140 L 268 140" fill="none" stroke="#7A7B8A" strokeWidth="1.5" />
          <path d="M 398 140 L 450 140" fill="none" stroke="#7A7B8A" strokeWidth="1.5" />
          <path d="M 650 110 C 676 110, 676 92, 702 92" fill="none" stroke="#747682" strokeWidth="1.5" />
          <path d="M 650 170 C 676 170, 676 188, 702 188" fill="none" stroke="#747682" strokeWidth="1.5" />
        </svg>
      </div>

      <div className="arch-legend">
        <dl className="arch-stack">
          {COPY.architecture.stack.map((item) => (
            <div key={item.term} className="arch-stack-row">
              <dt className="mono">{item.term}</dt>
              <dd>{item.detail}</dd>
            </div>
          ))}
        </dl>
        <p className="arch-note">{COPY.architecture.sovereignNote}</p>
      </div>
    </div>
  );
}
