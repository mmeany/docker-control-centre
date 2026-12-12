import { describe, expect, it } from "vitest";
import type { EngineSelection } from "../api/engine";
import { describeSelection, describeSource, looksLikeDockerDesktop, readAddress } from "./engineChoice";

const sel = (source: EngineSelection["source"], tried: string[] = []): EngineSelection => ({
  endpoint: "unix:///var/run/docker.sock",
  source,
  automatic: source.kind !== "setting",
  tried,
  notes: [],
});

describe("engine choice", () => {
  it("reads the saved address, anything else is Automatic", () => {
    expect(readAddress(" tcp://box:2375 ")).toBe("tcp://box:2375");
    expect(readAddress("  ")).toBeNull();
    expect(readAddress(undefined)).toBeNull();
    expect(readAddress(42)).toBeNull();
  });

  it("says where the engine came from", () => {
    expect(describeSource(sel({ kind: "setting" }))).toBe("the address set here");
    expect(describeSource(sel({ kind: "dockerHost" }))).toBe("from DOCKER_HOST");
    expect(describeSource(sel({ kind: "context", name: "desktop-linux" }))).toBe("from docker context desktop-linux");
    expect(describeSelection(sel({ kind: "detected" }))).toBe("unix:///var/run/docker.sock, found on this computer.");
    expect(describeSource(sel({ kind: "fallback" }, ["unix:///a", "unix:///b"]))).toBe("nothing answered (tried unix:///a, unix:///b), so the app keeps looking");
    expect(describeSource(sel({ kind: "fallback" }))).toBe("nothing answered, so the app keeps looking");
  });

  it("spots Docker Desktop's pipe", () => {
    expect(looksLikeDockerDesktop("npipe:////./pipe/docker_engine")).toBe(true);
    expect(looksLikeDockerDesktop("tcp://localhost:2375")).toBe(false);
  });
});
