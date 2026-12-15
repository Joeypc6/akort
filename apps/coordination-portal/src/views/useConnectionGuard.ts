import { useEffect, useRef } from "react";
import { useCoordination } from "../api/context";

// `isCurrent(id)` is true only while this component is mounted on connection `id`; use it to drop late completions.
export function useConnectionGuard() {
  const { connection } = useCoordination();
  const latest = useRef<number | null>(null);
  useEffect(() => {
    latest.current = connection.id;
    return () => {
      latest.current = null;
    };
  }, [connection.id]);
  return { connection, isCurrent: (id: number) => latest.current === id };
}
