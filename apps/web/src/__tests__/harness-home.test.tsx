import { fireEvent, render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import Home, { metadata } from "@/app/page";
import runs from "../../public/examples/checkout-release.json";

describe("self-service release harness homepage", () => {
  it("takes the referral from the first action to a runnable local project", () => {
    render(<Home />);
    expect(metadata.title).toBe("All Source (AllSource): Event Store and Agent Memory");
    expect(metadata.alternates?.canonical).toBe("/");
    const hero = screen.getByRole("region", { name: "From terminal to work delivered." });
    expect(within(hero).getAllByRole("link")[0]).toHaveTextContent("Build your first harness");
    const setup = document.getElementById("build-your-first-harness")!;
    expect(
      within(setup).getByRole("link", { name: /Download the runnable example/ })
    ).toHaveAttribute("download");
    expect(
      within(setup).getByRole("link", { name: "Download the checkout skill" })
    ).toHaveAttribute("href", "/examples/replay-payment/SKILL.md");
    expect(within(setup).getByText(/codex mcp add checkout-example/)).toBeVisible();
    fireEvent.click(within(setup).getByText("Connect Claude Code instead"));
    expect(within(setup).getByText(/claude mcp add --scope local/)).toBeVisible();
  });

  it("compares the held promotion and the fix with evidence from their own builds", () => {
    render(<Home />);
    const panel = screen.getByRole("region", { name: "Checkout release console" });
    for (const run of runs) {
      fireEvent.click(within(panel).getByRole("button", { name: new RegExp(run.name) }));
      expect(panel).toHaveTextContent(run.commit.slice(0, 7));
      expect(panel).toHaveTextContent(`checkout-adapter ${run.serving}`);
      expect(run.checks.map((check) => check.digest)).toEqual([run.digest, run.digest]);
      const row = screen.getByText(`${run.name} · ${run.outcome}`).closest("details")!;
      fireEvent.click(within(row).getByText(`${run.name} · ${run.outcome}`));
      expect(within(row).getByText(run.checks[1]!.source)).toBeVisible();
    }
    expect(within(panel).getByRole("heading", { name: "Fix delivered" })).toBeVisible();
  });
});
