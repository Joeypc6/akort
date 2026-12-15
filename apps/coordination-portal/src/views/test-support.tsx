import { vi } from "vitest";
import { useCoordination, type CoordinationContextValue } from "../api/context";

// jsdom has no modal <dialog>; emulate just the open state.
export function installDialogPolyfill(): void {
  const proto = HTMLDialogElement.prototype;
  if (typeof proto.showModal === "function") return;
  proto.showModal = function showModal(this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function close(this: HTMLDialogElement) {
    this.removeAttribute("open");
  };
}

export function memoryStorage() {
  const storage = new Map<string, string>();
  const fake = {
    get length() {
      return storage.size;
    },
    key: (index: number) => [...storage.keys()][index] ?? null,
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: vi.fn((key: string, value: string) => void storage.set(key, String(value))),
    removeItem: (key: string) => void storage.delete(key),
    clear: () => storage.clear(),
  };
  return { storage, fake };
}

export interface ContextProbe {
  current: CoordinationContextValue;
}

// Renders nothing; lets a test drive applyConnection from outside the tree.
export function ContextCapture({ probe }: { probe: ContextProbe }) {
  probe.current = useCoordination();
  return null;
}

export interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
  reject(reason: unknown): void;
}

export function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}
