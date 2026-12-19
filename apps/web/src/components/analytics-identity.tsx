"use client";

import { useEffect } from "react";
import { ANALYTICS_CONSENT_EVENT, readAnalyticsConsent } from "@/lib/analytics-consent";
import {
  forgetErasedWorkspace,
  identifyAnalytics,
  isIdentifiedAsWorkspace,
} from "@/lib/product-analytics";

const PLAN_TIER = /^[a-z_]{1,32}$/;

interface SessionBody {
  data?: {
    analytics_id?: unknown;
    analytics_erased?: unknown;
    tenant?: { subscription_tier?: unknown } | null;
  };
}

/**
 * Identifies a signed-in visitor who allowed analytics with their workspace's
 * analytics id, and forgets it in a browser still identified as a workspace
 * that has since been erased. Nothing is fetched for anyone else.
 *
 * `onlyIfIdentified` is for the site-wide mount: it reads the session only in
 * a browser already identified as a workspace, so an erasure is honoured on
 * every page without a session read for anonymous visitors.
 */
export function AnalyticsIdentity({
  onlyIfIdentified = false,
}: {
  onlyIfIdentified?: boolean;
}): null {
  useEffect(() => {
    let cancelled = false;

    const identify = async () => {
      if (readAnalyticsConsent() !== "granted") return;
      try {
        if (onlyIfIdentified && !(await isIdentifiedAsWorkspace())) return;
        const response = await fetch("/api/auth/session", { cache: "no-store" });
        if (!response.ok || cancelled) return;
        const { data } = (await response.json()) as SessionBody;
        if (cancelled) return;
        if (data?.analytics_erased === true) {
          await forgetErasedWorkspace();
          return;
        }
        if (onlyIfIdentified || typeof data?.analytics_id !== "string") return;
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
  }, [onlyIfIdentified]);

  return null;
}
