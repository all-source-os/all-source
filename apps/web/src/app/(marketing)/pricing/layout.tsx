import type { Metadata } from "next";
import { constructMetadata } from "@/lib/utils";

export const metadata: Metadata = constructMetadata({
  title: "Pricing — pay for the events your agents write",
  description:
    "Self-host AllSource under Apache-2.0, or choose a hosted plan after a 14-day trial. Compare outbound data, event quotas and MCP access by tier.",
  canonical: "/pricing",
});

export default function Layout({ children }: { children: React.ReactNode }) {
  return children;
}
