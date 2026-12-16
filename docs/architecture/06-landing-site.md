# 06 · akort.dev

**Review target.** On one public page, a visitor sees the workspace views, reads how Akort plans, routes and governs agents, estimates what delegation saves, and copies the build-from-source commands. Every figure on the page is authored and labeled as illustrative. No account, pairing code or access to a real mission is needed.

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

Keep one document with normal links to `#mission`, `#routing`, `#economics` and `#install`, the section ids in `apps/landing/src/content/shell.ts`. Include a skip link, one h1, heading landmarks, canonical URL `https://akort.dev/`, descriptive metadata and a concise title, “Akort · Write higher-quality software, cheaper and faster”. Render navigation, product explanation, screenshots and install content as static HTML during the Vite build, then hydrate in React. With JavaScript off the page still explains the product and shows the selectable install commands.

| Viewport | Container | Layout |
| --- | --- | --- |
| ≥960px | Container up to 1200px, 32px gutters. | Inline navigation with GitHub and **Get Akort** in the header. 128px section spacing. |
| 640–959px | 24px gutters | Header navigation collapses into the menu disclosure. 96px section spacing. |
| <640px | 16px gutters | Menu disclosure with Back/Escape and an inert page behind it. 64px section spacing. Screenshots use phone crops. Only bounded regions may scroll horizontally. |

**Hero.** Use “Write higher-quality software. Cheaper, and faster” with the supporting line from `src/content/hero.ts`, which names the five harnesses. Place one filled **Get Akort** anchor to `#install` and an unfilled **View on GitHub** link. Keep header links, Copy and the view switcher unfilled. Closing the lightbox returns focus to the screenshot that opened it. The four **Workspace views** are authored screenshots, not a live example.

**Product fidelity.** Use only approved [desktop captures](04-frontend-gpui.md#window-geometry), with no counterfeit OS frame. Phone widths crop the capture to the relevant region instead of squeezing the whole desktop window into a phone frame. Never present a screenshot, an economics figure or a calculator result as a measured production result.

## Files and data flow

All paths below are relative to `apps/landing/`. Implement after review. First agree on the static content, release records and scenario types. Then build each feature independently against these records.

| Owner | Boundary |
| --- | --- |
| `package.json`, `vite.config.ts`, `index.html`, `src/prerender.tsx` | Vite scripts for dev, typecheck, tests, build and static rendering. Emit one index with the initial React tree, local assets and no private URLs. |
| `src/main.tsx`, `src/App.tsx`, `src/content/en.ts` | Hydration, landmark order, link targets, translatable strings and a shared example state owner. Keep prose, units and plural forms outside logic. |
| `src/tokens.css`, `src/styles/primitives.css`, `src/styles/shell.css`, `src/Brand.tsx` | Semantic CSS variables with the exact values above. Own shared primitives, shell layout, focus, motion and canonical SVG rendering. |
| `src/Hero.tsx`, `src/Chapters.tsx`, `src/Bento.tsx`, `src/content/hero.ts`, `src/content/bento.ts`, `src/styles/hero.css`, `src/styles/bento.css` | Hero, Mission and Routing chapters and the bento grid, with their authored copy. |
| `src/ExpandableShot.tsx`, `src/Lightbox.tsx` | Product screenshots that expand into a lightbox. |
| `src/routing/Economics.tsx`, `src/routing/DelegationCalculator.tsx`, `src/routing/delegationMath.ts`, `src/routing/presets.ts`, `src/content/economics.ts`, `src/styles/economics.css` | Economics section and its delegation calculator: pure math, presets and authored copy. |
| `src/Install.tsx`, `src/CopyChip.tsx`, `src/content/install.ts`, `src/styles/install.css` | Build-from-source install steps and their copy states. |

The page holds only authored, public content: copy lives in `src/content/*.ts`, and product views are screenshots served from `public/screenshots/<slug>.webp` with a `.png` fallback. The only interactive state is local to the tab and held in memory: the active hero view, the open lightbox, the mobile menu, the install copy state and the Economics calculator input. Nothing is persisted, and there are no live policy engine, telemetry stream, upload, remote search or credential fields.

The Economics calculator is a pure function, `computeDelegationComparison` in `src/routing/delegationMath.ts`, over a `DelegationInput` (scoped agents, calls per agent, growth per agent, baseline ceiling and routing mode), with four authored presets in `src/routing/presets.ts`. Its output is an illustrative estimate from authored rates, never a live service figure.

## The walkthrough

### 1. Workspace views and the Plan DAG

The hero's **Workspace views** switcher shows four authored screenshots from `public/screenshots/`: Workspace & Tree (`agent-tree`), Plan DAG (`plan`), Live Steer (`inline-chat`) and AI Review Gates (`prs`). The tree is part of the capture, not an interactive component, so the page offers no selectable agents, outline or zoom, and no control claims to change a real agent. Each view has a caption, alt text naming what the capture shows and a phone-width crop. The Mission chapter (`#mission`) pairs the Plan DAG capture with the file-lock explanation and a Conflict annotation. Every screenshot opens in a lightbox from its **Expand** control, and Esc closes it.

### 2. Name the harnesses

The page has no capability matrix. The hero names the five harnesses (Claude Code, Codex, Antigravity (Gemini), OpenCode and Local /v1), and the nine capability columns stay specified in [07](07-agent-tooling-and-mcp.md#multiplexed-harness-pool-and-fenced-lru-ram-watermark-hibernation). The page does not restate them as a table.

### 3. Sticky cache-affinity, multi-tier fallback and automatic failback

The Routing chapter (`#routing`) pairs a role-routing settings screenshot, an Implementer role with a four-step fallback chain and trigger rules, with copy on per-role model chains and account pools, Context Handoff and cross-family review. Quota guardrails with 1-click approval and auto-resume are labeled **Arriving in 1.0**. The page does not simulate pins, rollover, fallback chains or failback; their contract is in [07](07-agent-tooling-and-mcp.md) and Track 4A–4B of [09](09-wave4-runtime-updater-and-integrations.md).

The Economics section (`#economics`) shows authored statistics with a source line, then the delegation calculator described under Files and data flow, with Solo, Team, Platform and Refactor presets. Its result is an illustrative estimate and is labeled as one.

### 4. Your machines, browser and updates

The Everywhere section holds three cards: a connect screenshot (a one-time Tailscale pairing code or a self-hosted sync server), browser control and native design previews, and zero-disruption updates with an authored example status. The last two are labeled **Arriving in 1.0** and describe [Track 4C–4F](09-wave4-runtime-updater-and-integrations.md), not shipped features. The page draws no machine or relay diagram. Copy must not imply that all model traffic stays on device, because choosing a hosted model sends work to that provider.

### 5. Get Akort

Both **Get Akort** buttons, in the header and the hero, link to `#install`. The Install section shows build-from-source commands for Linux (clone, `cargo build --release`, run `akortd`, run `akort-desktop`) as selectable mono lines with their comments, and one **Copy** button that copies every line without the `$` prompt. Success is announced only after the clipboard accepts the text. On denial the lines are selected for manual copy. A note says the 1.0.0 desktop installers are coming soon. The only external destinations are the GitHub repository (AGPL-3.0) and its Releases page in the footer.

The page lists no platform downloads, store IDs or checksums, and the build does no release validation. Never infer a download URL, store ID or package-manager command. The browser never runs the commands.

## Acceptance after review

From `apps/landing`, run `npm run typecheck`, `npm run test` and `npm run build`. Keep checks scoped to this app.

- `src/routing/delegationMath.test.ts`, `src/routing/presets.test.ts` and `src/routing/DelegationCalculator.test.ts` cover the delegation math, the presets and the calculator.
- The build prerenders `src/prerender.tsx` to static HTML. With scripts disabled the page still explains the product, shows its screenshots and offers the install commands, with no missing assets.
- No end-to-end suite exists yet. Until one is added, check 390×844, 768×1024, 1440×900 and 2560×1440 by hand: pure black background and exact token values, both ink halves and the brass pin, one filled CTA, no page overflow, focus return from the lightbox, reduced motion, 200% zoom and keyboard-only completion.
- Record network activity across a full visit. Require zero calls to a daemon, account service, hosted relay or tracking endpoint, and no continuous redraws while idle. Leaving for GitHub is an explicit navigation.
