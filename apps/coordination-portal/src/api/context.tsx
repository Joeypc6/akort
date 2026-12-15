import { createContext, useContext, useMemo, useState, type ReactNode } from "react";
import { HttpCoordinationApi, type CoordinationApi } from "./client";
import { checkCoordinationUrl, normalizeCoordinationUrl } from "./connection";
import { MockCoordinationApi } from "./mock";

export type CoordinationMode = "live" | "mock";

// One committed snapshot: url, token and api always change together and bump `id`.
export interface CoordinationConnection {
  id: number;
  mode: CoordinationMode;
  coordinationUrl: string;
  adminToken: string;
  api: CoordinationApi;
}

export interface CoordinationContextValue {
  connection: CoordinationConnection;
  // Validates and commits; returns the validation error, or null once applied. The token is never carried over.
  applyConnection(coordinationUrl: string, adminToken?: string): string | null;
}

const URL_STORAGE_KEY = "akort.coordination_url";

const CoordinationContext = createContext<CoordinationContextValue | null>(null);

function readStoredUrl(): string {
  try {
    const stored = localStorage.getItem(URL_STORAGE_KEY) ?? "";
    const url = normalizeCoordinationUrl(stored);
    if (url === null && stored !== "") localStorage.removeItem(URL_STORAGE_KEY);
    return url ?? "";
  } catch {
    return "";
  }
}

function writeStoredUrl(url: string): void {
  try {
    if (url === "") localStorage.removeItem(URL_STORAGE_KEY);
    else localStorage.setItem(URL_STORAGE_KEY, url);
  } catch {
    // storage unavailable: the url just is not remembered
  }
}

function buildConnection(
  id: number,
  coordinationUrl: string,
  adminToken: string,
  mockRequested: boolean,
  mockApi: MockCoordinationApi,
): CoordinationConnection {
  const live = !mockRequested && coordinationUrl !== "";
  return {
    id,
    mode: live ? "live" : "mock",
    coordinationUrl,
    adminToken: live ? adminToken : "",
    api: live ? new HttpCoordinationApi(coordinationUrl, adminToken) : mockApi,
  };
}

export interface CoordinationProviderProps {
  children: ReactNode;
  // Test/embedding overrides; default reads `?mock=1` and localStorage.
  forceMock?: boolean;
  initialUrl?: string;
}

export function CoordinationProvider({ children, forceMock, initialUrl }: CoordinationProviderProps) {
  const [mockRequested] = useState(() => forceMock ?? new URLSearchParams(window.location.search).get("mock") === "1");
  const [mockApi] = useState(() => new MockCoordinationApi());
  const [connection, setConnection] = useState(() => {
    const url = initialUrl === undefined ? readStoredUrl() : (normalizeCoordinationUrl(initialUrl) ?? "");
    return buildConnection(0, url, "", mockRequested, mockApi);
  });

  const value = useMemo<CoordinationContextValue>(
    () => ({
      connection,
      applyConnection(rawUrl, adminToken = "") {
        const error = checkCoordinationUrl(rawUrl);
        if (error !== null) return error;
        const url = normalizeCoordinationUrl(rawUrl) ?? "";
        setConnection((prev) => buildConnection(prev.id + 1, url, adminToken, mockRequested, mockApi));
        writeStoredUrl(url);
        return null;
      },
    }),
    [connection, mockRequested, mockApi],
  );

  return <CoordinationContext.Provider value={value}>{children}</CoordinationContext.Provider>;
}

export function useCoordination(): CoordinationContextValue {
  const value = useContext(CoordinationContext);
  if (value === null) throw new Error("useCoordination must be used inside <CoordinationProvider>");
  return value;
}
