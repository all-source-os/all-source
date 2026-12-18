package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

// attributionContract mirrors docs/contracts/growth-attribution/attribution.json.
type attributionContract struct {
	Fields struct {
		CampaignSource  struct{ Enum []string }  `json:"campaign_source"`
		CampaignMedium  struct{ Enum []string }  `json:"campaign_medium"`
		CampaignName    struct{ Pattern string } `json:"campaign_name"`
		CampaignContent struct{ Enum []string }  `json:"campaign_content"`
		AIReferral      struct{ Enum []string }  `json:"ai_referral"`
		DiscoverySource struct {
			Ref string `json:"$ref"`
		} `json:"discovery_source"`
	} `json:"fields"`
}

// The Docker build context for this app excludes docs/, so the contract test
// skips there; in a full checkout drift fails.
func growthAttributionContract(t *testing.T) attributionContract {
	t.Helper()
	path := filepath.Join("..", "..", "docs", "contracts", "growth-attribution", "attribution.json")
	data, err := os.ReadFile(path) //nolint:gosec // fixed repo-relative path
	if err != nil {
		t.Skipf("contract file %s not available in this checkout: %v", path, err)
	}
	var c attributionContract
	if err := json.Unmarshal(data, &c); err != nil {
		t.Fatalf("attribution.json: %v", err)
	}
	return c
}

func TestGrowthAttributionMatchesTheContract(t *testing.T) {
	c := growthAttributionContract(t)
	cases := []struct {
		name     string
		contract []string
		mirror   []string
	}{
		{"campaign_source", c.Fields.CampaignSource.Enum, growthCampaignSources},
		{"campaign_medium", c.Fields.CampaignMedium.Enum, growthCampaignMedia},
		{"campaign_content", c.Fields.CampaignContent.Enum, growthCampaignContents},
		{"ai_referral", c.Fields.AIReferral.Enum, growthAIReferrals},
	}
	for _, tc := range cases {
		if !reflect.DeepEqual(tc.contract, tc.mirror) {
			t.Errorf("%s: contract %v, growth_attribution.go %v", tc.name, tc.contract, tc.mirror)
		}
	}
	if c.Fields.CampaignName.Pattern != growthCampaignNamePattern.String() {
		t.Errorf("campaign_name: contract %q, growth_attribution.go %q",
			c.Fields.CampaignName.Pattern, growthCampaignNamePattern.String())
	}
	if c.Fields.DiscoverySource.Ref != "../geo-events/discovery-sources.json" {
		t.Errorf("discovery_source must reference the GEO vocabulary, got %q", c.Fields.DiscoverySource.Ref)
	}
}

func TestValidateAttributionKeepsInContractValues(t *testing.T) {
	in := map[string]any{
		"campaign_source":  "github",
		"campaign_medium":  "community",
		"campaign_name":    "allsource_2026-12",
		"campaign_content": "allsource_proof",
		"ai_referral":      "chatgpt.com",
		"discovery_source": "claude",
	}
	want := map[string]string{
		"campaign_source":  "github",
		"campaign_medium":  "community",
		"campaign_name":    "allsource_2026-12",
		"campaign_content": "allsource_proof",
		"ai_referral":      "chatgpt.com",
		"discovery_source": "claude",
	}
	if got := ValidateAttribution(in); !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

func TestValidateAttributionDropsEachOutOfContractField(t *testing.T) {
	valid := map[string]any{
		"campaign_source":  "github",
		"campaign_medium":  "community",
		"campaign_name":    "product_directory",
		"campaign_content": "allsource_product",
		"ai_referral":      "claude.ai",
		"discovery_source": "search",
	}
	bad := map[string][]any{
		"campaign_source":  {"evil.com", "GitHub", "", 7, nil},
		"campaign_medium":  {"email", "Community", true},
		"campaign_name":    {"allsource_2026-1", "other_2026-12", "allsource_2026-12x", "PRODUCT_DIRECTORY"},
		"campaign_content": {"allsource_other", "x@y.z"},
		"ai_referral":      {"chatgpt", "evil.ai", "https://chatgpt.com/"},
		"discovery_source": {"ChatGPT", "chatgpt-6", "free text"},
	}
	for field, values := range bad {
		for _, v := range values {
			in := map[string]any{}
			for k, ok := range valid {
				in[k] = ok
			}
			in[field] = v
			got := ValidateAttribution(in)
			if _, present := got[field]; present {
				t.Errorf("%s=%v kept, want dropped", field, v)
			}
			if len(got) != len(valid)-1 {
				t.Errorf("%s=%v: other fields affected, got %v", field, v, got)
			}
		}
	}
}

func TestValidateAttributionDropsUnknownKeys(t *testing.T) {
	if got := ValidateAttribution(map[string]any{"email": "a@b.c", "tenant_id": "t1", "utm_source": "github"}); len(got) != 0 {
		t.Fatalf("unknown keys kept: %v", got)
	}
	if got := ValidateAttribution(nil); len(got) != 0 {
		t.Fatalf("nil input: %v", got)
	}
}
