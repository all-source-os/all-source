"use client";

import { useEffect, useState } from "react";
import {
  ANALYTICS_CONSENT_EVENT,
  type AnalyticsConsent,
  readAnalyticsConsent,
} from "@/lib/analytics-consent";
import { initProductAnalytics } from "@/lib/product-analytics";

/**
 * The closed set of experiment flags and their variants. The first variant of
 * each is the control every visitor without analytics consent sees.
 */
export const GROWTH_FLAGS = {
  "homepage-hero-cta": ["control", "docs-first"],
} as const;

export type GrowthFlagKey = keyof typeof GROWTH_FLAGS;
export type GrowthVariant<K extends GrowthFlagKey> = (typeof GROWTH_FLAGS)[K][number];

export function resolveGrowthVariant<K extends GrowthFlagKey>(
  key: K,
  consent: AnalyticsConsent | null,
  value: unknown
): GrowthVariant<K> {
  const variants: readonly string[] = GROWTH_FLAGS[key];
  if (consent === "granted" && typeof value === "string" && variants.includes(value)) {
    return value as GrowthVariant<K>;
  }
  return "control" as GrowthVariant<K>;
}

/** The visitor's variant once flags have loaded with consent; `control` otherwise. */
export function useGrowthFlag<K extends GrowthFlagKey>(key: K): GrowthVariant<K> {
  const [variant, setVariant] = useState<GrowthVariant<K>>("control" as GrowthVariant<K>);

  useEffect(() => {
    let cancelled = false;
    let flagsLoaded = false;
    let unsubscribe: (() => void) | undefined;
    let client: Awaited<ReturnType<typeof initProductAnalytics>> = null;

    const update = () => {
      if (cancelled) return;
      const consent = readAnalyticsConsent();
      if (!client || !flagsLoaded || consent !== "granted") {
        setVariant("control" as GrowthVariant<K>);
        return;
      }
      setVariant(resolveGrowthVariant(key, consent, client.getFeatureFlag(key)));
    };

    void initProductAnalytics().then((posthog) => {
      if (cancelled || !posthog) return;
      client = posthog;
      unsubscribe = posthog.onFeatureFlags(() => {
        flagsLoaded = true;
        update();
      });
    });
    window.addEventListener(ANALYTICS_CONSENT_EVENT, update);

    return () => {
      cancelled = true;
      unsubscribe?.();
      window.removeEventListener(ANALYTICS_CONSENT_EVENT, update);
    };
  }, [key]);

  return variant;
}
