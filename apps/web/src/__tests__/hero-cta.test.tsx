import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import Hero from "@/components/sections/hero";

const variant = vi.hoisted(() => ({ current: "control" }));
vi.mock("@/lib/growth-flags", () => ({ useGrowthFlag: () => variant.current }));
vi.mock("@/components/sections/release-console", () => ({ default: () => null }));

describe("homepage hero CTA experiment", () => {
  it("renders the harness CTA for control", () => {
    variant.current = "control";
    render(<Hero />);
    const cta = screen.getByRole("link", { name: /Build your first harness/ });
    expect(cta).toHaveAttribute("href", "#build-your-first-harness");
    expect(screen.queryByRole("link", { name: /Read the docs/ })).toBeNull();
  });

  it("leads with the docs for docs-first", () => {
    variant.current = "docs-first";
    render(<Hero />);
    expect(screen.getByRole("link", { name: /Read the docs/ })).toHaveAttribute("href", "/docs");
    expect(screen.queryByRole("link", { name: /Build your first harness/ })).toBeNull();
  });
});
