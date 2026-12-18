import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import PrivacyPolicy from "@/app/(marketing)/privacy/page";

vi.mock("@/components/analytics-consent-reset", () => ({ AnalyticsConsentReset: () => null }));

const REPO = path.resolve(__dirname, "../../../..");

function sectionText(heading: RegExp): string {
  const element = screen.getByRole("heading", { name: heading });
  const section = element.closest("section");
  if (!section) throw new Error(`no section for ${heading}`);
  return section.textContent ?? "";
}

describe("privacy page names PostHog and what it records", () => {
  it("section 8 names PostHog, both consent modes, the opt-out flag and onboarding replay", () => {
    render(<PrivacyPolicy />);
    const cookies = sectionText(/8\. Cookies/);
    expect(cookies).toMatch(/PostHog/);
    expect(cookies).toMatch(/without cookies/i);
    expect(cookies).toMatch(/Allow analytics/);
    expect(cookies).toMatch(/opt-out/i);
    expect(cookies).toMatch(/onboarding/i);
    expect(cookies).toMatch(/replay|record/i);
  });

  it("section 2 states pseudonymous account milestones and masked onboarding recordings", () => {
    render(<PrivacyPolicy />);
    const collected = sectionText(/2\. Information We Collect/);
    expect(collected).toMatch(/pseudonymous/i);
    expect(collected).toMatch(/milestone/i);
    expect(collected).toMatch(/onboarding sessions may be recorded/i);
    expect(collected).toMatch(/masked/i);
  });
});

describe("POSTHOG_ANALYTICS runbook", () => {
  const runbook = readFileSync(path.join(REPO, "docs/runbooks/POSTHOG_ANALYTICS.md"), "utf8");

  it("lists every environment variable the analytics code reads", () => {
    const webFiles = [
      "apps/web/src/lib/product-analytics.ts",
      "apps/web/src/app/api/auth/session/route.ts",
    ];
    const goDir = path.join(REPO, "apps/control-plane");
    const goFiles = [
      ...readdirSync(goDir)
        .filter((name) => name.startsWith("growth_") && !name.endsWith("_test.go"))
        .map((name) => path.join("apps/control-plane", name)),
      "apps/control-plane/internal/application/usecases/growth_outbox.go",
    ];
    const vars = new Set<string>();
    for (const file of webFiles) {
      for (const match of readFileSync(path.join(REPO, file), "utf8").matchAll(
        /process\.env\.([A-Z_]+)/g
      )) {
        if (match[1] !== "NODE_ENV" && match[1] !== "QUERY_SERVICE_URL") vars.add(match[1] ?? "");
      }
    }
    for (const file of goFiles) {
      for (const match of readFileSync(path.join(REPO, file), "utf8").matchAll(
        /os\.(?:Getenv|LookupEnv)\("([A-Z_]+)"\)/g
      )) {
        vars.add(match[1] ?? "");
      }
    }
    expect(vars.size).toBeGreaterThanOrEqual(6);
    for (const name of vars) expect(runbook, name).toContain(`\`${name}\``);
  });

  it("states that PostHog uuid deduplication is eventual", () => {
    expect(runbook).toMatch(/dedup\w* .*eventual|eventual.*dedup/i);
  });
});
