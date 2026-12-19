import type { Metadata } from "next";
import { constructMetadata } from "@/lib/utils";

export const metadata: Metadata = constructMetadata({
  title: "AllSource Pricing: Hosted Event Store Plans",
  description:
    "AllSource pricing: hosted event store plans with a 14-day trial and no card, or self-host Core under Apache-2.0. Compare event quotas and MCP access.",
  canonical: "/pricing",
});

export default function Layout({ children }: { children: React.ReactNode }) {
  return children;
}
