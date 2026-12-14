# 06 · akort.dev

**Review target.** On one public page, a visitor opens the Map view branch of Atlas → Live courier tracking, sees a provider outage without losing its siblings, compares routes, and chooses a native download or copies the CLI command. Every displayed change is reproducible from the same local example. No account, pairing code or access to a real mission is needed.

## Boundary and visual direction

Build `apps/landing` as a standalone Vite + React + TypeScript site with static output in `dist/`. No runtime dependency on Cargo, GPUI, UniFFI, `AkortClient`, a daemon or a hosted identity service. Keep product behavior aligned with [00](00-workspace-and-seams.md), [04](04-frontend-gpui.md) and [05](05-mobile-apps.md). The native apps remain the working clients. Board 114 illustrates Land Lane inside the app. There is no supplied public-site artboard. The page geometry and copy below are proposed web design decisions.

Use the Oxide / Zed / Teenage Engineering register of precision, **built like a part**. Use true black through the page, exact rules, aligned figures, flat type and functional controls. Let the active mission be the hero graphic. No decorative gradients, glow, illustration, fake traffic lights, floating metrics, autoplay or looping canvas. Explain the workflow in plain language. Never present fixture timings, capability cells or cache ratios as measured production results.

## Shared visual contract

Use opaque sRGB at rest. These seven elevations, in order, are exhaustive. Surfaces stay flat. Signal fills and graph dots do not add elevations.

| Level | Token | Value | Use |
| --- | --- | --- | --- |
| L0 | `bg` | `#000000` | Reading bed and canvas |
| L1 | `nav` | `#0A0A0B` | Navigation and chrome |
| L2 | `panel`, `composer` | `#121214` | Cards and writing surfaces |
| L3 | `raised` | `#18181B` | Selection and hover |
| L4 | `tray` | `#1C1D21` | Attached actions |
| L5 | `menu` | `#1F2024` | Context menus and pickers |
| L6 | `palette` | `#232428` | Palette and dialogs |

| Family | Tokens |
| --- | --- |
| Boundaries | `hairline #19191A`, `line #262629`, `cardEdge #2A2A2C`, `hoverEdge #3D3D3F`, `inputEdge #666770` |
| Graph and overlays | `edgeIdle #747682`, `path #7A7B8A`, `lip #36373B`, `highlight #303136` |
| Type | `ink #F4F4F5`, `body #D4D4DC`, `muted #A1A1AA`, `tertiary #8E8E98`, `disabled #71717A` |
| Actions | `primary #3064E8`, `on #FFFFFF`, `accent #AD8DFD`, `focus #A689F1`, `tint #222F4A`, `danger #F89CA8` |
| Identity and recovery | `brand #E5A93B`, `reconnect #F0A85B`, `warn #271F13` |

At most one filled primary CTA per view, including overlays. Demote the underlying action while a sheet owns focus. Use a 2px focus ring with a 2px offset at 1×, a 64% `#000000` palette scrim, 4.5∶1 readable text and 3∶1 meaningful graphics. Keep explanations legible even when controls are disabled. Use [05 · Pin Block](../../brand/mark-accent.svg) unchanged. Brass belongs exclusively to the square pin. Never recolor the two ink halves.

| Agent state | Glyph | Color |
| --- | --- | --- |
| Running | `loader` radial ticks | `#72E0B0` |
| Waiting | `git-fork` | `#93BBFF` |
| Needs you | `diamond-plus` | `#FFCA6A` |
| Queued | `pause` | `#C3ACFF` |
| Done | `circle-check` | `#A9BBCF` |
| Failed | `circle-x` | `#FF9292` |
| Stopped | `square` | `#BCC3CC` |

Always pair glyph with color and an accessible state name. Role glyphs stay neutral. **Reconnecting** overlays Running, Waiting or Queued with `rotate-cw`, `warn` fill and `reconnect` text. Keep exactly seven state buckets. Count unique agents, including the root once. The Needs you inbox counts unresolved request IDs separately.

### Identity and type

Use the canonical [brand assets](../../brand/rationale.md) from the repository at build time. `src/Brand.tsx` imports [mark-accent.svg](../../brand/mark-accent.svg) as a fixed SVG asset. Preserve its 64×64 viewBox, 8-unit module, two r24 arcs, 180° mated halves, 20..44 bore and 28..36 square brass pin. At 16px the pin is 2×2px. Render at 32px in navigation and 16px as favicon. Use the [lockup](../../brand/lockup.svg) where the full name is required. Inline the monochrome lockup with `currentColor` set to `ink`. Preserve its Inter 600 lettering, spacing and aspect ratio. Give a linked mark the accessible name Akort home. Hide redundant marks beside visible names. No brass text, routes, chart series or hover tints.

Self-host licensed Inter 400/500/600/700 and JetBrains Mono in `public/fonts/`. Use Inter 600 for 56/60px hero and 32/38px section titles, 16/24px body, 13/18px medium navigation, 12/16px tabular mono metadata and 14/20px mono commands. Below 768px use 36/40px hero, 26/32px headings and body at 16/24px. Keep the headline within 20ch and explanation within 60ch. Align to a 4px rhythm. Use 1px `line` rules between sections, 8px control radii, 10px panel radius and at least 44px touch targets. Provide visible keyboard focus and reduced motion. Avoid sticky elements that obscure destinations.

## Page structure and responsive layout

Keep one document with normal links to `#tree`, `#capabilities`, `#routing`, `#architecture` and `#download`. Include a skip link, one h1, heading landmarks, canonical URL `https://akort.dev/`, descriptive metadata and a concise title, “Akort · Native agent orchestration”. Render navigation, product explanation, initial example, architecture and download content as static HTML during the Vite build. Hydrate the interactive examples in React. With JavaScript off the page still explains the example, exposes the table legend and offers real release links and selectable commands.

| Viewport | Container | Layout |
| --- | --- | --- |
| ≥1280px | Centered, max 1440px, min 48px outer gutters. 12 equal tracks with 24px gaps. | 64px header. 80px before hero and 96px section spacing. Hero copy spans four tracks and Tree eight. Matrix and routing examples span the full width. |
| 768–1279px | 32px gutters, eight tracks, 16px gaps | 60px header. 64px section spacing. Stack copy above Tree. Place architecture legend beside the route diagram when both fit. |
| <768px | 16px gutters, four tracks, 12px gaps | 56px header with named menu disclosure and Back/Escape. 48px section spacing. At 390px use a 358px content width. Stack all sections. Tree offers Outline and a horizontally navigable LR canvas. Only bounded regions may scroll horizontally. |

**Hero.** Use “One mission. Many agents.” followed by “Follow the work from your desktop or phone. See what’s waiting, answer a question and keep each agent on its account.” Place one filled **Get Akort** anchor to downloads. Keep header links, demo controls, Copy and platform links unfilled. On return, focus the invoking control. Every interactive module is labeled **Interactive example · Atlas**. Use one persistent local scenario across sections, with a visible Reset example action.

**Product fidelity.** The standalone Tree is a cropped component, with no counterfeit OS frame or inspector column. For any full workspace illustrations use approved [desktop captures](04-frontend-gpui.md#window-geometry). Preserve 40px chrome, 32px Coordinator strip, 36px panel toolbar and 34px status strip. At 1440×900 preserve Guided 224/566/650, Dense 212/516/712 or Folded 60/512/868 and 236px management navigation. Below 1280px use the portrait reference with sheet navigation, 56% panel above an 8px splitter with 40×2 grip, 44% Coordinator below, 2px accent edge and 736px measure. At 2560×1440 preserve 270/800/1490, 704px composer, +1px type and ≥60% pure black. Composer radius is 10px desktop and 16px portrait. Never squeeze a desktop screenshot into a phone frame. Phone illustrations use the separate native 390×844 references.

## Files and data flow

All paths below are relative to `apps/landing/`. Implement after review. First agree on the static content, release records and scenario types. Then build each feature independently against these records.

| Owner | Boundary |
| --- | --- |
| `package.json`, `vite.config.ts`, `index.html`, `src/prerender.tsx` | Vite scripts for dev, typecheck, tests, build and static rendering. Emit one index with the initial React tree, local assets and no private URLs. |
| `src/main.tsx`, `src/App.tsx`, `src/content/en.ts` | Hydration, landmark order, link targets, translatable strings and a shared example state owner. Keep prose, units and plural forms outside logic. |
| `src/tokens.css`, `src/layout.css`, `src/Brand.tsx` | Semantic CSS variables with the exact values above. Own grid, focus, motion and canonical SVG rendering. |
| `src/demo/atlas.ts`, `src/demo/scenario.ts`, `src/demo/pages.ts` | Immutable public example records, finite transitions and local opaque cursors. Export `ExampleState`, `ExampleAction` and a pure transition function. Reset returns initial IDs, pins, filters, expanded groups, selection and step. |
| `src/tree/AgentTree.tsx`, `src/tree/layout.ts`, `src/tree/Outline.tsx` | Coordinate layout, SVG connectors, native HTML node buttons, keyboard-accessible Outline and details below the canvas. |
| `src/matrix/CapabilityMatrix.tsx`, `src/matrix/CapabilityDetail.tsx` | Semantic comparison table with sticky harness names and selected cell explanation in document flow. |
| `src/routing/RoutingStory.tsx`, `src/routing/ChainEditor.tsx`, `src/routing/Recovery.tsx` | Operator-controlled account, outage and failback example. Only edit a local draft. No timers, provider calls or durable preferences. |
| `src/Architecture.tsx`, `src/Downloads.tsx`, `src/releases.ts` | Sovereign route diagram, publication data validation, platform links and CLI copy states. |

Store only authored, public sample data. Give each `ExampleAgent` an ID, parent ID, role, title, state, optional overlay, route ID, blocking request ID and folded count as applicable. `CapabilityRow` contains a harness key, label, connection label and exactly nine keyed support records with reasons. `ExampleState` holds selected ID, open branch IDs, current route, draft and applied policy, scenario step, paused lead IDs, matrix filter and selected cell. Use deterministic authored transitions for supported choices. Scope local demo changes to the tab in memory. No live policy engine, telemetry stream, upload, remote search or credential fields.

Use cursor-paginated windows for expandable example collections, including folded milestones, deck contents, route history and matrix rows. `page(query, cursor)` returns items, next cursor and has-more for a stable query. **Show more** advances once and disappears at the end. Keep a bounded virtual list, stable focus by ID and one adjacent page where needed. Keep active rows mounted, expose total and position to assistive technology and offer explicit page navigation. Changing filters resets the corresponding cursor. Refolding or Back restores the originating item. Never represent a sample subset as a live service count.

## The walkthrough

### 1. Follow the left-to-right Agent Tree

Use a 480px-high black viewport on wide screens and 360px on phones. Paint 20px-pitch `#0D0D0F` dots within the canvas only. Use neutral cubic Bézier links with horizontal tangents from each right-center port to the next left-center port. Set both control x coordinates to the midpoint. A brighter `path` traces selected ancestry. Use four depth columns of 156×100px r8 L2 cards at 178px pitch for the dense example. Provide Fit and zoom controls. Cull outside the visible rect plus 50% margin on each side. At ≥0.75 show full cards, at 0.45–<0.75 retain role and blocking signal, below 0.45 use semantic blocks with distinct glyphs. Keep the selected title and description readable below the graph at all zooms.

Start with eight visible agents from the 126-agent Atlas example. Coordinator leads to Location stream, Client and PR watch. Location stream leads to Events and then Replay tests. Client leads to Map view and then Route replay. Select Map view to reveal its account pin, machine and current work. Open Location stream to read the courier refresh question. Expand the `+118 folded` deck through cursor pages. Show blockers and evidence links while completed milestones remain folded. Refold restores the selection. Arrow keys traverse relatives, Enter opens detail, Escape returns. Mirror all choices in Outline. Support touch selection and explicit pan without trapping page scroll. No action claims to change a real agent.

### 2. Compare capabilities

Keep the nine capability columns in `harness.rs` `CAPABILITY_KEYS` order — the eight core columns Tools, MCP, Images, Plan, Resume, Subagents, Effort, Cost plus the 9th `Low memory` (`low_memory`) residency column ([07](07-agent-tooling-and-mcp.md#multiplexed-harness-pool-and-fenced-lru-ram-watermark-hibernation)). Pair `● / ◐ / —` with accessible supported, partial and unavailable labels. Unknown has its own explanation and refresh. The sample has 17 rows (7 connected, 9 available, 1 disabled). Local /v1 illustrates `● ● ◐ ◐ ◐ ● — ◐ ●` (`low_memory = ●`; Claude `low_memory = —`). Label the entire matrix **Example capabilities**. A sticky harness label is the row header outside the nine capability columns. Use a ≤108px desktop header stack for search, connection filters and legend. Keep one 48px row per harness with a 44px cell target. Filter and Show more without losing the selected ID. Place cell explanations below the table so no capability is obscured. On phones show a searchable harness list opening nine labeled fields, plus an accessible scrollable table view for comparison.

Include Claude, Antigravity, OpenCode, Codex, Custom ACP and Local /v1. Explain that live capabilities depend on adapter discovery, model, account, host policy and turn. Local models require discovery and handshake, Custom ACP requires permission review. The website never initiates either. Clear filters restores the original rows.

### 3. Sticky cache-affinity, multi-tier fallback and automatic failback

Provide a compact **Routing & Accounts** example with Account pools and Roles & guidelines tabs. In the first scene select a Codex agent. In the chain scene select a separate role whose preferred route is Claude. Keep their pins independent. Use explicit Next, Previous and Reset controls with a short explanation of each change. Save example updates in-memory state only.

**Routing & Accounts → Account pools** displays Tier 1 sticky cache-affinity. Show thread, account, pin generation, headroom, five-hour and weekly reset windows, sample age and rollover history. A healthy assignment stays pinned through turns and retries. A burst 429 retains the pin and shows retry time. Confirmed macro exhaustion or a configured sustained outage can roll once to an eligible same-harness account at a reconciled boundary. Show the 10:42 Codex Studio → North marker and reason. Keep past costs with the original account. Label unknown telemetry, never promise a cache hit.

**Routing & Accounts → Roles & guidelines** edits the scoped, revisioned `FallbackPolicy`. Show the winning source and revision. Use the first complete policy in mission override → role → harness pool order. Edits apply to new assignments unless a safe update is explicitly authorized. Tier 2 is an ordered, cursor-paged `FallbackChain` across models and harnesses. Each `FallbackEntry` selects harness, model, effort and eligible pool. Start the example with Claude Opus [Team] → Codex GPT-5 [North] → Antigravity Neon [Main] → **Local /v1 (vLLM · Studio)** · `Qwen4-35B-A3B` [Studio GPU]. Provide Add, Replace, Move up/down, Remove, Cancel and Save. Reject duplicate or missing routes, empty required chains and invalid thresholds. A revision conflict retains edits and offers reload and comparison.

Configure `on_macro_quota`, `on_provider_outage_after_secs` (positive seconds), `on_model_error` and `on_offline_use_local`. Show eligibility, skipped reasons and the first safe continuation. A missing duration disables outage switching. Entry overrides replace the trigger set. Exhaust Tier 1 before using the chain for quota or sustained outage. Model rejection before execution and confirmed offline launches may select eligible new work only. A configured offline route requires a reachable local endpoint. Local capacity shows slots and prefix-cache age. Full slots mean Queued. No eligible route shows Queued with reason and next known reset. Keep unresolved side effects held for reconciliation.

**Automatic failback** exposes `FailbackPolicy` beside the chain. `NewAgentsImmediately` (default) returns new launches to primary on recovery while preserving existing pins. `NextTurn` switches eligible work at the next safe turn boundary. `Manual` requires an explicit switch. Show current route, preferred route and effective timing before confirmation. Never interrupt an in-flight turn to fail back.

Let the visitor step through Healthy → Probe failing → Threshold reached → Alternate route → Primary healthy. Show the configured seconds, old pin, new pin, affected agent and reason for each transition. When the threshold is disabled, keep the original pin on outage and explain the disabled trigger. A separate Offline example exercises only the opted-in local route. Present failback choices as labeled radio controls. Next turn advances the example to a safe boundary. Switch now confirms Manual. Show unchanged siblings and their original costs alongside the transitioned route.

Display `Reconnecting · attempt N` and `Probe failing · last ok Xs ago` from the service overlay. Preserve the session and pin during transient failures. A provider outage honors retry hints and the configured threshold. No `[failed]` cascade, hand-up, new owner request or consumed wave wake. Completed siblings, queue order and armed barriers survive. Stop and Pause Tree remain discoverable. On recovery reconcile outstanding receipts and missed events before enabling unsafe actions. Eligible interrupted work resumes automatically. For paused leads show one non-focus-stealing **Connection restored · N leads paused — [Resume all]** banner. Submit once for the named paused set, show partial receipts and retain unresolved leads. Never auto-resume a user pause. Here these are simulated observations and local button effects. Model a paused recovery separately from primary route health. The example cannot submit a command to a real host.

### 4. Explain the sovereign path

Label the section **Your machines run the work**. Draw the native macOS/Linux desktop and iOS/Android phones connecting to the operator’s own Akort daemon, then to selected harnesses, worktrees and a local GPU. Label direct LAN, Tailscale, SSH and optional self-hosted relay as alternative paths. Put the durable mission record and provider profiles on the owning host. Show mobile offline drafts and outbox on the device. Include an equivalent ordered text description. State that Akort requires no hosted account, Clerk or managed cloud relay. Explain separately that choosing a hosted model sends work to that provider. Never imply that all model traffic stays on device.

### 5. Get Akort

Render native macOS, Linux, iOS and Android choices together, each with platform name, release status, architecture or store as applicable and a descriptive link. Keep manual choice available on every device. Use the release owner's published artifact or store URL and version. Provide checksum links for direct binaries when supplied. Never infer a store ID, download URL or package manager command.

`src/releases.ts` validates a release entry per platform with `platform`, `status`, `version`, `architecture` where applicable, `url` and optional `checksumUrl`. A separate CLI record carries the approved `installCommand`, target and version. Published entries require working HTTPS destinations. Reject invalid publication data at build time. Until a release is available show an explicit availability label and no dead link. A production launch advertising four downloads requires four verified destinations.

Display the CLI install snippet as selectable mono text with the approved install line first, then **`$ akort`** as the launch line. Exclude the shell prompt from copied text. Separate Copy install and Copy launch buttons. If no installer is published, identify `$ akort` as the launch command for an installed CLI and label installation pending. Announce copy success only after clipboard acknowledgment. On denial keep the text selected for manual copy. Never execute the command in the browser.

## Acceptance after review

From `apps/landing`, define and run `npm run typecheck`, `npm run test`, `npm run build` and `npm run test:e2e` against the built site. Keep checks scoped to this app.

- `src/demo/scenario.test.ts` covers all seven states plus overlay, stable counts, macro versus burst limits, one rollover, opt-in offline local, all failback policies, paused recovery, reset and no duplicate outcome.
- `src/demo/pages.test.ts` and `src/tree/layout.test.ts` assert 8 + 118 = 126, opaque cursor exhaustion, refold, no duplicate IDs, edge endpoints, zoom thresholds and keyboard path parity.
- `src/releases.test.ts` checks the four platform entries, unavailable releases, invalid URLs, missing install data and prompt-free copying. Publication checks validate real destinations separately from deterministic fixture tests.
- `tests/landing.spec.ts` covers 390×844, 768×1024, 1080×1920, 1440×900 and 2560×1440. Verify pure black background and exact token values, both ink halves and the brass pin, one filled CTA, no page overflow, nine capability columns, clear and Back, focus restoration, touch, reduced motion, 200% zoom, RTL and keyboard-only completion. Check static content with scripts disabled and no missing assets.
- Record network activity through a full example. Require zero calls to a daemon, account service, hosted relay or tracking endpoint. No continuous redraws while idle. Navigating to a published release is explicit. Confirm the same scenario and terminology against desktop and phone before release.
