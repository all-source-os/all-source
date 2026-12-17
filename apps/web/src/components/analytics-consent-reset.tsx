"use client";

import { Button } from "@allsource/ui";
import { writeAnalyticsConsent } from "@/lib/analytics-consent";

/** Clears the stored choice, which brings the consent banner back. */
export function AnalyticsConsentReset() {
  return (
    <Button variant="outline" size="sm" onClick={() => writeAnalyticsConsent(null)}>
      Change analytics choice
    </Button>
  );
}
