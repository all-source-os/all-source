/**
 * Attribution allowlist for PostHog events and signup bodies (ADR-027 §1, §2).
 *
 * Mirrors `docs/contracts/growth-attribution/attribution.json`, as does
 * `apps/control-plane/growth_attribution.go`; each side has a parity test
 * against the file (`src/__tests__/growth-attribution.test.ts` here).
 * `discovery_source` reuses the GEO vocabulary.
 */

import { isDiscoverySource } from "@/lib/geo-discovery-sources";

export const GROWTH_CAMPAIGN_SOURCES = [
  "wolventech.com",
  "decebaldobrica.com",
  "github",
  "linkedin",
  "x",
  "reddit",
  "youtube",
  "substack",
  "beehiiv",
] as const;

export const GROWTH_CAMPAIGN_MEDIA = [
  "community",
  "creator",
  "newsletter",
  "organic-social",
  "play",
  "portfolio",
] as const;

export const GROWTH_CAMPAIGN_NAME_PATTERN = /^(product_directory|allsource_[0-9]{4}-[0-9]{2})$/;

export const GROWTH_CAMPAIGN_CONTENTS = ["allsource_product", "allsource_proof"] as const;

export const GROWTH_AI_REFERRALS = [
  "chatgpt.com",
  "perplexity.ai",
  "claude.ai",
  "gemini.google.com",
  "copilot.microsoft.com",
  "you.com",
  "phind.com",
  "grok.com",
  "deepseek.com",
  "mistral.ai",
  "poe.com",
] as const;

export interface GrowthAttribution {
  campaign_source?: string;
  campaign_medium?: string;
  campaign_name?: string;
  campaign_content?: string;
  ai_referral?: string;
  discovery_source?: string;
}

export const GROWTH_ATTRIBUTION_FIELDS = [
  "campaign_source",
  "campaign_medium",
  "campaign_name",
  "campaign_content",
  "ai_referral",
  "discovery_source",
] as const satisfies readonly (keyof GrowthAttribution)[];

function allowed(field: keyof GrowthAttribution, value: string): boolean {
  switch (field) {
    case "campaign_source":
      return (GROWTH_CAMPAIGN_SOURCES as readonly string[]).includes(value);
    case "campaign_medium":
      return (GROWTH_CAMPAIGN_MEDIA as readonly string[]).includes(value);
    case "campaign_name":
      return GROWTH_CAMPAIGN_NAME_PATTERN.test(value);
    case "campaign_content":
      return (GROWTH_CAMPAIGN_CONTENTS as readonly string[]).includes(value);
    case "ai_referral":
      return (GROWTH_AI_REFERRALS as readonly string[]).includes(value);
    case "discovery_source":
      return isDiscoverySource(value);
  }
}

/** The in-contract string fields of `input`; everything else is dropped. */
export function validateAttribution(input: unknown): GrowthAttribution {
  const out: GrowthAttribution = {};
  if (typeof input !== "object" || input === null) return out;
  const record = input as Record<string, unknown>;
  for (const field of GROWTH_ATTRIBUTION_FIELDS) {
    const value = record[field];
    if (typeof value === "string" && allowed(field, value)) out[field] = value;
  }
  return out;
}
