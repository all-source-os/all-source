import { describe, expect, it, vi } from "vitest";
import { openBillingPortal, PORTAL_OPEN_FAILED } from "@/lib/billing-portal";

function fakeTab() {
  return { location: { href: "about:blank" }, close: vi.fn() };
}

describe("openBillingPortal", () => {
  it("navigates the opened tab to the portal URL", async () => {
    const tab = fakeTab();
    const navigate = vi.fn();
    const error = await openBillingPortal(
      async () => ({ data: { portal_url: "https://billing.stripe.com/p/session_1" } }),
      tab,
      navigate
    );
    expect(error).toBeNull();
    expect(tab.location.href).toBe("https://billing.stripe.com/p/session_1");
    expect(navigate).not.toHaveBeenCalled();
    expect(tab.close).not.toHaveBeenCalled();
  });

  it("falls back to the current tab when the popup was blocked", async () => {
    const navigate = vi.fn();
    const error = await openBillingPortal(
      async () => ({ data: { portal_url: "https://link.com" } }),
      null,
      navigate
    );
    expect(error).toBeNull();
    expect(navigate).toHaveBeenCalledWith("https://link.com");
  });

  it("closes the tab and shows the API message when no portal URL comes back", async () => {
    const tab = fakeTab();
    const navigate = vi.fn();
    const error = await openBillingPortal(
      async () => ({ error: { message: "No billing account" } }),
      tab,
      navigate
    );
    expect(error).toBe("No billing account");
    expect(tab.close).toHaveBeenCalledTimes(1);
    expect(navigate).not.toHaveBeenCalled();
  });

  it("uses the generic message when the API gives none", async () => {
    const tab = fakeTab();
    const error = await openBillingPortal(async () => ({}), tab, vi.fn());
    expect(error).toBe(PORTAL_OPEN_FAILED);
    expect(tab.close).toHaveBeenCalledTimes(1);
  });

  it("closes the tab and shows the generic message when the request throws", async () => {
    const tab = fakeTab();
    const error = await openBillingPortal(
      async () => {
        throw new Error("network down");
      },
      tab,
      vi.fn()
    );
    expect(error).toBe(PORTAL_OPEN_FAILED);
    expect(tab.close).toHaveBeenCalledTimes(1);
  });
});
