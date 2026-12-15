import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { CoordinationProvider } from "./api/context";
import { MockCoordinationApi } from "./api/mock";
import { Overview } from "./views/Overview";

afterEach(cleanup);

describe("portal seam", () => {
  it("renders a view inside the provider", () => {
    render(
      <CoordinationProvider forceMock>
        <Overview />
      </CoordinationProvider>,
    );
    expect(screen.getByRole("heading", { name: "Overview" })).toBeTruthy();
  });

  it("serves deterministic mock fixtures", async () => {
    const api = new MockCoordinationApi();
    const { environments } = await api.getEnvironments();
    expect(environments.map((env) => env.environment_id)).toEqual(["env-workstation", "env-laptop", "env-build-box"]);
    expect(await api.setWakePolicy("generic")).toEqual({ wake_policy: "generic" });
    expect((await api.getOverview()).wake_policy).toBe("generic");
  });
});
