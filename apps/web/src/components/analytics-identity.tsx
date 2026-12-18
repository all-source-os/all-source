"use client";

import { useEffect } from "react";
import { ANALYTICS_CONSENT_EVENT, readAnalyticsConsent } from "@/lib/analytics-consent";
import { identifyAnalytics } from "@/lib/product-analytics";

const PLAN_TIER = /^[a-z_]{1,32}$/;

interface SessionBody {
  data?: { analytics_id?: unknown; tenant?: { subscription_tier?: unknown } | null };
}

/**
 * Identifies a signed-in visitor who allowed analytics with their workspace's
 * analytics id. Nothing is fetched for anyone else.
 */
export function AnalyticsIdentity(): null {
  useEffect(() => {
    let cancelled = false;

    const identify = async () => {
      if (readAnalyticsConsent() !== "granted") return;
      try {
        const response = await fetch("/api/auth/session", { cache: "no-store" });
        if (!response.ok || cancelled) return;
        const { data } = (await response.json()) as SessionBody;
        if (cancelled || typeof data?.analytics_id !== "string") return;
        const tier = data.tenant?.subscription_tier;
        await identifyAnalytics(
          data.analytics_id,
          typeof tier === "string" && PLAN_TIER.test(tier) ? { plan_tier: tier } : {}
        );
      } catch {
        // A failed session read leaves the visitor anonymous.
      }
    };

    void identify();
    window.addEventListener(ANALYTICS_CONSENT_EVENT, identify);
    return () => {
      cancelled = true;
      window.removeEventListener(ANALYTICS_CONSENT_EVENT, identify);
    };
  }, []);

  return null;
}
