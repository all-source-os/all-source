"use client";

import { usePathname } from "next/navigation";
import { useEffect } from "react";
import { readAnalyticsConsent } from "@/lib/analytics-consent";
import { captureLandingAttribution } from "@/lib/browser-attribution";
import { cleanAnalyticsUrl, initProductAnalytics, verifyWorkspace } from "@/lib/product-analytics";
import { syncSessionReplay } from "@/lib/session-replay";

export function PostHogAnalytics(): null {
  const pathname = usePathname();

  useEffect(() => {
    captureLandingAttribution(window.location.href, document.referrer);
    void initProductAnalytics().then((posthog) => {
      if (!posthog) return;
      syncSessionReplay(posthog, pathname, readAnalyticsConsent());
      // Re-checks a stale workspace confirmation on every client navigation.
      void verifyWorkspace();
      posthog.capture("$pageview", {
        $current_url: `${window.location.origin}${pathname}`,
        $referrer: cleanAnalyticsUrl(document.referrer, window.location.origin),
        page_path: pathname,
        page_title: document.title,
      });
    });
  }, [pathname]);

  return null;
}
