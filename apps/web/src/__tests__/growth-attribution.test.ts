import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { DISCOVERY_SOURCES } from "@/lib/geo-discovery-sources";
import { AI_SURFACES } from "@/lib/geo-referrers";
import {
  GROWTH_AI_REFERRALS,
  GROWTH_CAMPAIGN_CONTENTS,
  GROWTH_CAMPAIGN_MEDIA,
  GROWTH_CAMPAIGN_NAME_PATTERN,
  GROWTH_CAMPAIGN_SOURCES,
  validateAttribution,
} from "@/lib/growth-attribution";

const CONTRACT = path.resolve(
  __dirname,
  "../../../../docs/contracts/growth-attribution/attribution.json"
);

interface Contract {
  fields: {
    campaign_source: { enum: string[] };
    campaign_medium: { enum: string[] };
    campaign_name: { pattern: string };
    campaign_content: { enum: string[] };
    ai_referral: { enum: string[] };
    discovery_source: { $ref: string };
  };
}

function contract(): Contract {
  return JSON.parse(readFileSync(CONTRACT, "utf-8")) as Contract;
}

describe("growth attribution contract parity", () => {
  it("matches the committed contract field for field", () => {
    const { fields } = contract();
    expect([...GROWTH_CAMPAIGN_SOURCES]).toEqual(fields.campaign_source.enum);
    expect([...GROWTH_CAMPAIGN_MEDIA]).toEqual(fields.campaign_medium.enum);
    expect([...GROWTH_CAMPAIGN_CONTENTS]).toEqual(fields.campaign_content.enum);
    expect([...GROWTH_AI_REFERRALS]).toEqual(fields.ai_referral.enum);
    expect(GROWTH_CAMPAIGN_NAME_PATTERN.source).toBe(fields.campaign_name.pattern);
    expect(fields.discovery_source.$ref).toBe("../geo-events/discovery-sources.json");
  });

  it("lists exactly the AI_SURFACES ids as ai_referral values", () => {
    expect(contract().fields.ai_referral.enum).toEqual(AI_SURFACES.map((s) => s.id));
  });
});

describe("validateAttribution", () => {
  const valid = {
    campaign_source: "github",
    campaign_medium: "community",
    campaign_name: "allsource_2026-12",
    campaign_content: "allsource_proof",
    ai_referral: "chatgpt.com",
    discovery_source: "claude",
  };

  it("keeps every in-contract value", () => {
    expect(validateAttribution(valid)).toEqual(valid);
  });

  it("accepts every discovery source id", () => {
    for (const source of DISCOVERY_SOURCES) {
      expect(validateAttribution({ discovery_source: source.id })).toEqual({
        discovery_source: source.id,
      });
    }
  });

  it.each([
    ["campaign_source", "evil.com"],
    ["campaign_source", "GitHub"],
    ["campaign_medium", "email"],
    ["campaign_name", "allsource_2026-1"],
    ["campaign_name", "allsource_2026-12x"],
    ["campaign_content", "x@y.z"],
    ["ai_referral", "chatgpt"],
    ["discovery_source", "ChatGPT"],
    ["campaign_source", 7],
  ])("drops %s=%s and keeps the rest", (field, value) => {
    const result = validateAttribution({ ...valid, [field]: value });
    expect(result).not.toHaveProperty(field);
    expect(Object.keys(result)).toHaveLength(Object.keys(valid).length - 1);
  });

  it("drops unknown keys and non-object input", () => {
    expect(validateAttribution({ email: "a@b.c", tenant_id: "t1" })).toEqual({});
    expect(validateAttribution(null)).toEqual({});
    expect(validateAttribution("github")).toEqual({});
  });
});
