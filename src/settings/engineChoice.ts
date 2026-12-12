// The engine choice in Settings: what's saved, and how the app's choice is
// described (Automatic says where it found the engine).
import type { EngineSelection } from "../api/engine";

/** The saved address; null = Automatic. */
export function readAddress(v: unknown): string | null {
  return typeof v === "string" && v.trim() ? v.trim() : null;
}

/** How the engine was found, as a phrase ("from DOCKER_HOST"). */
export function describeSource(s: EngineSelection): string {
  switch (s.source.kind) {
    case "setting":
      return "the address set here";
    case "dockerHost":
      return "from DOCKER_HOST";
    case "context":
      return `from docker context ${s.source.name}`;
    case "detected":
      return "found on this computer";
    case "fallback":
      return s.tried.length ? `nothing answered (tried ${s.tried.join(", ")}), so the app keeps looking` : "nothing answered, so the app keeps looking";
  }
}

/** One line for Settings: "unix:///var/run/docker.sock, found on this computer." */
export function describeSelection(s: EngineSelection): string {
  return `${s.endpoint}, ${describeSource(s)}.`;
}

/** Docker Desktop on Windows listens on a named pipe; compose in WSL won't reach it. */
export function looksLikeDockerDesktop(endpoint: string): boolean {
  return endpoint.trim().toLowerCase().startsWith("npipe://");
}
