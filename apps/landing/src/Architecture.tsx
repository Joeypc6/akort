import { COPY } from "./content/en";

export function Architecture() {
  return (
    <div className="arch-grid">
      <div className="arch-diagram-wrap">
        <svg
          className="arch-svg"
          viewBox="0 0 860 320"
          role="img"
          aria-labelledby="arch-svg-title arch-svg-desc"
        >
          <title id="arch-svg-title">
            Akort sovereign multi-machine architecture diagram
          </title>
          <desc id="arch-svg-desc">
            Native macOS and Linux desktops and iOS and Android phones connect over LAN,
            Tailscale, SSH, or an optional self-hosted relay to your own Akort daemon, which
            holds the durable mission record and drives selected harnesses, worktrees, and
            local GPUs.
          </desc>

          <rect x="16" y="24" width="210" height="118" rx="10" fill="#121214" stroke="#2A2A2C" />
          <text x="32" y="52" fill="#F4F4F5" fontSize="14" fontWeight="600" fontFamily="Inter, sans-serif">
            Desktop clients
          </text>
          <text x="32" y="74" fill="#A1A1AA" fontSize="12" fontFamily="JetBrains Mono, monospace">
            macOS · Linux (GPUI)
          </text>
          <text x="32" y="98" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Live tree, diffs, policy edits
          </text>
          <text x="32" y="118" fill="#8E8E98" fontSize="11" fontFamily="JetBrains Mono, monospace">
            Direct local socket or remote
          </text>

          <rect x="16" y="176" width="210" height="120" rx="10" fill="#121214" stroke="#2A2A2C" />
          <text x="32" y="204" fill="#F4F4F5" fontSize="14" fontWeight="600" fontFamily="Inter, sans-serif">
            Mobile clients
          </text>
          <text x="32" y="226" fill="#A1A1AA" fontSize="12" fontFamily="JetBrains Mono, monospace">
            iOS SwiftUI · Android Compose
          </text>
          <text x="32" y="250" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Answer Needs you, inspect tree
          </text>
          <text x="32" y="272" fill="#8E8E98" fontSize="11" fontFamily="JetBrains Mono, monospace">
            On-device offline drafts + outbox
          </text>

          <rect x="268" y="88" width="150" height="144" rx="10" fill="#0A0A0B" stroke="#262629" strokeDasharray="4 4" />
          <text x="284" y="116" fill="#F4F4F5" fontSize="13" fontWeight="600" fontFamily="Inter, sans-serif">
            Your transport
          </text>
          <text x="284" y="140" fill="#D4D4DC" fontSize="12" fontFamily="JetBrains Mono, monospace">
            • Direct LAN
          </text>
          <text x="284" y="162" fill="#D4D4DC" fontSize="12" fontFamily="JetBrains Mono, monospace">
            • Tailscale
          </text>
          <text x="284" y="184" fill="#D4D4DC" fontSize="12" fontFamily="JetBrains Mono, monospace">
            • SSH tunnel
          </text>
          <text x="284" y="206" fill="#A1A1AA" fontSize="12" fontFamily="JetBrains Mono, monospace">
            • Self-hosted relay
          </text>

          <rect x="460" y="42" width="186" height="236" rx="10" fill="#18181B" stroke="#3D3D3F" />
          <text x="476" y="72" fill="#F4F4F5" fontSize="14" fontWeight="600" fontFamily="Inter, sans-serif">
            Your Akort daemon
          </text>
          <text x="476" y="94" fill="#72E0B0" fontSize="11" fontFamily="JetBrains Mono, monospace">
            Owning host · studio-m4
          </text>
          <line x1="476" y1="110" x2="630" y2="110" stroke="#262629" />
          <text x="476" y="134" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Durable mission log
          </text>
          <text x="476" y="156" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Provider & account profiles
          </text>
          <text x="476" y="178" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Sticky pin & fallback engine
          </text>
          <text x="476" y="200" fill="#D4D4DC" fontSize="12" fontFamily="Inter, sans-serif">
            Git worktrees & receipts
          </text>
          <text x="476" y="242" fill="#8E8E98" fontSize="11" fontFamily="JetBrains Mono, monospace">
            No hosted login or cloud DB
          </text>

          <rect x="684" y="24" width="160" height="80" rx="10" fill="#121214" stroke="#2A2A2C" />
          <text x="700" y="52" fill="#F4F4F5" fontSize="13" fontWeight="600" fontFamily="Inter, sans-serif">
            Hosted harnesses
          </text>
          <text x="700" y="74" fill="#A1A1AA" fontSize="11" fontFamily="JetBrains Mono, monospace">
            Claude · Codex · ACP
          </text>
          <text x="700" y="92" fill="#8E8E98" fontSize="11" fontFamily="Inter, sans-serif">
            Calls chosen provider API
          </text>

          <rect x="684" y="120" width="160" height="80" rx="10" fill="#121214" stroke="#2A2A2C" />
          <text x="700" y="148" fill="#F4F4F5" fontSize="13" fontWeight="600" fontFamily="Inter, sans-serif">
            Local GPU /v1
          </text>
          <text x="700" y="170" fill="#A1A1AA" fontSize="11" fontFamily="JetBrains Mono, monospace">
            vLLM · Ollama · llama.cpp
          </text>
          <text x="700" y="188" fill="#8E8E98" fontSize="11" fontFamily="Inter, sans-serif">
            Stays on your hardware
          </text>

          <rect x="684" y="216" width="160" height="80" rx="10" fill="#121214" stroke="#2A2A2C" />
          <text x="700" y="244" fill="#F4F4F5" fontSize="13" fontWeight="600" fontFamily="Inter, sans-serif">
            Local worktrees
          </text>
          <text x="700" y="266" fill="#A1A1AA" fontSize="11" fontFamily="JetBrains Mono, monospace">
            Git repos · test runners
          </text>
          <text x="700" y="284" fill="#8E8E98" fontSize="11" fontFamily="Inter, sans-serif">
            Never uploaded to Akort
          </text>

          <path d="M 226 83 C 247 83, 247 132, 268 132" fill="none" stroke="#7A7B8A" strokeWidth="1.5" />
          <path d="M 226 236 C 247 236, 247 188, 268 188" fill="none" stroke="#7A7B8A" strokeWidth="1.5" />
          <path d="M 418 160 L 460 160" fill="none" stroke="#7A7B8A" strokeWidth="1.8" />
          <path d="M 646 110 C 665 110, 665 64, 684 64" fill="none" stroke="#747682" strokeWidth="1.5" />
          <path d="M 646 160 L 684 160" fill="none" stroke="#747682" strokeWidth="1.5" />
          <path d="M 646 210 C 665 210, 665 256, 684 256" fill="none" stroke="#747682" strokeWidth="1.5" />
        </svg>
      </div>

      <div className="arch-legend">
        <ol className="arch-steps">
          <li>
            <strong>Clients connect to your host.</strong> Native macOS, Linux, iOS, and Android
            apps speak directly to your Akort daemon over local socket, LAN, Tailscale, SSH, or an
            optional self-hosted relay you control.
          </li>
          <li>
            <strong>State lives on the owning machine.</strong> Durable mission logs, provider
            credentials, account pools, and git worktrees stay on your workstation or build server.
          </li>
          <li>
            <strong>Mobile stays useful offline.</strong> Drafts and queued answers sit in an
            on-device outbox and reconcile cleanly when your phone reconnects.
          </li>
          <li>
            <strong>Explicit model boundary.</strong> {COPY.architecture.sovereignNote}
          </li>
        </ol>
      </div>
    </div>
  );
}
