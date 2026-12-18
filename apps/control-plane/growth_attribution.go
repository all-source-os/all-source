package main

// Attribution allowlist for growth.signup (ADR-027 §2).
//
// Mirrors docs/contracts/growth-attribution/attribution.json; the Docker build
// context excludes docs/, so the lists live here and
// TestGrowthAttributionMatchesTheContract holds them to the file.
// discovery_source reuses the GEO vocabulary (geoDiscoverySources).

import "regexp"

var (
	growthCampaignSources = []string{
		"wolventech.com", "decebaldobrica.com", "github", "linkedin", "x",
		"reddit", "youtube", "substack", "beehiiv",
	}
	growthCampaignMedia = []string{
		"community", "creator", "newsletter", "organic-social", "play", "portfolio",
	}
	growthCampaignNamePattern = regexp.MustCompile(`^(product_directory|allsource_[0-9]{4}-[0-9]{2})$`) //nolint:gocritic // [0-9] matches the contract pattern byte for byte
	growthCampaignContents    = []string{"allsource_product", "allsource_proof"}
	growthAIReferrals         = []string{
		"chatgpt.com", "perplexity.ai", "claude.ai", "gemini.google.com",
		"copilot.microsoft.com", "you.com", "phind.com", "grok.com",
		"deepseek.com", "mistral.ai", "poe.com",
	}
)

// growthAttributionFields lists every attribution key, in contract order.
var growthAttributionFields = []string{
	"campaign_source", "campaign_medium", "campaign_name",
	"campaign_content", "ai_referral", "discovery_source",
}

func growthStringIn(list []string, v string) bool {
	for _, s := range list {
		if s == v {
			return true
		}
	}
	return false
}

// growthAttributionAllowed is VERIFY(attribution_in_contract) for one field.
func growthAttributionAllowed(field, value string) bool {
	switch field {
	case "campaign_source":
		return growthStringIn(growthCampaignSources, value)
	case "campaign_medium":
		return growthStringIn(growthCampaignMedia, value)
	case "campaign_name":
		return growthCampaignNamePattern.MatchString(value)
	case "campaign_content":
		return growthStringIn(growthCampaignContents, value)
	case "ai_referral":
		return growthStringIn(growthAIReferrals, value)
	case "discovery_source":
		return geoDiscoverySourceIsKnown(value)
	}
	return false
}

// ValidateAttribution returns the in-contract string fields of in. Anything
// else, including unknown keys and non-string values, is dropped silently:
// attribution never fails a signup.
func ValidateAttribution(in map[string]any) map[string]string {
	out := map[string]string{}
	for k, v := range in {
		s, ok := v.(string)
		if ok && growthAttributionAllowed(k, s) {
			out[k] = s
		}
	}
	return out
}
