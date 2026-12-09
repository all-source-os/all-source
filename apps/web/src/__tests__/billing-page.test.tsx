import { render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import useSWR from "swr";
import BillingPage from "@/app/dashboard/billing/page";
import { useAuthStore } from "@/lib/stores/auth-store";

vi.mock("swr", () => ({ default: vi.fn() }));

vi.mock("@/lib/stores/auth-store", () => ({ useAuthStore: vi.fn() }));

vi.mock("@/hooks/use-dashboard-stats", () => ({
  useDashboardStats: () => ({
    stats: {
      events: { used: 0, quota: 10000 },
      queries: { used: 0, quota: 10000 },
      extraction: { used: 0, quota: 0 },
    },
  }),
}));

vi.mock("@/components/ui/fade-in", () => ({
  FadeIn: ({ children }: { children: ReactNode }) => children,
}));

vi.mock("@/components/billing/plan-cards", () => ({ PlanCards: () => null }));

vi.mock("@/components/billing/usage-chart", () => ({ UsageChart: () => null }));

function renderBilling(tier: string, hasBillingRecord: boolean) {
  vi.mocked(useAuthStore).mockReturnValue({
    tenant: {
      id: "tenant-1",
      subscription_tier: tier,
      billing_period: null,
      trial_ends_at: null,
      subscription_ends_at: null,
    },
    user: { email: "owner@example.com" },
  } as never);
  vi.mocked(useSWR).mockReturnValue({
    data: { catalog: null, hasBillingRecord },
  } as never);
  return render(<BillingPage />);
}

describe("billing page Manage Subscription", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("shows Manage Subscription for an enterprise tenant that has a billing record", () => {
    renderBilling("enterprise", true);
    expect(screen.getByRole("button", { name: /Manage Subscription/ })).toBeTruthy();
  });

  it("hides Manage Subscription for a paid-tier tenant with no billing record", () => {
    renderBilling("indie", false);
    expect(screen.queryByRole("button", { name: /Manage Subscription/ })).toBeNull();
  });

  it("states the plan-change rule the control plane enforces", () => {
    renderBilling("indie", false);
    expect(
      screen.getByText(
        "Yes, you can change plans at any time. Plan changes on an active subscription apply immediately; your payment provider prorates the difference. Starting a paid plan from the free tier opens checkout."
      )
    ).toBeTruthy();
  });
});
