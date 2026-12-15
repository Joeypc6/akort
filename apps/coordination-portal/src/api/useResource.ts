import { useCallback, useEffect, useState } from "react";
import { useCoordination } from "./context";
import type { CoordinationApi } from "./client";

export interface Resource<T> {
  data: T | null;
  error: Error | null;
  loading: boolean;
  // The connection these results belong to; views key forms and dialogs on it.
  connectionId: number;
  reload(): void;
}

interface Settled<T> {
  connectionId: number;
  revision: number;
  data: T | null;
  error: Error | null;
}

// Loads once per connection and on reload(); never polls. Results from a superseded connection or request are dropped.
export function useResource<T>(load: (api: CoordinationApi) => Promise<T>): Resource<T> {
  const { connection } = useCoordination();
  const [settled, setSettled] = useState<Settled<T> | null>(null);
  const [revision, setRevision] = useState(0);
  const reload = useCallback(() => setRevision((n) => n + 1), []);

  useEffect(() => {
    let cancelled = false;
    const connectionId = connection.id;
    load(connection.api).then(
      (data) => {
        if (!cancelled) setSettled({ connectionId, revision, data, error: null });
      },
      (error: unknown) => {
        if (!cancelled) {
          setSettled({ connectionId, revision, data: null, error: error instanceof Error ? error : new Error(String(error)) });
        }
      },
    );
    return () => {
      cancelled = true;
    };
    // `load` is intentionally not a dependency: it is an inline (api) => api.x() call.
  }, [connection, revision]);

  const current = settled !== null && settled.connectionId === connection.id ? settled : null;
  return {
    data: current?.data ?? null,
    error: current?.error ?? null,
    loading: current === null || current.revision !== revision,
    connectionId: connection.id,
    reload,
  };
}
