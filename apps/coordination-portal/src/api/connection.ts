const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]"]);

type ParsedUrl = { ok: true; url: string } | { ok: false; error: string };

// Empty input is valid and means "no server" (mock mode).
function parseCoordinationUrl(raw: string): ParsedUrl {
  const value = raw.trim();
  if (value === "") return { ok: true, url: "" };
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return { ok: false, error: "Not a valid URL. Use https://host[:port]." };
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") {
    return { ok: false, error: "Only https:// URLs are supported." };
  }
  if (url.protocol === "http:" && !LOOPBACK_HOSTS.has(url.hostname)) {
    return { ok: false, error: "https is required. Plain http is accepted only for localhost." };
  }
  if (url.username !== "" || url.password !== "") {
    return { ok: false, error: "Credentials are not allowed in the URL." };
  }
  if (url.search !== "" || url.hash !== "" || /[?#]/.test(value)) {
    return { ok: false, error: "Remove the query string and fragment." };
  }
  return { ok: true, url: url.origin + url.pathname.replace(/\/+$/, "") };
}

export function checkCoordinationUrl(raw: string): string | null {
  const parsed = parseCoordinationUrl(raw);
  return parsed.ok ? null : parsed.error;
}

// The validated, normalized URL, or null when invalid or empty.
export function normalizeCoordinationUrl(raw: string): string | null {
  const parsed = parseCoordinationUrl(raw);
  return parsed.ok && parsed.url !== "" ? parsed.url : null;
}
