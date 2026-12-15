import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { CoordinationApiError, HttpCoordinationApi } from "./client";
import { MockCoordinationApi } from "./mock";
import type { RevocationEnvelope } from "./types";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.location.hash = "";
  try {
    localStorage.clear();
  } catch {
    // storage unavailable
  }
});

interface Call {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: string | undefined;
}

function recordingFetch(respond: (call: Call) => Response) {
  const calls: Call[] = [];
  const impl: typeof fetch = async (input, init) => {
    const call: Call = {
      url: String(input),
      method: init?.method ?? "GET",
      headers: (init?.headers ?? {}) as Record<string, string>,
      body: init?.body as string | undefined,
    };
    calls.push(call);
    return respond(call);
  };
  return { calls, impl };
}

const HANDLE = "AbCdEfGhIjKlMnOpQrStUv";

const OVERVIEW_BODY = {
  version: "0.1.0",
  uptime_secs: 1,
  zero_knowledge: true,
  wake_policy: "typed",
  counters: {
    rendezvous_created: 0,
    rendezvous_consumed: 0,
    rendezvous_pending: 0,
    lockouts: 0,
    tunnel_frames: 0,
    tunnel_bytes: 0,
    wakeups: 0,
    revocations: 0,
  },
  connected_nodes: 0,
};

// A body that passes the client's response validator for each route.
function fixtureFor(path: string): unknown {
  if (path === "/v1/admin/overview") return OVERVIEW_BODY;
  if (path === "/v1/admin/environments") return { environments: [] };
  if (path === "/v1/admin/wake-policy") return { wake_policy: "generic" };
  if (path === "/v1/revocations") return { accepted: true };
  return { revocations: [] };
}

const ENVELOPE: RevocationEnvelope = {
  environment_id: "env-1",
  device_id: "dev-1",
  operator_pub_b64: "pub",
  issued_at_ms: 10,
  nonce_b64: "nonce",
  signature_b64: "sig",
};

describe("HttpCoordinationApi requests", () => {
  it("sends bearer only on /v1/admin/*", async () => {
    const { calls, impl } = recordingFetch(({ url }) => Response.json(fixtureFor(new URL(url).pathname)));
    const api = new HttpCoordinationApi("https://coord.test", "secret", { fetch: impl });
    await api.getOverview();
    await api.getEnvironments();
    await api.setWakePolicy("generic");
    await api.postRevocation(ENVELOPE);
    await api.listRevocations("env-1");
    for (const call of calls) {
      const path = new URL(call.url).pathname;
      if (path.startsWith("/v1/admin/")) expect(call.headers.Authorization).toBe("Bearer secret");
      else expect(Object.keys(call.headers).map((k) => k.toLowerCase())).not.toContain("authorization");
    }
    expect(calls.map((c) => `${c.method} ${new URL(c.url).pathname}`)).toEqual([
      "GET /v1/admin/overview",
      "GET /v1/admin/environments",
      "PUT /v1/admin/wake-policy",
      "POST /v1/revocations",
      "GET /v1/revocations/env-1",
    ]);
  });

  it("sends exact bodies", async () => {
    const { calls, impl } = recordingFetch(({ url }) => Response.json(fixtureFor(new URL(url).pathname)));
    const api = new HttpCoordinationApi("https://coord.test", "t", { fetch: impl });
    await api.setWakePolicy("typed");
    await api.postRevocation(ENVELOPE);
    expect(calls[0]!.body).toBe('{"mode":"typed"}');
    expect(calls[0]!.headers["Content-Type"]).toBe("application/json");
    const revocationBody = JSON.parse(calls[1]!.body!) as Record<string, unknown>;
    expect(Object.keys(revocationBody).sort()).toEqual([
      "device_id",
      "environment_id",
      "issued_at_ms",
      "nonce_b64",
      "operator_pub_b64",
      "signature_b64",
    ]);
  });

  it("sends no body on GET and encodes the since_ms query", async () => {
    const { calls, impl } = recordingFetch(() => Response.json({ revocations: [] }));
    const api = new HttpCoordinationApi("https://coord.test", "t", { fetch: impl });
    await api.listRevocations("env/1", 0);
    expect(calls[0]!.url).toBe("https://coord.test/v1/revocations/env%2F1?since_ms=0");
    expect(calls[0]!.body).toBeUndefined();
  });

  it("filters revocations by signer in the query", async () => {
    const { calls, impl } = recordingFetch(() => Response.json({ revocations: [] }));
    const api = new HttpCoordinationApi("https://coord.test", "t", { fetch: impl });
    await api.listRevocations("env-1", undefined, "pub+/=");
    await api.listRevocations("env-1", 5, "k");
    expect(calls[0]!.url).toBe("https://coord.test/v1/revocations/env-1?operator_pub_b64=pub%2B%2F%3D");
    expect(calls[1]!.url).toBe("https://coord.test/v1/revocations/env-1?since_ms=5&operator_pub_b64=k");
  });

  it("maps errors including Retry-After", async () => {
    const responses = [
      new Response(JSON.stringify({ error: "rate_limited" }), { status: 429, headers: { "Retry-After": "12" } }),
      new Response("<html>bad gateway</html>", { status: 502 }),
      new Response(JSON.stringify({ error: "replay" }), { status: 409, headers: { "Retry-After": "abc" } }),
    ];
    const { impl } = recordingFetch(() => responses.shift()!);
    const api = new HttpCoordinationApi("https://coord.test", "t", { fetch: impl });
    await expect(api.postRevocation(ENVELOPE)).rejects.toMatchObject({ code: "rate_limited", status: 429, retryAfterSecs: 12 });
    await expect(api.postRevocation(ENVELOPE)).rejects.toMatchObject({ code: "http_502", status: 502, retryAfterSecs: null });
    await expect(api.postRevocation(ENVELOPE)).rejects.toMatchObject({ code: "replay", status: 409, retryAfterSecs: null });
  });

  it("maps fetch failures to network_error", async () => {
    const api = new HttpCoordinationApi("https://coord.test", "t", {
      fetch: async () => {
        throw new TypeError("offline");
      },
    });
    const error: unknown = await api.getOverview().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(CoordinationApiError);
    expect(error).toMatchObject({ code: "network_error", status: 0 });
  });

  it("rejects non-http coordination urls", () => {
    expect(() => new HttpCoordinationApi("ftp://x", "t")).toThrow(TypeError);
  });
});

const NAV_DESTINATIONS = [
  { link: "Overview", heading: "Overview" },
  { link: "Environments & Tunnels", heading: "Environments & Tunnels" },
  { link: "Pairing Rendezvous", heading: "Pairing Rendezvous" },
  { link: "Wake Privacy", heading: "Wake Privacy" },
  { link: "Self-Host", heading: "Self-Host" },
] as const;

describe("rendezvous is never contacted", () => {
  it("visits every view through the nav, pairs a handle, and never touches /v1/rendezvous", async () => {
    const urls: string[] = [];
    const fetchSpy = vi.fn(async (input: RequestInfo | URL) => {
      urls.push(String(input));
      return Response.json({ error: "unauthorized" }, { status: 401 });
    });
    const sockets: string[] = [];
    class FakeSocket {
      onmessage: ((e: { data: string }) => void) | null = null;
      onerror: (() => void) | null = null;
      onclose: (() => void) | null = null;
      constructor(url: string) {
        sockets.push(url);
        queueMicrotask(() => this.onmessage?.({ data: JSON.stringify({ type: "challenge", nonce_b64: "n" }) }));
      }
      close() {}
    }
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("WebSocket", FakeSocket);
    const mockProto = vi.spyOn(MockCoordinationApi.prototype, "getOverview");

    render(<App />);
    fireEvent.change(screen.getByLabelText("coordination_url"), { target: { value: "https://coord.test" } });
    fireEvent.change(screen.getByLabelText(/Admin token/), { target: { value: "tok" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    expect(screen.getByText("Live")).toBeTruthy();

    mockProto.mockClear();
    const nav = within(screen.getByRole("navigation", { name: "Coordination portal" }));
    for (const { link, heading } of NAV_DESTINATIONS) {
      fireEvent.click(nav.getByRole("link", { name: link }));
      await screen.findByRole("heading", { level: 1, name: heading });
      expect(nav.getByRole("link", { name: link }).getAttribute("aria-current")).toBe("page");

      if (heading === "Pairing Rendezvous") {
        const fetchesBefore = fetchSpy.mock.calls.length;
        const socketsBefore = sockets.length;
        fireEvent.change(screen.getByRole("textbox", { name: /^Handle/ }), { target: { value: HANDLE } });
        await screen.findByRole("heading", { name: "Offer details" });
        expect(fetchSpy.mock.calls.length).toBe(fetchesBefore);
        expect(sockets.length).toBe(socketsBefore);
      }
    }

    fireEvent.click(nav.getByRole("link", { name: "Overview" }));
    const probe = await screen.findByRole("button", { name: "Probe tunnel" });
    fireEvent.click(probe);
    await screen.findByText("reachable");

    expect(urls.length).toBeGreaterThan(0);
    expect(urls.every((u) => u.startsWith("https://coord.test/v1/admin/"))).toBe(true);
    expect(fetchSpy.mock.calls.every(([input]) => !String(input).includes("/v1/rendezvous"))).toBe(true);
    expect([...urls, ...sockets].some((u) => u.includes("/v1/rendezvous"))).toBe(false);
    expect(sockets).toEqual(["wss://coord.test/v1/tunnel"]);
    expect(mockProto).not.toHaveBeenCalled();
  });
});

describe("mock determinism", () => {
  it("two instances produce deep-equal fixtures", async () => {
    const a = new MockCoordinationApi();
    const b = new MockCoordinationApi();
    expect(await a.getOverview()).toEqual(await b.getOverview());
    expect(await a.getEnvironments()).toEqual(await b.getEnvironments());
    expect(await a.probeTunnel()).toEqual(await b.probeTunnel());
    expect(await a.listRevocations("env-workstation")).toEqual(await b.listRevocations("env-workstation"));
  });

  it("keys replay by (environment, operator, nonce)", async () => {
    const api = new MockCoordinationApi();
    const base = { ...ENVELOPE, environment_id: "env-workstation" };
    await api.postRevocation(base);
    await expect(api.postRevocation(base)).rejects.toMatchObject({ code: "replay", status: 409 });
    await expect(api.postRevocation({ ...base, operator_pub_b64: "other-operator" })).resolves.toEqual({ accepted: true });
    await expect(api.postRevocation({ ...base, environment_id: "env-laptop" })).resolves.toEqual({ accepted: true });
    expect((await api.listRevocations("env-workstation")).revocations).toHaveLength(2);
    expect((await api.listRevocations("env-workstation", 0, "other-operator")).revocations).toHaveLength(1);
  });

  it("instances do not share mutable state", async () => {
    const a = new MockCoordinationApi();
    const b = new MockCoordinationApi();
    await a.setWakePolicy("generic");
    await a.postRevocation({ ...ENVELOPE, environment_id: "env-workstation" });
    expect((await b.getOverview()).wake_policy).toBe("typed");
    expect((await b.listRevocations("env-workstation")).revocations).toEqual([]);
    const first = await b.getEnvironments();
    first.environments[0]!.nodes[0]!.sessions[0]!.path = "direct";
    expect(await b.getEnvironments()).toEqual(await new MockCoordinationApi().getEnvironments());
  });
});
