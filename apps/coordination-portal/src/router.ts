import { useSyncExternalStore } from "react";

export const ROUTES = [
  { id: "overview", path: "/overview", label: "Overview" },
  { id: "environments", path: "/environments", label: "Environments & Tunnels" },
  { id: "pairing", path: "/pairing", label: "Pairing Rendezvous" },
  { id: "wake-privacy", path: "/wake-privacy", label: "Wake Privacy" },
  { id: "self-host", path: "/self-host", label: "Self-Host" },
] as const;

export type RouteId = (typeof ROUTES)[number]["id"];

export function routeFromHash(hash: string): RouteId {
  const path = hash.replace(/^#/, "");
  return ROUTES.find((route) => route.path === path)?.id ?? "overview";
}

function subscribe(onChange: () => void): () => void {
  window.addEventListener("hashchange", onChange);
  return () => window.removeEventListener("hashchange", onChange);
}

export function useRoute(): RouteId {
  const hash = useSyncExternalStore(subscribe, () => window.location.hash);
  return routeFromHash(hash);
}
