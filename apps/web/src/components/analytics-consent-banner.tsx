"use client";

import { Button } from "@allsource/ui";
import Link from "next/link";
import { type AnalyticsConsent, writeAnalyticsConsent } from "@/lib/analytics-consent";

export function AnalyticsConsentBanner({ onChoice }: { onChoice: (c: AnalyticsConsent) => void }) {
  const choose = (consent: AnalyticsConsent) => {
    writeAnalyticsConsent(consent);
    onChoice(consent);
  };

  return (
    <section
      aria-label="Analytics consent"
      className="fixed inset-x-4 bottom-4 z-50 mx-auto max-w-xl rounded-lg border border-border bg-background/95 p-4 shadow-lg backdrop-blur sm:inset-x-6"
    >
      <p className="text-sm text-muted-foreground leading-relaxed">
        May we use Google Analytics and PostHog storage to count visits, remember you between visits
        and see which pages people find useful? Without it, PostHog still counts pages without
        cookies. No advertising cookies, either way.{" "}
        <Link href="/privacy#cookies" className="underline underline-offset-2 text-foreground">
          Privacy policy
        </Link>
      </p>
      <div className="mt-3 flex gap-2 justify-end">
        <Button variant="outline" size="sm" onClick={() => choose("denied")}>
          Decline
        </Button>
        <Button size="sm" onClick={() => choose("granted")}>
          Allow analytics
        </Button>
      </div>
    </section>
  );
}
