"use client";

import { useEffect } from "react";
import { ANALYTICS_CONSENT_EVENT, readAnalyticsConsent } from "@/lib/analytics-consent";
import {
  identifyAnalytics,
  isIdentifiedAsWorkspace,
  verifyWorkspace,
} from "@/lib/product-analytics";

const PLAN_TIER = /^[a-z_]{1,32}$/;

interface SessionBody {
  data?: { analytics_id?: unknown; tenant?: { subscription_tier?: unknown } | null };
}

/**
 * Identifies a signed-in visitor who allowed analytics with their workspace's
 * analytics id. A browser already identified as a workspace is confirmed or
 * forgotten against the live session (verifyWorkspace). Nothing is fetched
 * for anyone else.
 *
 * `onlyIfIdentified` is for the site-wide mount: it only confirms or forgets
 * an existing identity, so every page is covered without a session read for
 * anonymous visitors.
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
        if (await isIdentifiedAsWorkspace()) {
          await verifyWorkspace();
          // Confirmed, it stays identified; forgotten, the app routes re-identify below.
          if (onlyIfIdentified || (await isIdentifiedAsWorkspace())) return;
        } else if (onlyIfIdentified) {
          return;
        }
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
  }, [onlyIfIdentified]);

  return null;
}
