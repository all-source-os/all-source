import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { siteConfig } from "@/lib/config";

let params = new URLSearchParams();
globalThis.IntersectionObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
  takeRecords() {
    return [];
  }
} as unknown as typeof IntersectionObserver;
vi.mock("next/navigation", () => ({ useSearchParams: () => params }));

const { default: LoginPage } = await import("@/app/(auth)/login/page");

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("login for a workspace created before owners were recorded", () => {
  it("says to ask for an owner invitation and where", async () => {
    params = new URLSearchParams({ error: "legacy_workspace_unclaimed" });
    render(<LoginPage />);
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Your data is untouched");
    expect(alert).toHaveTextContent(`Email ${siteConfig.links.email}`);
    expect(alert).toHaveTextContent("owner invitation");
  });

  it("passes the invitation token from the link to the provider sign-in", async () => {
    params = new URLSearchParams({ invite_token: "tok en" });
    const location = { href: "" };
    vi.stubGlobal("location", location);
    render(<LoginPage />);
    fireEvent.click(await screen.findByRole("button", { name: /google/i }));
    expect(location.href).toBe("/api/v1/auth/oauth/google?invite_token=tok%20en");
  });
});
