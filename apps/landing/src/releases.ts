export type PlatformId = "macos" | "linux" | "ios" | "android";

export type ReleaseStatus = "published" | "preview" | "pending";

export interface ReleaseEntry {
  platform: PlatformId;
  name: string;
  runtime: string;
  architecture: string;
  status: ReleaseStatus;
  statusLabel: string;
  version: string;
  url: string | null;
  checksumUrl?: string | null;
  linkLabel: string;
}

export interface CliReleaseRecord {
  status: ReleaseStatus;
  version: string;
  target: string;
  installCommand: string | null;
  launchCommand: string;
}

export interface ReleaseCatalog {
  platforms: readonly ReleaseEntry[];
  cli: CliReleaseRecord;
}

export function isValidHttpsUrl(value: string): boolean {
  try {
    const parsed = new URL(value);
    return parsed.protocol === "https:" && parsed.hostname.length > 0;
  } catch {
    return false;
  }
}

export function stripShellPrompt(command: string): string {
  return command.replace(/^\s*\$\s+/, "").trim();
}

export function validateReleaseCatalog(catalog: ReleaseCatalog): readonly string[] {
  const errors: string[] = [];
  const requiredPlatforms: PlatformId[] = ["macos", "linux", "ios", "android"];

  for (const id of requiredPlatforms) {
    const found = catalog.platforms.find((p) => p.platform === id);
    if (!found) {
      errors.push(`Missing platform release entry: ${id}`);
    }
  }

  for (const entry of catalog.platforms) {
    if (entry.status === "published") {
      if (!entry.url || !isValidHttpsUrl(entry.url)) {
        errors.push(`Published release ${entry.platform} requires a valid HTTPS url.`);
      }
    } else if (entry.url !== null && !isValidHttpsUrl(entry.url)) {
      errors.push(`Release ${entry.platform} has an invalid url.`);
    }

    if (entry.checksumUrl && !isValidHttpsUrl(entry.checksumUrl)) {
      errors.push(`Release ${entry.platform} has an invalid checksumUrl.`);
    }
  }

  if (!stripShellPrompt(catalog.cli.launchCommand)) {
    errors.push("CLI launchCommand must not be empty.");
  }

  if (catalog.cli.status === "published" && !catalog.cli.installCommand?.trim()) {
    errors.push("Published CLI release requires an approved installCommand.");
  }

  return errors;
}

export const RELEASE_CATALOG: ReleaseCatalog = {
  platforms: [
    {
      platform: "macos",
      name: "macOS",
      runtime: "Native GPUI desktop",
      architecture: "Apple Silicon (arm64) · Intel (x86_64)",
      status: "pending",
      statusLabel: "Installer publishing soon",
      version: "v0.1.0-preview",
      url: null,
      checksumUrl: null,
      linkLabel: "macOS release pending",
    },
    {
      platform: "linux",
      name: "Linux",
      runtime: "Native GPUI desktop",
      architecture: "AppImage · .deb · Cargo source",
      status: "pending",
      statusLabel: "Packages publishing soon",
      version: "v0.1.0-preview",
      url: null,
      checksumUrl: null,
      linkLabel: "Linux release pending",
    },
    {
      platform: "ios",
      name: "iOS",
      runtime: "Native SwiftUI client",
      architecture: "iPhone & iPad · iOS 18+",
      status: "pending",
      statusLabel: "TestFlight & App Store pending",
      version: "v0.1.0-preview",
      url: null,
      checksumUrl: null,
      linkLabel: "iOS release pending",
    },
    {
      platform: "android",
      name: "Android",
      runtime: "Native Jetpack Compose client",
      architecture: "arm64-v8a · Android 13+",
      status: "pending",
      statusLabel: "Google Play & APK pending",
      version: "v0.1.0-preview",
      url: null,
      checksumUrl: null,
      linkLabel: "Android release pending",
    },
  ],
  cli: {
    status: "pending",
    version: "v0.1.0-preview",
    target: "macOS & Linux daemon CLI",
    installCommand: null,
    launchCommand: "akort",
  },
};

const catalogErrors = validateReleaseCatalog(RELEASE_CATALOG);
if (catalogErrors.length > 0) {
  throw new Error(`Invalid release catalog: ${catalogErrors.join(" ")}`);
}
