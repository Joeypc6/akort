import { act, cleanup, render, screen } from "@testing-library/react";
import { createElement as h, Fragment, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CoordinationApiError, HttpCoordinationApi } from "./client";
import { MockCoordinationApi } from "./mock";
import { checkCoordinationUrl, normalizeCoordinationUrl } from "./connection";
import { CoordinationProvider, useCoordination, type CoordinationContextValue } from "./context";
import { base64UrlDecode, importOperatorSeed, revocationCanonicalString } from "./signing";
import type { RevocationEnvelope } from "./types";
import { useResource } from "./useResource";

const SEED_HEX = "00".repeat(31) + "07";

function memoryStorage(): Storage {
  const items = new Map<string, string>();
  return {
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
    getItem: (key) => items.get(key) ?? null,
    key: (index) => [...items.keys()][index] ?? null,
    removeItem: (key) => void items.delete(key),
    setItem: (key, value) => void items.set(key, String(value)),
  };
}

beforeEach(() => {
  vi.stubGlobal("localStorage", memoryStorage());
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("signing", () => {
  it("signs the contract canonical string with a verifiable Ed25519 signature", async () => {
    const signer = await importOperatorSeed(SEED_HEX);
    const envelope = await signer.signRevocation({ environment_id: "env-1", device_id: "dev-1", issued_at_ms: 1234 });
    const canonical = revocationCanonicalString("env-1", "dev-1", 1234, envelope.nonce_b64);
    expect(canonical).toBe(`akort-revocation-v1\nenv-1\ndev-1\n1234\n${envelope.nonce_b64}`);
    const publicKey = await crypto.subtle.importKey(
      "raw",
      base64UrlDecode(envelope.operator_pub_b64),
      { name: "Ed25519" },
      false,
      ["verify"],
    );
    const ok = await crypto.subtle.verify(
      { name: "Ed25519" },
      publicKey,
      base64UrlDecode(envelope.signature_b64),
      new TextEncoder().encode(canonical),
    );
    expect(ok).toBe(true);
    expect(Object.keys(envelope).sort()).toEqual(
      ["device_id", "environment_id", "issued_at_ms", "nonce_b64", "operator_pub_b64", "signature_b64"],
    );
  });

  it("rejects seeds that are not 32 bytes", async () => {
    await expect(importOperatorSeed("abcd")).rejects.toThrow();
  });
});

describe("coordination url validation", () => {
  it("accepts https and loopback http, normalizing the trailing slash", () => {
    expect(checkCoordinationUrl("")).toBeNull();
    expect(normalizeCoordinationUrl("")).toBeNull();
    expect(normalizeCoordinationUrl(" https://coord.example.com/ ")).toBe("https://coord.example.com");
    expect(normalizeCoordinationUrl("https://coord.example.com/base//")).toBe("https://coord.example.com/base");
    for (const ok of ["http://localhost:8080", "http://127.0.0.1:8080/", "http://[::1]:8080"]) {
      expect(checkCoordinationUrl(ok)).toBeNull();
    }
  });

  it("rejects non-https remotes, credentials, query and fragment", () => {
    for (const bad of [
      "nonsense",
      "ftp://coord.example.com",
      "ws://coord.example.com",
      "http://coord.example.com",
      "http://localhost.evil.com",
      "https://user:pass@coord.example.com",
      "https://user@coord.example.com",
      "https://coord.example.com/?token=x",
      "https://coord.example.com/?",
      "https://coord.example.com/#frag",
    ]) {
      expect(checkCoordinationUrl(bad), bad).not.toBeNull();
      expect(normalizeCoordinationUrl(bad), bad).toBeNull();
    }
  });
});

const ENVELOPE: RevocationEnvelope = {
  environment_id: "env-1",
  device_id: "dev-1",
  operator_pub_b64: "pub",
  issued_at_ms: 10,
  nonce_b64: "nonce",
  signature_b64: "sig",
};

describe("HttpCoordinationApi", () => {
  it("sends the bearer token on admin routes only and maps error bodies", async () => {
    const calls: { url: string; auth: string | undefined }[] = [];
    const fetchStub: typeof fetch = async (input, init) => {
      const headers = init?.headers as Record<string, string>;
      calls.push({ url: String(input), auth: headers.Authorization });
      if (String(input).includes("/v1/revocations/")) return Response.json({ revocations: [] });
      return Response.json({ error: "unauthorized" }, { status: 401 });
    };
    const api = new HttpCoordinationApi("https://coord.test/", "tok", { fetch: fetchStub });
    await expect(api.getOverview()).rejects.toMatchObject({ code: "unauthorized", status: 401 });
    await api.listRevocations("env-1", 5);
    expect(calls[0]).toEqual({ url: "https://coord.test/v1/admin/overview", auth: "Bearer tok" });
    expect(calls[1]).toEqual({ url: "https://coord.test/v1/revocations/env-1?since_ms=5", auth: undefined });
  });

  it("refuses admin calls without a token and exposes no rendezvous method", async () => {
    const api = new HttpCoordinationApi("https://coord.test", "");
    await expect(api.getEnvironments()).rejects.toBeInstanceOf(CoordinationApiError);
    expect(Object.getOwnPropertyNames(Object.getPrototypeOf(api)).some((name) => /rendezvous/i.test(name))).toBe(false);
  });

  it("filters revocations by an url-encoded operator key", async () => {
    const urls: string[] = [];
    const api = new HttpCoordinationApi("https://coord.test", "", {
      fetch: async (input) => {
        urls.push(String(input));
        return Response.json({ revocations: [] });
      },
    });
    await api.listRevocations("env-1", 5, "a+b/c=");
    await api.listRevocations("env-1", undefined, "k");
    await api.listRevocations("env-1");
    expect(urls).toEqual([
      "https://coord.test/v1/revocations/env-1?since_ms=5&operator_pub_b64=a%2Bb%2Fc%3D",
      "https://coord.test/v1/revocations/env-1?operator_pub_b64=k",
      "https://coord.test/v1/revocations/env-1",
    ]);

    const mock = new MockCoordinationApi();
    await mock.postRevocation({ ...ENVELOPE, operator_pub_b64: "op-a", nonce_b64: "n1" });
    await mock.postRevocation({ ...ENVELOPE, operator_pub_b64: "op-b", nonce_b64: "n2" });
    expect((await mock.listRevocations("env-1", 0, "op-b")).revocations.map((e) => e.nonce_b64)).toEqual(["n2"]);
    expect((await mock.listRevocations("env-1")).revocations).toHaveLength(2);
  });

  it("refuses to build a client for a URL the validator rejects", () => {
    expect(() => new HttpCoordinationApi("http://coord.example.com", "t")).toThrow(TypeError);
    expect(() => new HttpCoordinationApi("https://u:p@coord.example.com", "t")).toThrow(TypeError);
  });

  it("posts exactly the six contract fields", async () => {
    let body = "";
    const api = new HttpCoordinationApi("https://coord.test", "", {
      fetch: async (_input, init) => {
        body = String(init?.body);
        return Response.json({ accepted: true }, { status: 202 });
      },
    });
    const withExtras = { ...ENVELOPE, admin_token: "leak", extra: 1 } as RevocationEnvelope;
    await expect(api.postRevocation(withExtras)).resolves.toEqual({ accepted: true });
    expect(JSON.parse(body)).toEqual(ENVELOPE);
  });

  it("rejects 2xx bodies that do not match the contract shape", async () => {
    const bodies: unknown[] = [
      { wake_policy: "typed" },
      { environments: [{ environment_id: "e", privacy_mode: "typed", push_registrations: 0, revocations: 0 }] },
      { wake_policy: "loud" },
      { accepted: "yes" },
      { revocations: [{ ...ENVELOPE, issued_at_ms: "10" }] },
    ];
    const api = new HttpCoordinationApi("https://coord.test", "t", {
      fetch: async () => Response.json(bodies.shift()),
    });
    const calls = [
      () => api.getOverview(),
      () => api.getEnvironments(),
      () => api.setWakePolicy("typed"),
      () => api.postRevocation(ENVELOPE),
      () => api.listRevocations("env-1"),
    ];
    for (const call of calls) {
      await expect(call()).rejects.toMatchObject({ code: "invalid_response", status: 200 });
    }
    const notJson = new HttpCoordinationApi("https://coord.test", "t", { fetch: async () => new Response("<html>") });
    await expect(notJson.getOverview()).rejects.toMatchObject({ code: "invalid_response" });
  });
});

class ScriptedSocket {
  static instances: ScriptedSocket[] = [];
  onmessage: ((e: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  closed = false;
  constructor(readonly url: string) {
    ScriptedSocket.instances.push(this);
  }
  close() {
    this.closed = true;
  }
}

function probeApi() {
  ScriptedSocket.instances = [];
  const api = new HttpCoordinationApi("https://coord.test", "t", {
    webSocket: ScriptedSocket as unknown as typeof WebSocket,
    probeTimeoutMs: 60_000,
  });
  const socket = () => ScriptedSocket.instances.at(-1)!;
  return { api, socket };
}

describe("probeTunnel", () => {
  it("is reachable only on a challenge frame with a valid nonce", async () => {
    const { api, socket } = probeApi();
    const ok = api.probeTunnel();
    socket().onmessage?.({ data: JSON.stringify({ type: "challenge", nonce_b64: "AbC-_1==" }) });
    await expect(ok).resolves.toMatchObject({ reachable: true, error: null });
    expect(socket().url).toBe("wss://coord.test/v1/tunnel");
    expect(socket().closed).toBe(true);

    for (const frame of [{ type: "challenge" }, { type: "challenge", nonce_b64: 7 }, { type: "challenge", nonce_b64: "" }]) {
      const probe = api.probeTunnel();
      socket().onmessage?.({ data: JSON.stringify(frame) });
      await expect(probe).resolves.toEqual({ reachable: false, latency_ms: null, error: "unexpected_frame" });
    }
  });

  it("ignores events after it settles", async () => {
    const { api, socket } = probeApi();
    const probe = api.probeTunnel();
    const scripted = socket();
    const onmessage = scripted.onmessage;
    scripted.onclose?.();
    onmessage?.({ data: JSON.stringify({ type: "challenge", nonce_b64: "n" }) });
    await expect(probe).resolves.toEqual({ reachable: false, latency_ms: null, error: "closed_before_challenge" });
    expect(scripted.onmessage).toBeNull();
  });

  it("rejects and closes the socket when aborted", async () => {
    const { api, socket } = probeApi();
    const controller = new AbortController();
    const probe = api.probeTunnel(controller.signal);
    controller.abort();
    await expect(probe).rejects.toMatchObject({ name: "AbortError" });
    expect(socket().closed).toBe(true);
    await expect(api.probeTunnel(controller.signal)).rejects.toMatchObject({ name: "AbortError" });
  });
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

describe("CoordinationProvider", () => {
  function renderProvider(child: () => ReactNode = () => null, props: { initialUrl?: string } = { initialUrl: "" }) {
    let ctx!: CoordinationContextValue;
    function Capture() {
      ctx = useCoordination();
      return h(Fragment, null, child());
    }
    render(h(CoordinationProvider, { forceMock: false, ...props, children: h(Capture) }));
    return () => ctx;
  }

  it("commits url and token atomically and never carries a token to a new url", () => {
    const ctx = renderProvider();
    expect(ctx().connection).toMatchObject({ id: 0, mode: "mock", coordinationUrl: "", adminToken: "" });

    act(() => void expect(ctx().applyConnection("https://a.example.com/", "tok-a")).toBeNull());
    expect(ctx().connection).toMatchObject({ id: 1, mode: "live", coordinationUrl: "https://a.example.com", adminToken: "tok-a" });
    expect(localStorage.getItem("akort.coordination_url")).toBe("https://a.example.com");

    act(() => void ctx().applyConnection("https://b.example.com"));
    expect(ctx().connection).toMatchObject({ id: 2, coordinationUrl: "https://b.example.com", adminToken: "" });

    let error: string | null = null;
    act(() => {
      error = ctx().applyConnection("https://u:p@c.example.com", "tok-c");
    });
    expect(error).not.toBeNull();
    expect(ctx().connection).toMatchObject({ id: 2, coordinationUrl: "https://b.example.com" });
    expect(localStorage.getItem("akort.coordination_url")).toBe("https://b.example.com");
  });

  it("drops a stored url that no longer validates", () => {
    localStorage.setItem("akort.coordination_url", "http://coord.example.com");
    const ctx = renderProvider(undefined, {});
    expect(ctx().connection.mode).toBe("mock");
    expect(localStorage.getItem("akort.coordination_url")).toBeNull();
  });

  it("useResource resets on connection change and ignores the superseded response", async () => {
    const pending = new Map<string, ReturnType<typeof deferred<string>>>();
    function Loaded() {
      const { connection } = useCoordination();
      const resource = useResource(() => {
        const d = deferred<string>();
        pending.set(connection.coordinationUrl, d);
        return d.promise;
      });
      return h("output", { "data-testid": "r" }, `${resource.connectionId}:${resource.loading}:${resource.data ?? "-"}`);
    }
    const ctx = renderProvider(() => h(Loaded));
    const text = () => screen.getByTestId("r").textContent;

    act(() => void ctx().applyConnection("https://a.example.com", "a"));
    await act(async () => pending.get("https://a.example.com")!.resolve("from-a"));
    expect(text()).toBe("1:false:from-a");

    act(() => void ctx().applyConnection("https://b.example.com", "b"));
    expect(text()).toBe("2:true:-");
    await act(async () => pending.get("https://a.example.com")!.resolve("late-a"));
    expect(text()).toBe("2:true:-");
    await act(async () => pending.get("https://b.example.com")!.resolve("from-b"));
    expect(text()).toBe("2:false:from-b");
  });
});
