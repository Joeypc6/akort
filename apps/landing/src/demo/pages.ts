export interface PageResult<T> {
  items: readonly T[];
  nextCursor: string | null;
  hasMore: boolean;
  total: number;
  startIndex: number;
  endIndex: number;
}

const CURSOR_PREFIX = "akc_v1_";

export function encodeCursor(offset: number): string {
  const safe = Math.max(0, Math.floor(offset));
  return `${CURSOR_PREFIX}${safe.toString(36)}`;
}

export function decodeCursor(cursor: string | null | undefined): number {
  if (!cursor || !cursor.startsWith(CURSOR_PREFIX)) {
    return 0;
  }
  const parsed = Number.parseInt(cursor.slice(CURSOR_PREFIX.length), 36);
  if (!Number.isFinite(parsed) || parsed < 0) {
    return 0;
  }
  return parsed;
}

export function page<T>(
  source: readonly T[],
  cursor: string | null | undefined,
  pageSize: number,
): PageResult<T> {
  const safeSize = Math.max(1, Math.floor(pageSize));
  const total = source.length;
  const offset = Math.min(decodeCursor(cursor), total);
  const items = source.slice(offset, offset + safeSize);
  const nextOffset = offset + items.length;
  const hasMore = nextOffset < total;

  return {
    items,
    nextCursor: hasMore ? encodeCursor(nextOffset) : null,
    hasMore,
    total,
    startIndex: total === 0 ? 0 : offset + 1,
    endIndex: nextOffset,
  };
}

export function collectPaged<T>(
  source: readonly T[],
  pagesLoaded: number,
  pageSize: number,
): PageResult<T> {
  const count = Math.max(1, Math.floor(pagesLoaded)) * Math.max(1, Math.floor(pageSize));
  const total = source.length;
  const items = source.slice(0, Math.min(count, total));
  const hasMore = items.length < total;
  return {
    items,
    nextCursor: hasMore ? encodeCursor(items.length) : null,
    hasMore,
    total,
    startIndex: total === 0 ? 0 : 1,
    endIndex: items.length,
  };
}
